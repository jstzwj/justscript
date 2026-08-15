//! A hybrid regex engine: pattern → AST → (Pike VM | backtracking simulator).
//!
//! The engine is split into two execution strategies over one shared AST:
//!
//! - **Pike VM** (Thompson NFA, after Russ Cox / RE2): linear-time `O(n·k)`
//!   simulation with submatch tracking, *no backtracking*. Used for the common
//!   feature subset (literals, `.`, classes, anchors, `*+?{}`, groups, `|`).
//!
//! - **Backtracking simulator**: a continuation-passing recursive matcher over
//!   the AST. Used only when the pattern needs features that a pure NFA cannot
//!   express — **lookaround** (`(?=) (?!) (?<=) (?<!)`) and **backreferences**
//!   (`\1` `\k<name>`). These are detected at compile time via `needs_backtrack`.
//!
//! This is the principled split: the fast path keeps its linear-time guarantee,
//! and the rare advanced features fall back to a clean backtracker rather than
//! being rejected (à la RE2).

use js_runtime::value::JsString;

// ---- AST ------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Ast {
    Empty,
    Char(char, bool),
    Dot(bool),
    Class(Vec<(u32, u32)>, bool, bool), // ranges, negated, ignore-case
    Start(bool),                        // ^, multiline
    End(bool),                          // $, multiline
    WordBoundary(bool),                 // \b, ignore-case
    NotWordBoundary(bool),              // \B, ignore-case
    UnicodeProperty(Vec<(u32, u32)>, bool, bool, bool), // ranges, negated, ignore-case, v-mode
    UnicodeSet(UnicodeSet, bool),       // set, ignore-case
    Concat(Vec<Ast>),
    Alt(Vec<Ast>),
    Star(Box<Ast>, bool), // greedy?
    Plus(Box<Ast>, bool),
    Quest(Box<Ast>, bool),
    /// A bounded repetition kept compact when eagerly expanding it would
    /// create an unreasonably large AST/instruction stream.
    Repeat(Box<Ast>, usize, Option<usize>, bool),
    /// Clear every capture nested in a quantified atom before one iteration.
    ResetCaptures(Box<Ast>, Vec<usize>),
    Group(Box<Ast>, usize), // (capturing group number; 0 = non-capturing)
    /// `(?=)`/`(?!)`/`(?<=)`/`(?<!)`: `(ahead, positive)`.
    Look(Box<Ast>, bool, bool),
    /// `\1` / `\k<name>`: backreference to a numbered capture group.
    Backref(Vec<usize>, bool),
    /// Temporary parse node resolved after all named captures are known.
    NamedBackref(String, bool),
}

/// A Unicode Sets (`v`) character class can contain both code points and
/// finite strings. Single-code-point strings are canonicalized into `ranges`
/// so union, intersection, and subtraction operate over one value domain.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct UnicodeSet {
    ranges: Vec<(u32, u32)>,
    strings: Vec<Vec<u32>>,
}

impl UnicodeSet {
    fn code_point(value: u32) -> Self {
        Self {
            ranges: vec![(value, value)],
            strings: Vec::new(),
        }
    }

    fn from_ranges(ranges: Vec<(u32, u32)>) -> Self {
        let mut set = Self {
            ranges,
            strings: Vec::new(),
        };
        set.normalize();
        set
    }

    fn from_strings(strings: Vec<Vec<u32>>) -> Self {
        let mut set = Self {
            ranges: Vec::new(),
            strings,
        };
        set.normalize();
        set
    }

    fn normalize(&mut self) {
        let mut ranges = std::mem::take(&mut self.ranges);
        let mut strings = Vec::new();
        for string in std::mem::take(&mut self.strings) {
            if string.len() == 1 {
                ranges.push((string[0], string[0]));
            } else {
                strings.push(string);
            }
        }
        ranges.sort_unstable();
        self.ranges = ranges
            .into_iter()
            .fold(Vec::new(), |mut out, (start, end)| {
                if let Some((_, previous_end)) = out.last_mut() {
                    if start <= previous_end.saturating_add(1) {
                        *previous_end = (*previous_end).max(end);
                        return out;
                    }
                }
                out.push((start, end));
                out
            });
        strings.sort_unstable_by(|left, right| {
            right.len().cmp(&left.len()).then_with(|| left.cmp(right))
        });
        strings.dedup();
        self.strings = strings;
    }

    fn union(mut self, other: Self) -> Self {
        self.ranges.extend(other.ranges);
        self.strings.extend(other.strings);
        self.normalize();
        self
    }

    fn intersection(self, other: Self) -> Self {
        let mut ranges = Vec::new();
        let mut left = 0;
        let mut right = 0;
        while left < self.ranges.len() && right < other.ranges.len() {
            let (a_start, a_end) = self.ranges[left];
            let (b_start, b_end) = other.ranges[right];
            let start = a_start.max(b_start);
            let end = a_end.min(b_end);
            if start <= end {
                ranges.push((start, end));
            }
            if a_end < b_end {
                left += 1;
            } else {
                right += 1;
            }
        }
        let strings = self
            .strings
            .into_iter()
            .filter(|value| {
                other
                    .strings
                    .binary_search_by(|candidate| {
                        candidate
                            .len()
                            .cmp(&value.len())
                            .reverse()
                            .then_with(|| candidate.cmp(value))
                    })
                    .is_ok()
            })
            .collect();
        let mut set = Self { ranges, strings };
        set.normalize();
        set
    }

    fn difference(self, other: Self) -> Self {
        let mut ranges = Vec::new();
        for (start, end) in self.ranges {
            let mut cursor = start;
            for &(other_start, other_end) in &other.ranges {
                if other_end < cursor {
                    continue;
                }
                if other_start > end {
                    break;
                }
                if cursor < other_start {
                    ranges.push((cursor, other_start - 1));
                }
                cursor = cursor.max(other_end.saturating_add(1));
                if cursor > end {
                    break;
                }
            }
            if cursor <= end {
                ranges.push((cursor, end));
            }
        }
        let strings = self
            .strings
            .into_iter()
            .filter(|value| !other.strings.contains(value))
            .collect();
        let mut set = Self { ranges, strings };
        set.normalize();
        set
    }

    fn complement(self) -> Result<Self, String> {
        if !self.strings.is_empty() {
            return Err("cannot negate a Unicode set containing strings".into());
        }
        Ok(Self::from_ranges(complement_code_point_ranges(
            &self.ranges,
        )))
    }

    fn min_width(&self) -> usize {
        let range_width = (!self.ranges.is_empty()).then_some(1);
        self.strings
            .iter()
            .map(Vec::len)
            .chain(range_width)
            .min()
            .unwrap_or(0)
    }
}

#[derive(Debug, Clone, Copy)]
struct Modifiers {
    ignore_case: bool,
    multiline: bool,
    dotall: bool,
}

fn modifier_bit(flag: char) -> Option<u8> {
    match flag {
        'i' => Some(1),
        'm' => Some(2),
        's' => Some(4),
        _ => None,
    }
}

fn update_modifier(value: bool, add: u8, remove: u8, bit: u8) -> bool {
    if remove & bit != 0 {
        false
    } else if add & bit != 0 {
        true
    } else {
        value
    }
}

// ---- NFA instructions (Pike VM only) --------------------------------------

#[derive(Debug, Clone)]
pub enum Insn {
    Char(char, bool),
    Class(Vec<(u32, u32)>, bool, bool),
    Dot(bool),
    Start(bool),    // ^ (checks position)
    End(bool),      // $ (checks position)
    WordB(bool),    // \b, ignore-case
    NotWordB(bool), // \B, ignore-case
    UnicodeProperty(Vec<(u32, u32)>, bool, bool, bool),
    Jmp(usize),
    Split(usize, usize),
    Save(usize),
    ClearCaptures(Vec<usize>),
    Match,
}

/// A compiled regex program (AST + optional NFA instructions + flags + groups).
#[derive(Debug, Clone)]
pub struct RegexProgram {
    /// NFA instructions for the Pike VM fast path. Empty when `needs_backtrack`.
    pub insns: Vec<Insn>,
    /// The parsed pattern AST (used by the backtracking fallback path).
    ast: Ast,
    /// Numbered capture groups (group 0 is the whole match).
    pub num_groups: usize,
    /// Named groups: `(name, group_number)` pairs, in declaration order.
    pub names: Vec<(String, usize)>,
    pub ignore_case: bool,
    pub multiline: bool,
    pub dotall: bool,
    pub unicode: bool,
    /// True iff the pattern uses lookaround or backreferences — selects the
    /// backtracking path; otherwise the Pike VM fast path is used.
    pub needs_backtrack: bool,
}

/// A match result: capture group (start, end) byte-offsets in the input.
#[derive(Debug, Clone)]
pub struct RegexMatch {
    /// UTF-8 byte offsets used only for slicing the engine's lossy host view.
    pub captures: Vec<Option<(usize, usize)>>,
    /// ECMAScript string indices (UTF-16 code units).
    pub captures_utf16: Vec<Option<(usize, usize)>>,
}

impl RegexMatch {
    pub fn full_match(&self) -> Option<(usize, usize)> {
        self.captures.get(0).copied().flatten()
    }

    pub fn full_match_utf16(&self) -> Option<(usize, usize)> {
        self.captures_utf16.first().copied().flatten()
    }

    /// Text of a capture group (group 0 = whole match), if it participated.
    pub fn group<'a>(&self, input: &'a str, n: usize) -> Option<&'a str> {
        self.captures
            .get(n)
            .and_then(|c| c.and_then(|(s, e)| input.get(s..e)))
    }
}

impl RegexProgram {
    /// Resolve a named capture to the group that participated in this match.
    /// Duplicate names are permitted across disjoint alternatives, so a name
    /// can map to more than one numbered capture while at most one is active.
    pub fn matched_named_group(&self, matched: &RegexMatch, name: &str) -> Option<usize> {
        self.names
            .iter()
            .filter(|(candidate, _)| candidate == name)
            .find_map(|(_, group)| {
                matched
                    .captures
                    .get(*group)
                    .copied()
                    .flatten()
                    .map(|_| *group)
            })
    }

    /// Unique capture names in source declaration order.
    pub fn capture_names(&self) -> Vec<&str> {
        let mut result = Vec::new();
        for (name, _) in &self.names {
            if !result.contains(&name.as_str()) {
                result.push(name.as_str());
            }
        }
        result
    }
}

// ---- Parser (pattern string → AST) ----------------------------------------

struct Parser<'a> {
    chars: &'a [char],
    pos: usize,
    group_count: usize,
    names: Vec<(String, usize)>,
    unicode: bool,
    unicode_sets: bool,
    modifiers: Modifiers,
}

impl<'a> Parser<'a> {
    fn parse(
        pattern: &'a str,
        unicode: bool,
        unicode_sets: bool,
        modifiers: Modifiers,
    ) -> Result<(Ast, usize, Vec<(String, usize)>), String> {
        let chars: Vec<char> = pattern.chars().collect();
        let mut p = Parser {
            chars: &chars,
            pos: 0,
            group_count: 0,
            names: Vec::new(),
            unicode,
            unicode_sets,
            modifiers,
        };
        let mut ast = p.parse_alt()?;
        if p.pos < p.chars.len() {
            return Err(format!("unexpected '{}' at {}", p.chars[p.pos], p.pos));
        }
        validate_duplicate_named_groups(&ast, &p.names)?;
        resolve_named_backrefs(&mut ast, &p.names, unicode)?;
        if unicode {
            validate_unicode_backrefs(&ast, p.group_count)?;
        }
        Ok((ast, p.group_count, p.names))
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }
    fn peek2(&self) -> Option<char> {
        self.chars.get(self.pos + 1).copied()
    }
    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += 1;
        Some(c)
    }

    /// alternation: concat ('|' concat)*
    fn parse_alt(&mut self) -> Result<Ast, String> {
        let first = self.parse_concat()?;
        if self.peek() != Some('|') {
            return Ok(first);
        }
        let mut alts = vec![first];
        while self.peek() == Some('|') {
            self.bump();
            alts.push(self.parse_concat()?);
        }
        Ok(Ast::Alt(alts))
    }

    /// concatenation: quantified*
    fn parse_concat(&mut self) -> Result<Ast, String> {
        let mut parts = Vec::new();
        loop {
            match self.peek() {
                None | Some('|') | Some(')') => break,
                _ => parts.push(self.parse_quant()?),
            }
        }
        if parts.len() == 1 {
            Ok(parts.pop().unwrap())
        } else if parts.is_empty() {
            Ok(Ast::Empty)
        } else {
            Ok(Ast::Concat(parts))
        }
    }

    /// quantified: atom ('*' | '+' | '?' | '{n,m}') ('?')?
    fn parse_quant(&mut self) -> Result<Ast, String> {
        let atom = self.parse_atom()?;
        if self.unicode && matches!(atom, Ast::Look(..)) && self.quantifier_starts_here() {
            return Err("lookahead assertions cannot be quantified in Unicode mode".into());
        }
        let quantified = match self.peek() {
            Some('*') => {
                self.bump();
                let lazy = self.peek() == Some('?');
                if lazy {
                    self.bump();
                }
                Ast::Star(Box::new(reset_quantified_captures(atom)), !lazy)
            }
            Some('+') => {
                self.bump();
                let lazy = self.peek() == Some('?');
                if lazy {
                    self.bump();
                }
                Ast::Plus(Box::new(reset_quantified_captures(atom)), !lazy)
            }
            Some('?') => {
                self.bump();
                let lazy = self.peek() == Some('?');
                if lazy {
                    self.bump();
                }
                Ast::Quest(Box::new(reset_quantified_captures(atom)), !lazy)
            }
            Some('{') => {
                let save = self.pos;
                self.bump(); // {
                if let Some((min, max)) = self.try_braces()? {
                    let greedy = self.peek() != Some('?');
                    if !greedy {
                        self.bump();
                    }
                    make_repeat(reset_quantified_captures(atom), min, max, greedy)
                } else {
                    // Not a valid `{n,m}` — treat '{' as a literal.
                    self.pos = save;
                    atom
                }
            }
            _ => atom,
        };
        if self.quantifier_starts_here() {
            return Err("nothing to repeat".into());
        }
        Ok(quantified)
    }

    fn quantifier_starts_here(&self) -> bool {
        match self.peek() {
            Some('*' | '+' | '?') => true,
            Some('{') => {
                let mut pos = self.pos + 1;
                let digit_start = pos;
                while self.chars.get(pos).is_some_and(char::is_ascii_digit) {
                    pos += 1;
                }
                if pos == digit_start {
                    return false;
                }
                if self.chars.get(pos) == Some(&',') {
                    pos += 1;
                    while self.chars.get(pos).is_some_and(char::is_ascii_digit) {
                        pos += 1;
                    }
                }
                self.chars.get(pos) == Some(&'}')
            }
            _ => false,
        }
    }

    fn try_braces(&mut self) -> Result<Option<(usize, Option<usize>)>, String> {
        let start = self.pos;
        while self.peek().map_or(false, |c| c.is_ascii_digit()) {
            self.bump();
        }
        if self.pos == start {
            return Ok(None);
        }
        let min: usize = self.chars[start..self.pos]
            .iter()
            .collect::<String>()
            .parse()
            .map_err(|_| "regular expression quantifier is too large")?;
        let max = if self.peek() == Some(',') {
            self.bump();
            let s = self.pos;
            while self.peek().map_or(false, |c| c.is_ascii_digit()) {
                self.bump();
            }
            if s == self.pos {
                None
            } else {
                Some(
                    self.chars[s..self.pos]
                        .iter()
                        .collect::<String>()
                        .parse()
                        .map_err(|_| "regular expression quantifier is too large")?,
                )
            }
        } else {
            Some(min)
        };
        if self.peek() == Some('}') {
            self.bump();
            if max.is_some_and(|max| max < min) {
                Err("regular expression quantifier range is out of order".into())
            } else {
                Ok(Some((min, max)))
            }
        } else {
            Ok(None)
        }
    }

    /// atom: literal | '.' | '[' ... ']' | '(' ... ')' | '\' escape | '^' | '$'
    fn parse_atom(&mut self) -> Result<Ast, String> {
        if self.quantifier_starts_here() {
            return Err("nothing to repeat".into());
        }
        match self.bump() {
            Some('.') => Ok(Ast::Dot(self.modifiers.dotall)),
            Some('^') => Ok(Ast::Start(self.modifiers.multiline)),
            Some('$') => Ok(Ast::End(self.modifiers.multiline)),
            Some('(') => self.parse_group(),
            Some('[') => self.parse_class(),
            Some('\\') => self.parse_escape(),
            Some(']' | '{' | '}') if self.unicode => {
                Err("unescaped syntax character in Unicode pattern".into())
            }
            Some(c) => Ok(Ast::Char(c, self.modifiers.ignore_case)),
            None => Err("unexpected end".into()),
        }
    }

    fn parse_group(&mut self) -> Result<Ast, String> {
        if self.peek() == Some('?') {
            self.bump();
            match self.peek() {
                Some(':') => {
                    self.bump();
                    let inner = self.parse_alt()?;
                    self.expect_close()?;
                    Ok(inner)
                }
                Some('=') => {
                    self.bump();
                    let inner = self.parse_alt()?;
                    self.expect_close()?;
                    Ok(Ast::Look(Box::new(inner), true, true))
                }
                Some('!') => {
                    self.bump();
                    let inner = self.parse_alt()?;
                    self.expect_close()?;
                    Ok(Ast::Look(Box::new(inner), true, false))
                }
                Some('<') => match self.peek2() {
                    Some('=') => {
                        self.bump();
                        self.bump();
                        let inner = self.parse_alt()?;
                        self.expect_close()?;
                        Ok(Ast::Look(Box::new(inner), false, true))
                    }
                    Some('!') => {
                        self.bump();
                        self.bump();
                        let inner = self.parse_alt()?;
                        self.expect_close()?;
                        Ok(Ast::Look(Box::new(inner), false, false))
                    }
                    _ => {
                        // named capturing group: (?<name>...)
                        self.bump(); // consume '<'
                        let name = self.read_group_name()?;
                        self.group_count += 1;
                        let num = self.group_count;
                        self.names.push((name, num));
                        let inner = self.parse_alt()?;
                        self.expect_close()?;
                        Ok(Ast::Group(Box::new(inner), num))
                    }
                },
                Some('P') if self.peek2() == Some('<') => {
                    // Python-style named group (?P<name>...)
                    self.bump();
                    self.bump(); // P <
                    let name = self.read_group_name()?;
                    self.group_count += 1;
                    let num = self.group_count;
                    self.names.push((name, num));
                    let inner = self.parse_alt()?;
                    self.expect_close()?;
                    Ok(Ast::Group(Box::new(inner), num))
                }
                Some('i' | 'm' | 's' | '-') => self.parse_modifier_group(),
                _ => Err("bad group prefix".into()),
            }
        } else {
            self.group_count += 1;
            let num = self.group_count;
            let inner = self.parse_alt()?;
            self.expect_close()?;
            Ok(Ast::Group(Box::new(inner), num))
        }
    }

    fn parse_modifier_group(&mut self) -> Result<Ast, String> {
        let outer = self.modifiers;
        let mut add = 0u8;
        while let Some(bit) = self.peek().and_then(modifier_bit) {
            if add & bit != 0 {
                return Err("duplicate regular expression modifier".into());
            }
            add |= bit;
            self.bump();
        }
        let mut remove = 0u8;
        if self.peek() == Some('-') {
            self.bump();
            while let Some(bit) = self.peek().and_then(modifier_bit) {
                if remove & bit != 0 {
                    return Err("duplicate regular expression modifier".into());
                }
                remove |= bit;
                self.bump();
            }
        }
        if add == 0 && remove == 0 || add & remove != 0 || self.bump() != Some(':') {
            return Err("invalid regular expression modifier group".into());
        }
        self.modifiers = Modifiers {
            ignore_case: update_modifier(outer.ignore_case, add, remove, 1),
            multiline: update_modifier(outer.multiline, add, remove, 2),
            dotall: update_modifier(outer.dotall, add, remove, 4),
        };
        let result = self.parse_alt().and_then(|inner| {
            self.expect_close()?;
            Ok(inner)
        });
        self.modifiers = outer;
        result
    }

    fn expect_close(&mut self) -> Result<(), String> {
        if self.peek() == Some(')') {
            self.bump();
            Ok(())
        } else {
            Err("missing )".into())
        }
    }

    /// Read a group name terminated by '>' (after `(?<` / `\k<`).
    fn read_group_name(&mut self) -> Result<String, String> {
        let mut name = String::new();
        while self.peek().is_some_and(|c| c != '>') {
            let character = if self.peek() == Some('\\') {
                self.bump();
                if self.bump() != Some('u') {
                    return Err("group name escape must be a Unicode escape".into());
                }
                self.read_group_name_unicode_escape()?
            } else {
                self.read_group_name_literal()?
            };
            let valid = if name.is_empty() {
                character == '$' || character == '_' || js_lexer::is_id_start(character)
            } else {
                character == '$'
                    || character == '_'
                    || character == '\u{200c}'
                    || character == '\u{200d}'
                    || js_lexer::is_id_continue(character)
            };
            if !valid {
                return Err("invalid capture group name".into());
            }
            name.push(character);
        }
        if name.is_empty() {
            return Err("empty group name".into());
        }
        if self.bump() != Some('>') {
            return Err("unterminated group name".into());
        }
        Ok(name)
    }

    fn read_group_name_literal(&mut self) -> Result<char, String> {
        let first = self.bump().ok_or("unterminated group name")?;
        let Some(high) = tape_surrogate_unit(first).filter(|unit| (0xD800..=0xDBFF).contains(unit))
        else {
            return Ok(first);
        };
        let Some(low) = self
            .peek()
            .and_then(tape_surrogate_unit)
            .filter(|unit| (0xDC00..=0xDFFF).contains(unit))
        else {
            return Err("invalid capture group name".into());
        };
        self.bump();
        let scalar = 0x10000 + ((u32::from(high) - 0xD800) << 10) + (u32::from(low) - 0xDC00);
        char::from_u32(scalar).ok_or_else(|| "invalid capture group name".into())
    }

    fn read_group_name_unicode_escape(&mut self) -> Result<char, String> {
        if self.peek() == Some('{') {
            return self.read_unicode_escape();
        }
        let high = self.read_fixed_hex_value(4)?;
        if (0xD800..=0xDBFF).contains(&high)
            && self.chars.get(self.pos) == Some(&'\\')
            && self.chars.get(self.pos + 1) == Some(&'u')
        {
            let saved = self.pos;
            self.pos += 2;
            if let Ok(low) = self.read_fixed_hex_value(4) {
                if (0xDC00..=0xDFFF).contains(&low) {
                    let scalar = 0x10000 + ((high - 0xD800) << 10) + (low - 0xDC00);
                    return char::from_u32(scalar)
                        .ok_or_else(|| "invalid capture group name".into());
                }
            }
            self.pos = saved;
        }
        char::from_u32(high).ok_or_else(|| "invalid capture group name".into())
    }

    fn read_fixed_hex_value(&mut self, digits: usize) -> Result<u32, String> {
        let start = self.pos;
        let end = start + digits;
        if end > self.chars.len() || !self.chars[start..end].iter().all(char::is_ascii_hexdigit) {
            return Err("invalid hexadecimal escape".into());
        }
        let value = u32::from_str_radix(&self.chars[start..end].iter().collect::<String>(), 16)
            .map_err(|_| "invalid hexadecimal escape")?;
        self.pos = end;
        Ok(value)
    }

    fn parse_class(&mut self) -> Result<Ast, String> {
        if self.unicode_sets {
            return self.parse_unicode_set_class();
        }
        let negated = self.peek() == Some('^');
        if negated {
            self.bump();
        }
        let mut ranges = Vec::new();
        loop {
            match self.peek() {
                None => return Err("unterminated class".into()),
                Some(']') => {
                    self.bump();
                    break;
                }
                _ => {
                    let left = if self.peek() == Some('\\') {
                        self.bump();
                        self.class_escape_ranges()?
                    } else {
                        let value = pattern_code_point(self.bump().unwrap());
                        vec![(value, value)]
                    };
                    if self.peek() != Some('-') || self.chars.get(self.pos + 1) == Some(&']') {
                        ranges.extend(left);
                        continue;
                    }

                    self.bump();
                    let right = if self.peek() == Some('\\') {
                        self.bump();
                        self.class_escape_ranges()?
                    } else {
                        let value = pattern_code_point(self.bump().unwrap_or('\0'));
                        vec![(value, value)]
                    };

                    let left_singleton = left.len() == 1 && left[0].0 == left[0].1;
                    let right_singleton = right.len() == 1 && right[0].0 == right[0].1;
                    if left_singleton && right_singleton {
                        if left[0].0 > right[0].0 {
                            return Err("character class range is out of order".into());
                        }
                        ranges.push((left[0].0, right[0].0));
                    } else if self.unicode {
                        return Err("character class escape cannot be a range endpoint".into());
                    } else {
                        ranges.extend(left);
                        ranges.push((u32::from('-'), u32::from('-')));
                        ranges.extend(right);
                    }
                }
            }
        }
        Ok(Ast::Class(ranges, negated, self.modifiers.ignore_case))
    }

    fn parse_unicode_set_class(&mut self) -> Result<Ast, String> {
        let negated = self.peek() == Some('^');
        if negated {
            self.bump();
        }
        if self.peek() == Some(']') {
            self.bump();
            let set = if negated {
                UnicodeSet::default().complement()?
            } else {
                UnicodeSet::default()
            };
            return Ok(Ast::UnicodeSet(set, self.modifiers.ignore_case));
        }

        let first = self.parse_unicode_set_operand()?;
        let mut set = first;
        let operator = if self.peek() == Some('&') && self.peek2() == Some('&') {
            Some("&&")
        } else if self.peek() == Some('-') && self.peek2() == Some('-') {
            Some("--")
        } else {
            None
        };

        if let Some(operator) = operator {
            while self.peek() == operator.chars().next() && self.peek2() == operator.chars().nth(1)
            {
                self.pos += 2;
                let right = self.parse_unicode_set_operand()?;
                set = if operator == "&&" {
                    set.intersection(right)
                } else {
                    set.difference(right)
                };
            }
            if self.peek() != Some(']') {
                return Err("cannot mix Unicode set operators".into());
            }
        } else {
            while self.peek() != Some(']') {
                if self.peek().is_none() {
                    return Err("unterminated Unicode set character class".into());
                }
                set = set.union(self.parse_unicode_set_operand()?);
            }
        }
        self.bump();
        if negated {
            set = set.complement()?;
        }
        Ok(Ast::UnicodeSet(set, self.modifiers.ignore_case))
    }

    fn parse_unicode_set_operand(&mut self) -> Result<UnicodeSet, String> {
        if self.peek() == Some('[') {
            self.bump();
            let Ast::UnicodeSet(set, _) = self.parse_unicode_set_class()? else {
                unreachable!("Unicode Sets parser must produce a set")
            };
            return Ok(set);
        }

        let mut left = self.parse_unicode_set_atom()?;
        if left.ranges.len() == 1
            && left.ranges[0].0 == left.ranges[0].1
            && left.strings.is_empty()
            && self.peek() == Some('-')
            && self.peek2() != Some('-')
            && self.chars.get(self.pos + 1) != Some(&']')
        {
            self.bump();
            let right = self.parse_unicode_set_atom()?;
            if right.ranges.len() != 1
                || right.ranges[0].0 != right.ranges[0].1
                || !right.strings.is_empty()
            {
                return Err("Unicode set range endpoint must be a character".into());
            }
            if left.ranges[0].0 > right.ranges[0].0 {
                return Err("character class range is out of order".into());
            }
            left.ranges[0].1 = right.ranges[0].0;
        }
        Ok(left)
    }

    fn parse_unicode_set_atom(&mut self) -> Result<UnicodeSet, String> {
        let Some(character) = self.bump() else {
            return Err("unterminated Unicode set character class".into());
        };
        if character != '\\' {
            if matches!(character, ']' | '(' | ')' | '{' | '}' | '/' | '-' | '|')
                || (is_reserved_double_punctuator(character) && self.peek() == Some(character))
            {
                return Err("unescaped character is not allowed in a Unicode set".into());
            }
            return Ok(UnicodeSet::code_point(pattern_code_point(character)));
        }

        let escaped = self.bump().ok_or("bad Unicode set escape")?;
        match escaped {
            'q' => self.parse_class_string_disjunction(),
            'p' | 'P' => {
                let property = self.read_unicode_property_name()?;
                if let Some(strings) = unicode_string_property(&property) {
                    if escaped == 'P' {
                        return Err("a Unicode property of strings cannot be negated".into());
                    }
                    Ok(UnicodeSet::from_strings(strings))
                } else {
                    let ranges = unicode_property_ranges(&property)
                        .ok_or_else(|| format!("invalid Unicode property escape: {property}"))?;
                    let set = UnicodeSet::from_ranges(ranges);
                    if escaped == 'P' {
                        set.complement()
                    } else {
                        Ok(set)
                    }
                }
            }
            'd' => Ok(UnicodeSet::from_ranges(vec![(
                u32::from('0'),
                u32::from('9'),
            )])),
            'D' => UnicodeSet::from_ranges(vec![(u32::from('0'), u32::from('9'))]).complement(),
            'w' => Ok(UnicodeSet::from_ranges(vec![
                (u32::from('0'), u32::from('9')),
                (u32::from('A'), u32::from('Z')),
                (u32::from('_'), u32::from('_')),
                (u32::from('a'), u32::from('z')),
            ])),
            'W' => UnicodeSet::from_ranges(vec![
                (u32::from('0'), u32::from('9')),
                (u32::from('A'), u32::from('Z')),
                (u32::from('_'), u32::from('_')),
                (u32::from('a'), u32::from('z')),
            ])
            .complement(),
            's' => Ok(UnicodeSet::from_ranges(regexp_whitespace_ranges())),
            'S' => UnicodeSet::from_ranges(regexp_whitespace_ranges()).complement(),
            'b' => Ok(UnicodeSet::code_point(0x08)),
            'f' => Ok(UnicodeSet::code_point(0x0c)),
            'n' => Ok(UnicodeSet::code_point(0x0a)),
            'r' => Ok(UnicodeSet::code_point(0x0d)),
            't' => Ok(UnicodeSet::code_point(0x09)),
            'v' => Ok(UnicodeSet::code_point(0x0b)),
            'x' => Ok(UnicodeSet::code_point(pattern_code_point(
                self.read_fixed_hex_escape(2)?,
            ))),
            'u' => Ok(UnicodeSet::code_point(pattern_code_point(
                self.read_unicode_escape()?,
            ))),
            character if is_unicode_set_syntax_character(character) => {
                Ok(UnicodeSet::code_point(pattern_code_point(character)))
            }
            _ => Err("invalid escape in Unicode set character class".into()),
        }
    }

    fn read_unicode_property_name(&mut self) -> Result<String, String> {
        if self.bump() != Some('{') {
            return Err("invalid Unicode property escape".into());
        }
        let start = self.pos;
        while self.peek().is_some_and(|character| character != '}') {
            self.bump();
        }
        if start == self.pos || self.bump() != Some('}') {
            return Err("invalid Unicode property escape".into());
        }
        Ok(self.chars[start..self.pos - 1].iter().collect())
    }

    fn parse_class_string_disjunction(&mut self) -> Result<UnicodeSet, String> {
        if self.bump() != Some('{') {
            return Err("invalid class string disjunction".into());
        }
        let mut alternatives = vec![Vec::new()];
        loop {
            match self.bump() {
                None => return Err("unterminated class string disjunction".into()),
                Some('}') => break,
                Some('|') => alternatives.push(Vec::new()),
                Some('\\') => {
                    let escaped = self.bump().ok_or("bad class string escape")?;
                    let value = match escaped {
                        'b' => 0x08,
                        'f' => 0x0c,
                        'n' => 0x0a,
                        'r' => 0x0d,
                        't' => 0x09,
                        'v' => 0x0b,
                        'x' => pattern_code_point(self.read_fixed_hex_escape(2)?),
                        'u' => pattern_code_point(self.read_unicode_escape()?),
                        character if is_unicode_set_syntax_character(character) => {
                            pattern_code_point(character)
                        }
                        _ => return Err("invalid class string escape".into()),
                    };
                    alternatives.last_mut().unwrap().push(value);
                }
                Some(character) => alternatives
                    .last_mut()
                    .unwrap()
                    .push(pattern_code_point(character)),
            }
        }
        Ok(UnicodeSet::from_strings(alternatives))
    }

    fn class_escape_ranges(&mut self) -> Result<Vec<(u32, u32)>, String> {
        let c = self.bump().ok_or("bad class escape")?;
        let singleton = |value: char| {
            let value = pattern_code_point(value);
            vec![(value, value)]
        };
        let digits = vec![(u32::from('0'), u32::from('9'))];
        let word = vec![
            (u32::from('0'), u32::from('9')),
            (u32::from('A'), u32::from('Z')),
            (u32::from('_'), u32::from('_')),
            (u32::from('a'), u32::from('z')),
        ];
        let whitespace = regexp_whitespace_ranges();
        Ok(match c {
            'd' => digits,
            'D' => complement_code_point_ranges(&digits),
            'w' => word,
            'W' => complement_code_point_ranges(&word),
            's' => whitespace,
            'S' => complement_code_point_ranges(&whitespace),
            '0' if self.unicode && self.peek().is_some_and(|next| next.is_ascii_digit()) => {
                return Err("legacy octal escape is not allowed in Unicode mode".into());
            }
            '0' => singleton('\0'),
            'b' => singleton('\u{0008}'),
            'f' => singleton('\u{000C}'),
            'n' => singleton('\n'),
            't' => singleton('\t'),
            'r' => singleton('\r'),
            'v' => singleton('\u{000B}'),
            'x' => singleton(self.read_fixed_hex_escape(2)?),
            'u' => singleton(self.read_unicode_escape()?),
            'c' if self.peek().is_some_and(|next| next.is_ascii_alphabetic()) => {
                let letter = self.bump().unwrap() as u32;
                let value = (letter % 32) as u8 as char;
                singleton(value)
            }
            'p' | 'P' if self.unicode && !self.unicode_sets => {
                let negated = c == 'P';
                if self.bump() != Some('{') {
                    return Err("invalid Unicode property escape".into());
                }
                let start = self.pos;
                while self.peek().is_some_and(|ch| ch != '}') {
                    self.bump();
                }
                if start == self.pos || self.bump() != Some('}') {
                    return Err("invalid Unicode property escape".into());
                }
                let property: String = self.chars[start..self.pos - 1].iter().collect();
                let ranges = unicode_property_ranges(&property)
                    .ok_or_else(|| format!("invalid Unicode property escape: {property}"))?;
                if negated {
                    complement_code_point_ranges(&ranges)
                } else {
                    ranges
                }
            }
            character if self.unicode && !is_unicode_class_identity_escape(character) => {
                return Err("invalid identity escape in Unicode character class".into());
            }
            _ => singleton(c),
        })
    }

    fn parse_escape(&mut self) -> Result<Ast, String> {
        let c = self.bump().ok_or("trailing backslash")?;
        match c {
            'd' => Ok(Ast::Class(
                vec![(u32::from('0'), u32::from('9'))],
                false,
                self.modifiers.ignore_case,
            )),
            'D' => Ok(Ast::Class(
                vec![(u32::from('0'), u32::from('9'))],
                true,
                self.modifiers.ignore_case,
            )),
            'w' => Ok(Ast::Class(
                vec![
                    (u32::from('a'), u32::from('z')),
                    (u32::from('A'), u32::from('Z')),
                    (u32::from('0'), u32::from('9')),
                    (u32::from('_'), u32::from('_')),
                ],
                false,
                self.modifiers.ignore_case,
            )),
            'W' => Ok(Ast::Class(
                vec![
                    (u32::from('a'), u32::from('z')),
                    (u32::from('A'), u32::from('Z')),
                    (u32::from('0'), u32::from('9')),
                    (u32::from('_'), u32::from('_')),
                ],
                true,
                self.modifiers.ignore_case,
            )),
            's' => Ok(Ast::Class(
                regexp_whitespace_ranges(),
                false,
                self.modifiers.ignore_case,
            )),
            'S' => Ok(Ast::Class(
                regexp_whitespace_ranges(),
                true,
                self.modifiers.ignore_case,
            )),
            'b' => Ok(Ast::WordBoundary(self.modifiers.ignore_case)),
            'B' => Ok(Ast::NotWordBoundary(self.modifiers.ignore_case)),
            'p' | 'P' if self.unicode => {
                let negated = c == 'P';
                let property = self.read_unicode_property_name()?;
                if let Some(strings) = unicode_string_property(&property) {
                    if !self.unicode_sets || negated {
                        return Err("invalid Unicode property of strings escape".into());
                    }
                    return Ok(Ast::UnicodeSet(
                        UnicodeSet::from_strings(strings),
                        self.modifiers.ignore_case,
                    ));
                }
                let ranges = unicode_property_ranges(&property)
                    .ok_or_else(|| format!("invalid Unicode property escape: {property}"))?;
                Ok(Ast::UnicodeProperty(
                    ranges,
                    negated,
                    self.modifiers.ignore_case,
                    self.unicode_sets,
                ))
            }
            '0' if self.unicode && self.peek().is_some_and(|next| next.is_ascii_digit()) => {
                Err("legacy octal escape is not allowed in Unicode mode".into())
            }
            '0' => Ok(Ast::Char('\0', self.modifiers.ignore_case)),
            'f' => Ok(Ast::Char('\u{000C}', self.modifiers.ignore_case)),
            'n' => Ok(Ast::Char('\n', self.modifiers.ignore_case)),
            't' => Ok(Ast::Char('\t', self.modifiers.ignore_case)),
            'r' => Ok(Ast::Char('\r', self.modifiers.ignore_case)),
            'v' => Ok(Ast::Char('\u{000B}', self.modifiers.ignore_case)),
            'x' => Ok(Ast::Char(
                self.read_fixed_hex_escape(2)?,
                self.modifiers.ignore_case,
            )),
            'u' => Ok(Ast::Char(
                self.read_unicode_escape()?,
                self.modifiers.ignore_case,
            )),
            'c' if self.peek().is_some_and(|next| next.is_ascii_alphabetic()) => {
                let letter = self.bump().unwrap() as u32;
                Ok(Ast::Char(
                    char::from_u32(letter % 32).unwrap(),
                    self.modifiers.ignore_case,
                ))
            }
            'k' => {
                // named backreference: \k<name> or \k'name'
                let after_k = self.pos;
                match self.read_backref_name() {
                    Ok(name) => Ok(Ast::NamedBackref(name, self.modifiers.ignore_case)),
                    Err(error) if !self.unicode => {
                        // Annex B web compat: a malformed name makes the `\k`
                        // a literal `k`; the remaining text re-parses as
                        // ordinary pattern atoms (a well-formed but UNDEFINED
                        // name falls back in `resolve_named_backrefs`).
                        self.pos = after_k;
                        Ok(Ast::Char('k', self.modifiers.ignore_case))
                    }
                    Err(error) => Err(error),
                }
            }
            ch if ch.is_ascii_digit() && ch != '0' => {
                // numeric backreference \1..\9 (possibly multi-digit, take greedy)
                let mut digits = String::from(ch);
                while let Some(d) = self.peek() {
                    if d.is_ascii_digit() {
                        digits.push(d);
                        self.bump();
                    } else {
                        break;
                    }
                }
                let num: usize = digits.parse().unwrap();
                Ok(Ast::Backref(vec![num], self.modifiers.ignore_case))
            }
            character if self.unicode && !is_unicode_atom_identity_escape(character) => {
                Err("invalid identity escape in Unicode pattern".into())
            }
            _ => Ok(Ast::Char(c, self.modifiers.ignore_case)), // Annex B identity escape
        }
    }

    fn read_backref_name(&mut self) -> Result<String, String> {
        match self.peek() {
            Some('<') => {
                self.bump();
                self.read_group_name()
            }
            Some('\'') => {
                self.bump();
                let start = self.pos;
                while let Some(c) = self.peek() {
                    if c == '\'' {
                        break;
                    }
                    self.bump();
                }
                if self.peek() != Some('\'') {
                    return Err("unterminated backref name".into());
                }
                let name: String = self.chars[start..self.pos].iter().collect();
                self.bump();
                Ok(name)
            }
            _ => Err("expected < or ' after \\k".into()),
        }
    }

    fn read_fixed_hex_escape(&mut self, digits: usize) -> Result<char, String> {
        let start = self.pos;
        let end = start + digits;
        if end > self.chars.len() || !self.chars[start..end].iter().all(char::is_ascii_hexdigit) {
            return Err("invalid hexadecimal escape".into());
        }
        let value = u32::from_str_radix(&self.chars[start..end].iter().collect::<String>(), 16)
            .map_err(|_| "invalid hexadecimal escape")?;
        self.pos = end;

        if digits == 4 && self.unicode && (0xD800..=0xDBFF).contains(&value) {
            let trail_start = self.pos;
            if self.chars.get(trail_start) == Some(&'\\')
                && self.chars.get(trail_start + 1) == Some(&'u')
                && trail_start + 6 <= self.chars.len()
                && self.chars[trail_start + 2..trail_start + 6]
                    .iter()
                    .all(char::is_ascii_hexdigit)
            {
                let trail = u32::from_str_radix(
                    &self.chars[trail_start + 2..trail_start + 6]
                        .iter()
                        .collect::<String>(),
                    16,
                )
                .unwrap();
                if (0xDC00..=0xDFFF).contains(&trail) {
                    self.pos += 6;
                    let scalar = 0x10000 + ((value - 0xD800) << 10) + (trail - 0xDC00);
                    return char::from_u32(scalar).ok_or_else(|| "invalid Unicode escape".into());
                }
            }
        }

        if (0xD800..=0xDFFF).contains(&value) {
            Ok(code_unit_tape_char(value as u16))
        } else {
            char::from_u32(value).ok_or_else(|| "invalid Unicode escape".into())
        }
    }

    fn read_unicode_escape(&mut self) -> Result<char, String> {
        if self.peek() != Some('{') {
            return self.read_fixed_hex_escape(4);
        }
        self.bump();
        let start = self.pos;
        while self.peek().is_some_and(|c| c.is_ascii_hexdigit()) {
            self.bump();
        }
        if self.pos == start || self.peek() != Some('}') {
            return Err("invalid Unicode code point escape".into());
        }
        let value =
            u32::from_str_radix(&self.chars[start..self.pos].iter().collect::<String>(), 16)
                .map_err(|_| "invalid Unicode code point escape")?;
        self.bump();
        char::from_u32(value).ok_or_else(|| "invalid Unicode code point escape".into())
    }
}

/// Resolve `\k<name>` backreferences to their capture-group numbers. In
/// Unicode mode an unknown name is an error; non-Unicode patterns fall back to
/// the Annex B legacy reading — the `\k` matches a literal `k` and the
/// surrounding `<name>` text stays literal (ECMA-262 B.1.4 web compat).
fn resolve_named_backrefs(
    ast: &mut Ast,
    names: &[(String, usize)],
    unicode: bool,
) -> Result<(), String> {
    match ast {
        Ast::NamedBackref(name, ignore_case) => {
            let numbers: Vec<_> = names
                .iter()
                .filter_map(|(candidate, number)| (candidate == name).then_some(*number))
                .collect();
            if numbers.is_empty() {
                // Annex B fallback: with NO named groups in the pattern and not
                // in Unicode mode, `\k` reads as a literal `k` followed by the
                // literal `<name>` text. (Any pattern with named groups was
                // rejected by the validator before reaching here.)
                if !unicode && names.is_empty() {
                    let ignore = *ignore_case;
                    let mut literal = vec![Ast::Char('k', ignore)];
                    literal.extend(
                        format!("<{name}>")
                            .chars()
                            .map(|c| Ast::Char(c, ignore)),
                    );
                    *ast = Ast::Concat(literal);
                    return Ok(());
                }
                return Err(format!("unknown group name '{name}'"));
            }
            *ast = Ast::Backref(numbers, *ignore_case);
        }
        Ast::Concat(nodes) | Ast::Alt(nodes) => {
            for node in nodes {
                resolve_named_backrefs(node, names, unicode)?;
            }
        }
        Ast::Star(node, _)
        | Ast::Plus(node, _)
        | Ast::Quest(node, _)
        | Ast::Repeat(node, ..)
        | Ast::ResetCaptures(node, _)
        | Ast::Group(node, _)
        | Ast::Look(node, _, _) => resolve_named_backrefs(node, names, unicode)?,
        _ => {}
    }
    Ok(())
}

fn validate_unicode_backrefs(ast: &Ast, group_count: usize) -> Result<(), String> {
    match ast {
        Ast::Backref(numbers, _) if numbers.iter().any(|number| *number > group_count) => {
            Err("invalid decimal escape in Unicode pattern".into())
        }
        Ast::Concat(nodes) | Ast::Alt(nodes) => {
            for node in nodes {
                validate_unicode_backrefs(node, group_count)?;
            }
            Ok(())
        }
        Ast::Star(node, _)
        | Ast::Plus(node, _)
        | Ast::Quest(node, _)
        | Ast::Repeat(node, ..)
        | Ast::ResetCaptures(node, _)
        | Ast::Group(node, _)
        | Ast::Look(node, _, _) => validate_unicode_backrefs(node, group_count),
        _ => Ok(()),
    }
}

fn validate_duplicate_named_groups(ast: &Ast, names: &[(String, usize)]) -> Result<(), String> {
    let mut locations = std::collections::HashMap::<usize, Vec<(usize, usize)>>::new();
    let mut next_alt = 0usize;
    collect_group_locations(ast, &mut Vec::new(), &mut next_alt, &mut locations);
    for (index, (name, number)) in names.iter().enumerate() {
        for (other_name, other_number) in &names[..index] {
            if name != other_name {
                continue;
            }
            let left = locations.get(number).map(Vec::as_slice).unwrap_or(&[]);
            let right = locations
                .get(other_number)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let mutually_exclusive = left.iter().any(|(alt, branch)| {
                right
                    .iter()
                    .any(|(other_alt, other_branch)| alt == other_alt && branch != other_branch)
            });
            if !mutually_exclusive {
                return Err(format!("duplicate capture group name '{name}'"));
            }
        }
    }
    Ok(())
}

fn collect_group_locations(
    ast: &Ast,
    path: &mut Vec<(usize, usize)>,
    next_alt: &mut usize,
    locations: &mut std::collections::HashMap<usize, Vec<(usize, usize)>>,
) {
    match ast {
        Ast::Alt(branches) => {
            let alt = *next_alt;
            *next_alt += 1;
            for (branch, node) in branches.iter().enumerate() {
                path.push((alt, branch));
                collect_group_locations(node, path, next_alt, locations);
                path.pop();
            }
        }
        Ast::Concat(nodes) => {
            for node in nodes {
                collect_group_locations(node, path, next_alt, locations);
            }
        }
        Ast::Star(node, _)
        | Ast::Plus(node, _)
        | Ast::Quest(node, _)
        | Ast::Repeat(node, ..)
        | Ast::ResetCaptures(node, _)
        | Ast::Look(node, ..) => collect_group_locations(node, path, next_alt, locations),
        Ast::Group(node, number) => {
            locations.insert(*number, path.clone());
            collect_group_locations(node, path, next_alt, locations);
        }
        _ => {}
    }
}

fn reset_quantified_captures(atom: Ast) -> Ast {
    let mut groups = Vec::new();
    collect_group_numbers(&atom, &mut groups);
    if groups.is_empty() {
        atom
    } else {
        Ast::ResetCaptures(Box::new(atom), groups)
    }
}

fn collect_group_numbers(ast: &Ast, groups: &mut Vec<usize>) {
    match ast {
        Ast::Group(node, number) => {
            groups.push(*number);
            collect_group_numbers(node, groups);
        }
        Ast::Concat(nodes) | Ast::Alt(nodes) => {
            for node in nodes {
                collect_group_numbers(node, groups);
            }
        }
        Ast::Star(node, _)
        | Ast::Plus(node, _)
        | Ast::Quest(node, _)
        | Ast::Repeat(node, ..)
        | Ast::ResetCaptures(node, _)
        | Ast::Look(node, ..) => collect_group_numbers(node, groups),
        _ => {}
    }
}

/// Expand a bounded repetition `{min, max}` into the existing AST primitives so
/// the Pike VM (linear path) needs no new instructions.
///
/// - `{min}`  → `atom` × min
/// - `{min,}` → `atom` × min, then `atom*` (greedy or lazy)
/// - `{min,max}` → `atom` × min, then `(max - min)` optional `atom`
const MAX_EXPANDED_REPEAT: usize = 1_024;

fn make_repeat(atom: Ast, min: usize, max: Option<usize>, greedy: bool) -> Ast {
    let expansion = max.unwrap_or_else(|| min.saturating_add(1));
    if expansion > MAX_EXPANDED_REPEAT {
        return Ast::Repeat(Box::new(atom), min, max, greedy);
    }

    let mut parts = Vec::new();
    for _ in 0..min {
        parts.push(atom.clone());
    }
    match max {
        None => parts.push(Ast::Star(Box::new(atom), greedy)),
        Some(mx) => {
            let optional = mx.saturating_sub(min);
            for _ in 0..optional {
                parts.push(Ast::Quest(Box::new(atom.clone()), greedy));
            }
        }
    }
    match parts.len() {
        0 => Ast::Empty,
        1 => parts.pop().unwrap(),
        _ => Ast::Concat(parts),
    }
}

/// True iff the AST contains lookaround or backreference nodes (requires the
/// backtracking path).
fn needs_backtrack(ast: &Ast) -> bool {
    match ast {
        Ast::Look(..) | Ast::Backref(..) | Ast::NamedBackref(..) => true,
        Ast::UnicodeSet(set, _) => !set.strings.is_empty(),
        Ast::Empty
        | Ast::Char(..)
        | Ast::Dot(_)
        | Ast::Class(..)
        | Ast::Start(_)
        | Ast::End(_)
        | Ast::WordBoundary(_)
        | Ast::NotWordBoundary(_)
        | Ast::UnicodeProperty(..) => false,
        Ast::Concat(xs) | Ast::Alt(xs) => xs.iter().any(needs_backtrack),
        // RepeatMatcher must distinguish paths that arrive at the same input
        // position with different repetition state. Pike's (pc, position)
        // deduplication deliberately erases that state, so nullable star/plus
        // bodies use the continuation matcher.
        Ast::Star(x, _) | Ast::Plus(x, _) => min_match_width(x) == 0 || needs_backtrack(x),
        Ast::Quest(x, _) | Ast::ResetCaptures(x, _) => needs_backtrack(x),
        // Large bounded repetitions use the compact continuation matcher. The
        // common small form is expanded above and remains on the Pike path.
        Ast::Repeat(..) => true,
        Ast::Group(x, _) => needs_backtrack(x),
    }
}

/// Conservative lower bound on the number of input code points consumed by
/// a successful match. It is used only to reject impossible compact repeats;
/// underestimating is safe, while all arithmetic saturates for hostile input.
fn min_match_width(ast: &Ast) -> usize {
    match ast {
        Ast::Char(..) | Ast::Dot(_) | Ast::Class(..) => 1,
        Ast::Empty
        | Ast::Start(_)
        | Ast::End(_)
        | Ast::WordBoundary(_)
        | Ast::NotWordBoundary(_)
        | Ast::Look(..)
        | Ast::Backref(..)
        | Ast::NamedBackref(..) => 0,
        Ast::UnicodeProperty(..) => 1,
        Ast::UnicodeSet(set, _) => set.min_width(),
        Ast::Concat(parts) => parts.iter().fold(0usize, |width, part| {
            width.saturating_add(min_match_width(part))
        }),
        Ast::Alt(parts) => parts.iter().map(min_match_width).min().unwrap_or(0),
        Ast::Star(..) | Ast::Quest(..) => 0,
        Ast::Plus(body, _) | Ast::Group(body, _) | Ast::ResetCaptures(body, _) => {
            min_match_width(body)
        }
        Ast::Repeat(body, min, ..) => min_match_width(body).saturating_mul(*min),
    }
}

fn is_always_zero_width(ast: &Ast) -> bool {
    match ast {
        Ast::Empty
        | Ast::Start(_)
        | Ast::End(_)
        | Ast::WordBoundary(_)
        | Ast::NotWordBoundary(_)
        | Ast::Look(..) => true,
        Ast::Concat(parts) | Ast::Alt(parts) => parts.iter().all(is_always_zero_width),
        Ast::Star(body, _)
        | Ast::Plus(body, _)
        | Ast::Quest(body, _)
        | Ast::Group(body, _)
        | Ast::ResetCaptures(body, _)
        | Ast::Repeat(body, ..) => is_always_zero_width(body),
        Ast::Char(..)
        | Ast::Dot(_)
        | Ast::Class(..)
        | Ast::UnicodeProperty(..)
        | Ast::UnicodeSet(..)
        | Ast::Backref(..)
        | Ast::NamedBackref(..) => false,
    }
}

// ---- Compiler (AST → instruction list, Pike VM path) ----------------------

struct Compiler {
    insns: Vec<Insn>,
}

impl Compiler {
    fn new() -> Self {
        Compiler { insns: Vec::new() }
    }

    fn emit(&mut self, insn: Insn) -> usize {
        let i = self.insns.len();
        self.insns.push(insn);
        i
    }
    fn here(&self) -> usize {
        self.insns.len()
    }

    fn compile(&mut self, ast: &Ast) {
        match ast {
            Ast::Empty => {}
            Ast::Char(c, ignore_case) => {
                self.emit(Insn::Char(*c, *ignore_case));
            }
            Ast::Dot(dotall) => {
                self.emit(Insn::Dot(*dotall));
            }
            Ast::Class(r, n, ignore_case) => {
                self.emit(Insn::Class(r.clone(), *n, *ignore_case));
            }
            Ast::Start(multiline) => {
                self.emit(Insn::Start(*multiline));
            }
            Ast::End(multiline) => {
                self.emit(Insn::End(*multiline));
            }
            Ast::WordBoundary(ignore_case) => {
                self.emit(Insn::WordB(*ignore_case));
            }
            Ast::NotWordBoundary(ignore_case) => {
                self.emit(Insn::NotWordB(*ignore_case));
            }
            Ast::UnicodeProperty(ranges, negated, ignore_case, unicode_sets) => {
                self.emit(Insn::UnicodeProperty(
                    ranges.clone(),
                    *negated,
                    *ignore_case,
                    *unicode_sets,
                ));
            }
            Ast::UnicodeSet(set, ignore_case) => {
                debug_assert!(set.strings.is_empty());
                self.emit(Insn::Class(set.ranges.clone(), false, *ignore_case));
            }
            Ast::Concat(parts) => {
                for p in parts {
                    self.compile(p);
                }
            }
            Ast::Alt(alts) => {
                let mut jumps = Vec::new();
                for (i, alt) in alts.iter().enumerate() {
                    if i + 1 < alts.len() {
                        let split = self.emit(Insn::Split(0, 0));
                        let l1 = self.here();
                        self.compile(alt);
                        jumps.push(self.emit(Insn::Jmp(0)));
                        let l2 = self.here();
                        self.insns[split] = Insn::Split(l1, l2);
                    } else {
                        self.compile(alt);
                    }
                }
                let end = self.here();
                for j in jumps {
                    self.insns[j] = Insn::Jmp(end);
                }
            }
            Ast::Star(body, greedy) => {
                let l1 = self.here();
                let split = self.emit(Insn::Split(0, 0));
                let l2 = self.here();
                self.compile(body);
                self.emit(Insn::Jmp(l1));
                let l3 = self.here();
                self.insns[split] = if *greedy {
                    Insn::Split(l2, l3)
                } else {
                    Insn::Split(l3, l2)
                };
            }
            Ast::Plus(body, greedy) => {
                let l1 = self.here();
                self.compile(body);
                let split = self.emit(Insn::Split(0, 0));
                let l3 = self.here();
                self.insns[split] = if *greedy {
                    Insn::Split(l1, l3)
                } else {
                    Insn::Split(l3, l1)
                };
            }
            Ast::Quest(body, greedy) => {
                let split = self.emit(Insn::Split(0, 0));
                let l1 = self.here();
                self.compile(body);
                let l2 = self.here();
                self.insns[split] = if *greedy {
                    Insn::Split(l1, l2)
                } else {
                    Insn::Split(l2, l1)
                };
            }
            Ast::Group(body, n) => {
                self.emit(Insn::Save(2 * n));
                self.compile(body);
                self.emit(Insn::Save(2 * n + 1));
            }
            Ast::ResetCaptures(body, groups) => {
                self.emit(Insn::ClearCaptures(groups.clone()));
                self.compile(body);
            }
            // Lookaround / backreferences are unreachable on the Pike VM path
            // (needs_backtrack ⇒ backtracking simulator is used instead).
            Ast::Repeat(..) | Ast::Look(..) | Ast::Backref(..) | Ast::NamedBackref(..) => {}
        }
    }
}

/// Compile a pattern + flags into a [`RegexProgram`].
pub fn compile(pattern: &str, flags: &str) -> Result<RegexProgram, String> {
    let unicode = flags.contains('u') || flags.contains('v');
    let modifiers = Modifiers {
        ignore_case: flags.contains('i'),
        multiline: flags.contains('m'),
        dotall: flags.contains('s'),
    };
    let (ast, num_groups, names) = Parser::parse(pattern, unicode, flags.contains('v'), modifiers)?;
    let nb = needs_backtrack(&ast);
    let insns = if nb {
        Vec::new()
    } else {
        let mut c = Compiler::new();
        c.emit(Insn::Save(0));
        c.compile(&ast);
        c.emit(Insn::Save(1));
        c.emit(Insn::Match);
        c.insns
    };
    Ok(RegexProgram {
        insns,
        ast,
        num_groups,
        names,
        ignore_case: flags.contains('i'),
        multiline: flags.contains('m'),
        dotall: flags.contains('s'),
        unicode,
        needs_backtrack: nb,
    })
}

/// Compile an ECMAScript UTF-16 pattern without conflating lone surrogates
/// with valid Unicode scalar values used by the parser's internal tape.
pub fn compile_js_string(pattern: &JsString, flags: &str) -> Result<RegexProgram, String> {
    let mut source = String::new();
    for &unit in pattern.code_units() {
        if (0xd800..=0xdfff).contains(&unit) {
            source.push_str(&format!("\\u{unit:04x}"));
        } else {
            source.push(char::from_u32(u32::from(unit)).expect("BMP scalar"));
        }
    }
    compile(&source, flags)
}

// ---- Execution: dispatch ---------------------------------------------------

impl RegexProgram {
    /// Run the program against `input` starting at byte offset `start`.
    /// Tries each position from `start` onward (unanchored leftmost match).
    pub fn run(&self, input: &str, start: usize) -> Option<RegexMatch> {
        let tape = regex_tape(input, self.unicode);
        let (_, byte_of, _) = (&tape.chars, &tape.byte_of, &tape.utf16_of);
        let start_idx = tape_index_for_offset(&byte_of, start);
        self.run_from_tape(input, &tape, start_idx)
    }

    /// Run starting at an ECMAScript string index (UTF-16 code units).
    pub fn run_utf16(&self, input: &str, start: usize) -> Option<RegexMatch> {
        let tape = regex_tape(input, self.unicode);
        let utf16_of = &tape.utf16_of;
        let start_idx = tape_index_for_offset(&utf16_of, start);
        self.run_from_tape(input, &tape, start_idx)
    }

    /// Run against an ECMAScript UTF-16 string without conflating lone
    /// surrogates with valid Unicode scalar values.
    pub fn run_js_string(&self, input: &JsString, start: usize) -> Option<RegexMatch> {
        let tape = regex_tape_js_string(input, self.unicode);
        let start_idx = tape_index_for_offset(&tape.utf16_of, start);
        self.run_from_tape(input.as_str(), &tape, start_idx)
    }

    fn run_from_tape(&self, input: &str, tape: &RegexTape, start: usize) -> Option<RegexMatch> {
        if self.needs_backtrack {
            self.run_backtrack(input, tape, start)
        } else {
            self.run_pike(input, tape, start)
        }
    }

    /// All non-overlapping matches in `input` from `start` onward (leftmost).
    /// Used by `String.prototype.replace` with the global flag.
    pub fn find_all(&self, input: &str, start: usize) -> Vec<RegexMatch> {
        let mut out = Vec::new();
        let mut cur = start;
        let mut prev = usize::MAX;
        while cur <= input.len() && cur != prev {
            prev = cur;
            match self.run(input, cur) {
                None => break,
                Some(m) => {
                    let (s, e) = m.full_match().unwrap_or((cur, cur));
                    out.push(m);
                    cur = if e > s {
                        e
                    } else {
                        // zero-width match: step one char forward
                        input[s..]
                            .char_indices()
                            .nth(1)
                            .map(|(off, _)| s + off)
                            .unwrap_or(input.len())
                    };
                }
            }
        }
        out
    }

    // ---- Pike VM (linear path) ---------------------------------------------

    fn run_pike(&self, input: &str, tape: &RegexTape, start: usize) -> Option<RegexMatch> {
        let (chars, byte_of, utf16_of) = (&tape.chars, &tape.byte_of, &tape.utf16_of);
        for s in start..=chars.len() {
            if let Some(m) = self.pike_chars(&chars, &byte_of, &utf16_of, s, input) {
                return Some(m);
            }
        }
        None
    }

    fn pike_chars(
        &self,
        chars: &[RegexChar],
        byte_of: &[usize],
        utf16_of: &[usize],
        start: usize,
        input: &str,
    ) -> Option<RegexMatch> {
        let n = chars.len();
        let num_slots = (self.num_groups + 1) * 2;
        let vm = VmCtx {
            insns: &self.insns,
            chars,
            n,
            unicode: self.unicode,
        };

        let mut clist: Vec<(usize, Vec<Option<usize>>)> = Vec::new();
        let mut nlist: Vec<(usize, Vec<Option<usize>>)> = Vec::new();
        let mut cvisited = vec![false; self.insns.len()];
        let mut nvisited = vec![false; self.insns.len()];
        let mut accepted: Option<Vec<Option<usize>>> = None;
        let mut initial_match = None;

        vm.add(
            0,
            vec![None; num_slots],
            &mut clist,
            &mut cvisited,
            start,
            &mut initial_match,
        );
        if initial_match.is_some() {
            accepted = initial_match;
        }

        for pos in start..n {
            let c = chars[pos];
            let mut next_match = None;
            for &(pc, ref caps) in &clist {
                match &self.insns[pc] {
                    Insn::Char(ch, ignore_case) => {
                        if char_eq(c, *ch, *ignore_case, self.unicode) {
                            vm.add(
                                pc + 1,
                                caps.clone(),
                                &mut nlist,
                                &mut nvisited,
                                pos + 1,
                                &mut next_match,
                            );
                        }
                    }
                    Insn::Class(ranges, neg, ignore_case) => {
                        if class_matches(c, ranges, *neg, *ignore_case, self.unicode) {
                            vm.add(
                                pc + 1,
                                caps.clone(),
                                &mut nlist,
                                &mut nvisited,
                                pos + 1,
                                &mut next_match,
                            );
                        }
                    }
                    Insn::Dot(dotall) => {
                        if *dotall || !is_regex_line_terminator(c) {
                            vm.add(
                                pc + 1,
                                caps.clone(),
                                &mut nlist,
                                &mut nvisited,
                                pos + 1,
                                &mut next_match,
                            );
                        }
                    }
                    Insn::UnicodeProperty(ranges, negated, ignore_case, unicode_sets) => {
                        if unicode_property_matches(
                            c,
                            ranges,
                            *negated,
                            *ignore_case,
                            *unicode_sets,
                        ) {
                            vm.add(
                                pc + 1,
                                caps.clone(),
                                &mut nlist,
                                &mut nvisited,
                                pos + 1,
                                &mut next_match,
                            );
                        }
                    }
                    _ => {}
                }
                if next_match.is_some() {
                    break;
                }
            }
            if next_match.is_some() {
                accepted = next_match;
            }
            std::mem::swap(&mut clist, &mut nlist);
            nlist.clear();
            std::mem::swap(&mut cvisited, &mut nvisited);
            nvisited.fill(false);
            if clist.is_empty() {
                break;
            }
        }

        accepted.map(|caps| build_match(input, byte_of, utf16_of, &caps))
    }

    // ---- Backtracking simulator (lookaround + backrefs) --------------------

    fn run_backtrack(&self, input: &str, tape: &RegexTape, start: usize) -> Option<RegexMatch> {
        let (chars, byte_of, utf16_of) = (&tape.chars, &tape.byte_of, &tape.utf16_of);
        let num_slots = (self.num_groups + 1) * 2;
        for s in start..=chars.len() {
            let mut caps: Vec<Option<usize>> = vec![None; num_slots];
            let origin = s;
            // The top continuation records group 0 (whole match) and accepts.
            let done = |p: usize, c: &mut Vec<Option<usize>>| -> Option<usize> {
                c[0] = Some(origin);
                c[1] = Some(p);
                Some(p)
            };
            if let Some(_) = self.match_at(&self.ast, &chars, s, &mut caps, &done) {
                return Some(build_match(input, &byte_of, &utf16_of, &caps));
            }
        }
        None
    }

    /// Continuation-passing backtracking matcher over the AST.
    ///
    /// `cont(end_pos, caps)` represents "the rest of the pattern still to
    /// match" — on a successful overall match it returns `Some(final_pos)`.
    /// Each node tries every way it can match and, for each, hands control to
    /// `cont`. Capture state is mutated in place and restored (via cheap clone
    /// of the small caps vector) when a branch is abandoned.
    fn match_at(
        &self,
        node: &Ast,
        chars: &[RegexChar],
        pos: usize,
        caps: &mut Vec<Option<usize>>,
        cont: &dyn Fn(usize, &mut Vec<Option<usize>>) -> Option<usize>,
    ) -> Option<usize> {
        match node {
            Ast::Empty => cont(pos, caps),
            Ast::Char(c, ignore_case) => {
                if pos < chars.len() && char_eq(chars[pos], *c, *ignore_case, self.unicode) {
                    cont(pos + 1, caps)
                } else {
                    None
                }
            }
            Ast::Dot(dotall) => {
                if pos < chars.len() && (*dotall || !is_regex_line_terminator(chars[pos])) {
                    cont(pos + 1, caps)
                } else {
                    None
                }
            }
            Ast::Class(r, neg, ignore_case) => {
                if pos < chars.len()
                    && class_matches(chars[pos], r, *neg, *ignore_case, self.unicode)
                {
                    cont(pos + 1, caps)
                } else {
                    None
                }
            }
            Ast::Start(multiline) => {
                if pos == 0 || (*multiline && pos > 0 && chars[pos - 1].is('\n')) {
                    cont(pos, caps)
                } else {
                    None
                }
            }
            Ast::End(multiline) => {
                if pos == chars.len() || (*multiline && pos < chars.len() && chars[pos].is('\n')) {
                    cont(pos, caps)
                } else {
                    None
                }
            }
            Ast::WordBoundary(ignore_case) => {
                if is_boundary(chars, pos, *ignore_case, self.unicode) {
                    cont(pos, caps)
                } else {
                    None
                }
            }
            Ast::NotWordBoundary(ignore_case) => {
                if !is_boundary(chars, pos, *ignore_case, self.unicode) {
                    cont(pos, caps)
                } else {
                    None
                }
            }
            Ast::UnicodeProperty(ranges, negated, ignore_case, unicode_sets) => {
                if pos < chars.len()
                    && unicode_property_matches(
                        chars[pos],
                        ranges,
                        *negated,
                        *ignore_case,
                        *unicode_sets,
                    )
                {
                    cont(pos + 1, caps)
                } else {
                    None
                }
            }
            Ast::UnicodeSet(set, ignore_case) => {
                for string in &set.strings {
                    if pos + string.len() <= chars.len()
                        && string.iter().enumerate().all(|(offset, expected)| {
                            unicode_set_code_point_eq(chars[pos + offset], *expected, *ignore_case)
                        })
                    {
                        if let Some(result) = cont(pos + string.len(), caps) {
                            return Some(result);
                        }
                    }
                }
                if pos < chars.len()
                    && class_matches(chars[pos], &set.ranges, false, *ignore_case, self.unicode)
                {
                    if let Some(result) = cont(pos + 1, caps) {
                        return Some(result);
                    }
                }
                None
            }
            Ast::Concat(parts) => self.m_concat(parts, 0, chars, pos, caps, cont),
            Ast::Alt(alts) => {
                for a in alts {
                    let saved = caps.clone();
                    if let Some(p) = self.match_at(a, chars, pos, caps, cont) {
                        return Some(p);
                    }
                    *caps = saved;
                }
                None
            }
            Ast::Star(body, greedy) => self.m_star(body, *greedy, chars, pos, caps, cont),
            Ast::Plus(body, greedy) => {
                // One required copy, then a star — guard against empty matches.
                self.match_at(body, chars, pos, caps, &|p, c| {
                    if p > pos {
                        self.m_star(body, *greedy, chars, p, c, cont)
                    } else {
                        cont(p, c)
                    }
                })
            }
            Ast::Quest(body, greedy) => {
                let saved = caps.clone();
                if *greedy && !is_always_zero_width(body) {
                    if let Some(p) = self.match_at(body, chars, pos, caps, cont) {
                        return Some(p);
                    }
                    *caps = saved;
                    cont(pos, caps)
                } else {
                    if let Some(p) = cont(pos, caps) {
                        return Some(p);
                    }
                    *caps = saved;
                    self.match_at(body, chars, pos, caps, cont)
                }
            }
            Ast::Repeat(body, min, max, greedy) => {
                let body_width = min_match_width(body);
                if body_width > 0 && *min > chars.len().saturating_sub(pos) / body_width {
                    return None;
                }
                self.m_repeat(body, *min, *max, *greedy, chars, pos, caps, cont)
            }
            Ast::Group(inner, n) => {
                let slot = 2 * n;
                let save_start = caps.get(slot).copied().flatten();
                if slot < caps.len() {
                    caps[slot] = Some(pos);
                }
                let result = self.match_at(inner, chars, pos, caps, &|p, c| {
                    let save_end = c.get(slot + 1).copied().flatten();
                    if slot + 1 < c.len() {
                        c[slot + 1] = Some(p);
                    }
                    match cont(p, c) {
                        Some(r) => Some(r),
                        None => {
                            if slot + 1 < c.len() {
                                c[slot + 1] = save_end;
                            }
                            None
                        }
                    }
                });
                if result.is_none() && slot < caps.len() {
                    caps[slot] = save_start;
                }
                result
            }
            Ast::ResetCaptures(inner, groups) => {
                let saved: Vec<_> = groups
                    .iter()
                    .map(|group| {
                        let slot = 2 * group;
                        (
                            slot,
                            caps.get(slot).copied().flatten(),
                            caps.get(slot + 1).copied().flatten(),
                        )
                    })
                    .collect();
                for (slot, _, _) in &saved {
                    if *slot + 1 < caps.len() {
                        caps[*slot] = None;
                        caps[*slot + 1] = None;
                    }
                }
                let result = self.match_at(inner, chars, pos, caps, cont);
                if result.is_none() {
                    for (slot, start, end) in saved {
                        if slot + 1 < caps.len() {
                            caps[slot] = start;
                            caps[slot + 1] = end;
                        }
                    }
                }
                result
            }
            Ast::Look(inner, ahead, positive) => {
                self.m_look(inner, *ahead, *positive, chars, pos, caps, cont)
            }
            Ast::Backref(numbers, ignore_case) => {
                let capture = numbers.iter().find_map(|number| {
                    let slot = 2 * number;
                    Some((
                        caps.get(slot).copied().flatten()?,
                        caps.get(slot + 1).copied().flatten()?,
                    ))
                });
                match capture {
                    Some((s, e)) => {
                        let glen = e - s;
                        if pos + glen <= chars.len()
                            && chars[pos..pos + glen]
                                .iter()
                                .zip(&chars[s..e])
                                .all(|(a, b)| regex_char_eq(*a, *b, *ignore_case, self.unicode))
                        {
                            cont(pos + glen, caps)
                        } else {
                            None
                        }
                    }
                    None => {
                        // Unmatched group: a backreference matches the empty string.
                        cont(pos, caps)
                    }
                }
            }
            Ast::NamedBackref(..) => {
                unreachable!("named backreferences are resolved after parsing")
            }
        }
    }

    fn m_concat(
        &self,
        parts: &[Ast],
        i: usize,
        chars: &[RegexChar],
        pos: usize,
        caps: &mut Vec<Option<usize>>,
        cont: &dyn Fn(usize, &mut Vec<Option<usize>>) -> Option<usize>,
    ) -> Option<usize> {
        if i == parts.len() {
            return cont(pos, caps);
        }
        self.match_at(&parts[i], chars, pos, caps, &|p, c| {
            self.m_concat(parts, i + 1, chars, p, c, cont)
        })
    }

    /// Greedy/lazy Kleene star with empty-match loop protection: a further
    /// iteration is only attempted when it advanced the position.
    fn m_star(
        &self,
        body: &Ast,
        greedy: bool,
        chars: &[RegexChar],
        pos: usize,
        caps: &mut Vec<Option<usize>>,
        cont: &dyn Fn(usize, &mut Vec<Option<usize>>) -> Option<usize>,
    ) -> Option<usize> {
        if greedy {
            let saved = caps.clone();
            let more = self.match_at(body, chars, pos, caps, &|p, c| {
                if p > pos {
                    self.m_star(body, true, chars, p, c, cont)
                } else {
                    None
                }
            });
            if more.is_some() {
                return more;
            }
            *caps = saved;
            cont(pos, caps)
        } else {
            let saved = caps.clone();
            if let Some(p) = cont(pos, caps) {
                return Some(p);
            }
            *caps = saved;
            self.match_at(body, chars, pos, caps, &|p, c| {
                if p > pos {
                    self.m_star(body, false, chars, p, c, cont)
                } else {
                    None
                }
            })
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn m_repeat(
        &self,
        body: &Ast,
        min: usize,
        max: Option<usize>,
        greedy: bool,
        chars: &[RegexChar],
        pos: usize,
        caps: &mut Vec<Option<usize>>,
        cont: &dyn Fn(usize, &mut Vec<Option<usize>>) -> Option<usize>,
    ) -> Option<usize> {
        if is_always_zero_width(body) {
            if min == 0 && max == Some(0) {
                return cont(pos, caps);
            }
            return self.match_at(body, chars, pos, caps, cont);
        }
        self.m_repeat_from(body, 0, min, max, greedy, chars, pos, caps, cont)
    }

    #[allow(clippy::too_many_arguments)]
    fn m_repeat_from(
        &self,
        body: &Ast,
        count: usize,
        min: usize,
        max: Option<usize>,
        greedy: bool,
        chars: &[RegexChar],
        pos: usize,
        caps: &mut Vec<Option<usize>>,
        cont: &dyn Fn(usize, &mut Vec<Option<usize>>) -> Option<usize>,
    ) -> Option<usize> {
        if count < min {
            return self.match_at(body, chars, pos, caps, &|next, next_caps| {
                if next == pos && count + 1 < min {
                    return None;
                }
                self.m_repeat_from(
                    body,
                    count + 1,
                    min,
                    max,
                    greedy,
                    chars,
                    next,
                    next_caps,
                    cont,
                )
            });
        }

        let can_repeat = max.map_or(true, |limit| count < limit);
        let saved = caps.clone();
        if greedy && can_repeat {
            if let Some(result) = self.match_at(body, chars, pos, caps, &|next, next_caps| {
                if next == pos {
                    return None;
                }
                self.m_repeat_from(
                    body,
                    count + 1,
                    min,
                    max,
                    true,
                    chars,
                    next,
                    next_caps,
                    cont,
                )
            }) {
                return Some(result);
            }
            *caps = saved.clone();
        }

        if let Some(result) = cont(pos, caps) {
            return Some(result);
        }

        *caps = saved;
        if !greedy && can_repeat {
            return self.match_at(body, chars, pos, caps, &|next, next_caps| {
                if next == pos {
                    return None;
                }
                self.m_repeat_from(
                    body,
                    count + 1,
                    min,
                    max,
                    false,
                    chars,
                    next,
                    next_caps,
                    cont,
                )
            });
        }
        None
    }

    fn m_look(
        &self,
        inner: &Ast,
        ahead: bool,
        positive: bool,
        chars: &[RegexChar],
        pos: usize,
        caps: &mut Vec<Option<usize>>,
        cont: &dyn Fn(usize, &mut Vec<Option<usize>>) -> Option<usize>,
    ) -> Option<usize> {
        // Sub-match continuation: succeed and report the position reached. The
        // end position is what lookbehind compares against `pos`.
        let accept = |p: usize, _: &mut Vec<Option<usize>>| Some(p);

        if ahead {
            let saved = caps.clone();
            let matched = self.match_at(inner, chars, pos, caps, &accept);
            if positive {
                // Positive lookahead: inner must match; its captures are kept.
                if matched.is_some() {
                    cont(pos, caps)
                } else {
                    *caps = saved;
                    None
                }
            } else {
                // Negative lookahead: inner must NOT match; discard its captures.
                *caps = saved;
                if matched.is_none() {
                    cont(pos, caps)
                } else {
                    None
                }
            }
        } else {
            // Lookbehind evaluates its Pattern in reverse matching direction.
            // Run a structurally reversed AST over the complete reversed input,
            // then translate captures back to forward input coordinates.
            let reversed_chars: Vec<RegexChar> = chars.iter().rev().copied().collect();
            let reversed_pos = chars.len() - pos;
            let reversed_inner = reverse_for_lookbehind(inner);
            let mut lookbehind_groups = Vec::new();
            collect_group_numbers(inner, &mut lookbehind_groups);
            let mut trial = caps.clone();
            for pair in trial.chunks_mut(2) {
                let start = pair[0];
                let end = pair.get(1).copied().flatten();
                pair[0] = end
                    .filter(|end| *end <= chars.len())
                    .map(|end| chars.len() - end);
                if pair.len() > 1 {
                    pair[1] = start
                        .filter(|start| *start <= chars.len())
                        .map(|start| chars.len() - start);
                }
            }
            let matched = self.match_at(
                &reversed_inner,
                &reversed_chars,
                reversed_pos,
                &mut trial,
                &accept,
            );
            if positive {
                if matched.is_some() {
                    for group in lookbehind_groups {
                        let slot = 2 * group;
                        if slot + 1 < caps.len() && slot + 1 < trial.len() {
                            caps[slot] = trial[slot + 1].map(|end| chars.len() - end);
                            caps[slot + 1] = trial[slot].map(|start| chars.len() - start);
                        }
                    }
                    cont(pos, caps)
                } else {
                    None
                }
            } else {
                if matched.is_none() {
                    cont(pos, caps)
                } else {
                    None
                }
            }
        }
    }
}

fn reverse_for_lookbehind(ast: &Ast) -> Ast {
    match ast {
        Ast::Concat(nodes) => Ast::Concat(nodes.iter().rev().map(reverse_for_lookbehind).collect()),
        Ast::Alt(nodes) => Ast::Alt(nodes.iter().map(reverse_for_lookbehind).collect()),
        Ast::Star(node, greedy) => Ast::Star(Box::new(reverse_for_lookbehind(node)), *greedy),
        Ast::Plus(node, greedy) => Ast::Plus(Box::new(reverse_for_lookbehind(node)), *greedy),
        Ast::Quest(node, greedy) => Ast::Quest(Box::new(reverse_for_lookbehind(node)), *greedy),
        Ast::Repeat(node, min, max, greedy) => {
            Ast::Repeat(Box::new(reverse_for_lookbehind(node)), *min, *max, *greedy)
        }
        Ast::ResetCaptures(node, groups) => {
            Ast::ResetCaptures(Box::new(reverse_for_lookbehind(node)), groups.clone())
        }
        Ast::Group(node, group) => Ast::Group(Box::new(reverse_for_lookbehind(node)), *group),
        Ast::Start(multiline) => Ast::End(*multiline),
        Ast::End(multiline) => Ast::Start(*multiline),
        Ast::Look(node, ahead, positive) => {
            Ast::Look(Box::new(reverse_for_lookbehind(node)), !*ahead, *positive)
        }
        other => other.clone(),
    }
}

/// Convert a char-offset capture vector into a byte-offset `RegexMatch`.
fn build_match(
    input: &str,
    byte_of: &[usize],
    utf16_of: &[usize],
    caps: &[Option<usize>],
) -> RegexMatch {
    let captures_for = |offsets: &[usize], end: usize| {
        caps.chunks(2)
            .map(|chunk| match (chunk[0], chunk[1]) {
                (Some(s), Some(e)) => Some((
                    offsets.get(s).copied().unwrap_or(end),
                    offsets.get(e).copied().unwrap_or(end),
                )),
                _ => None,
            })
            .collect()
    };
    RegexMatch {
        captures: captures_for(byte_of, input.len()),
        captures_utf16: captures_for(utf16_of, utf16_of.last().copied().unwrap_or(0)),
    }
}

// ---- Pike VM thread runner (follows non-consuming instructions) -----------

struct VmCtx<'a> {
    insns: &'a [Insn],
    chars: &'a [RegexChar],
    n: usize,
    unicode: bool,
}

impl<'a> VmCtx<'a> {
    fn add(
        &self,
        mut pc: usize,
        mut caps: Vec<Option<usize>>,
        list: &mut Vec<(usize, Vec<Option<usize>>)>,
        visited: &mut [bool],
        pos: usize,
        matched: &mut Option<Vec<Option<usize>>>,
    ) {
        loop {
            if matched.is_some() || pc >= self.insns.len() || visited[pc] {
                break;
            }
            visited[pc] = true;
            match &self.insns[pc] {
                Insn::Jmp(x) => {
                    pc = *x;
                }
                Insn::Split(a, b) => {
                    let caps_b = caps.clone();
                    self.add(*a, caps, list, visited, pos, matched);
                    self.add(*b, caps_b, list, visited, pos, matched);
                    return;
                }
                Insn::Save(slot) => {
                    if *slot < caps.len() {
                        caps[*slot] = Some(pos);
                    }
                    pc += 1;
                }
                Insn::ClearCaptures(groups) => {
                    for group in groups {
                        let slot = 2 * group;
                        if slot + 1 < caps.len() {
                            caps[slot] = None;
                            caps[slot + 1] = None;
                        }
                    }
                    pc += 1;
                }
                Insn::Match => {
                    *matched = Some(caps.clone());
                    return;
                }
                Insn::Start(multiline) => {
                    if pos == 0 || (*multiline && pos > 0 && self.chars[pos - 1].is('\n')) {
                        pc += 1;
                    } else {
                        return;
                    }
                }
                Insn::End(multiline) => {
                    if pos == self.n || (*multiline && pos < self.n && self.chars[pos].is('\n')) {
                        pc += 1;
                    } else {
                        return;
                    }
                }
                Insn::WordB(ignore_case) => {
                    if is_boundary(self.chars, pos, *ignore_case, self.unicode) {
                        pc += 1;
                    } else {
                        return;
                    }
                }
                Insn::NotWordB(ignore_case) => {
                    if !is_boundary(self.chars, pos, *ignore_case, self.unicode) {
                        pc += 1;
                    } else {
                        return;
                    }
                }
                _ => {
                    list.push((pc, caps));
                    return;
                }
            }
        }
    }
}

// ---- Shared helpers -------------------------------------------------------

fn is_boundary(chars: &[RegexChar], pos: usize, ignore_case: bool, unicode: bool) -> bool {
    let prev = pos > 0 && is_word_char(chars[pos - 1], ignore_case, unicode);
    let curr = pos < chars.len() && is_word_char(chars[pos], ignore_case, unicode);
    prev != curr
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RegexChar {
    Scalar(char),
    Surrogate(u16),
}

const PATTERN_SURROGATE_BASE: u32 = 0xF0000;

fn code_unit_tape_char(unit: u16) -> char {
    if (0xd800..=0xdfff).contains(&unit) {
        char::from_u32(PATTERN_SURROGATE_BASE + u32::from(unit)).unwrap()
    } else {
        char::from_u32(u32::from(unit)).unwrap()
    }
}

fn tape_surrogate_unit(character: char) -> Option<u16> {
    let value = character as u32;
    (PATTERN_SURROGATE_BASE + 0xd800..=PATTERN_SURROGATE_BASE + 0xdfff)
        .contains(&value)
        .then(|| (value - PATTERN_SURROGATE_BASE) as u16)
}

impl RegexChar {
    fn code_point(self) -> u32 {
        match self {
            Self::Scalar(character) => character as u32,
            Self::Surrogate(unit) => u32::from(unit),
        }
    }

    fn is(self, character: char) -> bool {
        matches!(self, Self::Scalar(candidate) if candidate == character)
    }
}

struct RegexTape {
    chars: Vec<RegexChar>,
    byte_of: Vec<usize>,
    utf16_of: Vec<usize>,
}

fn regex_tape(input: &str, unicode: bool) -> RegexTape {
    if unicode {
        let mut chars = Vec::new();
        let mut byte_of = Vec::new();
        let mut utf16_of = Vec::new();
        let mut utf16 = 0;
        for (byte, character) in input.char_indices() {
            byte_of.push(byte);
            utf16_of.push(utf16);
            chars.push(RegexChar::Scalar(character));
            utf16 += character.len_utf16();
        }
        byte_of.push(input.len());
        utf16_of.push(utf16);
        return RegexTape {
            chars,
            byte_of,
            utf16_of,
        };
    }

    let mut chars = Vec::new();
    let mut byte_of = Vec::new();
    let mut utf16_of = Vec::new();
    let mut utf16 = 0;
    for (byte, character) in input.char_indices() {
        let mut units = [0u16; 2];
        let encoded = character.encode_utf16(&mut units);
        for (index, unit) in encoded.iter().enumerate() {
            let _ = index;
            byte_of.push(byte);
            utf16_of.push(utf16);
            chars.push(regex_char_from_code_unit(*unit));
            utf16 += 1;
        }
    }
    byte_of.push(input.len());
    utf16_of.push(utf16);
    RegexTape {
        chars,
        byte_of,
        utf16_of,
    }
}

fn regex_tape_js_string(input: &JsString, unicode: bool) -> RegexTape {
    let mut chars = Vec::new();
    let mut byte_of = Vec::new();
    let mut utf16_of = Vec::new();
    let mut index = 0;
    while index < input.len() {
        byte_of.push(index);
        utf16_of.push(index);
        let unit = input.code_units()[index];
        if unicode
            && (0xd800..=0xdbff).contains(&unit)
            && input
                .code_units()
                .get(index + 1)
                .is_some_and(|trail| (0xdc00..=0xdfff).contains(trail))
        {
            let trail = input.code_units()[index + 1];
            let scalar = 0x10000 + ((u32::from(unit) - 0xd800) << 10) + (u32::from(trail) - 0xdc00);
            chars.push(RegexChar::Scalar(
                char::from_u32(scalar).expect("valid surrogate pair"),
            ));
            index += 2;
        } else {
            chars.push(regex_char_from_code_unit(unit));
            index += 1;
        }
    }
    byte_of.push(input.len());
    utf16_of.push(input.len());
    RegexTape {
        chars,
        byte_of,
        utf16_of,
    }
}

fn regex_char_from_code_unit(unit: u16) -> RegexChar {
    if (0xD800..=0xDFFF).contains(&unit) {
        RegexChar::Surrogate(unit)
    } else {
        RegexChar::Scalar(char::from_u32(u32::from(unit)).unwrap())
    }
}

fn tape_index_for_offset(offsets: &[usize], offset: usize) -> usize {
    offsets
        .iter()
        .position(|candidate| *candidate >= offset)
        .unwrap_or_else(|| offsets.len().saturating_sub(1))
}

fn is_regex_line_terminator(c: RegexChar) -> bool {
    matches!(c, RegexChar::Scalar('\n' | '\r' | '\u{2028}' | '\u{2029}'))
}

fn is_word_char(c: RegexChar, ignore_case: bool, unicode: bool) -> bool {
    let RegexChar::Scalar(c) = c else {
        return false;
    };
    c.is_ascii_alphanumeric()
        || c == '_'
        || (ignore_case && unicode && matches!(c, '\u{017f}' | '\u{212a}'))
}

fn unicode_property_matches(
    c: RegexChar,
    ranges: &[(u32, u32)],
    negated: bool,
    ignore_case: bool,
    unicode_sets: bool,
) -> bool {
    // Unicode property tables are sorted, disjoint ranges. Binary lookup is
    // essential for generated Test262 cases that match hundreds of thousands
    // of code points against properties containing thousands of ranges.
    let base_matches = |candidate: u32| {
        let index = ranges.partition_point(|(_, end)| *end < candidate);
        ranges
            .get(index)
            .is_some_and(|(start, end)| *start <= candidate && candidate <= *end)
    };
    let case_closed_match = if ignore_case {
        match c {
            RegexChar::Scalar(c) => {
                base_matches(c as u32)
                    || c.to_lowercase()
                        .any(|candidate| base_matches(candidate as u32))
                    || c.to_uppercase()
                        .any(|candidate| base_matches(candidate as u32))
            }
            RegexChar::Surrogate(unit) => base_matches(u32::from(unit)),
        }
    } else {
        base_matches(c.code_point())
    };
    if negated && ignore_case && !unicode_sets {
        match c {
            RegexChar::Scalar(character) => {
                !base_matches(character as u32)
                    || character
                        .to_lowercase()
                        .any(|candidate| !base_matches(candidate as u32))
                    || character
                        .to_uppercase()
                        .any(|candidate| !base_matches(candidate as u32))
            }
            RegexChar::Surrogate(unit) => !base_matches(u32::from(unit)),
        }
    } else {
        case_closed_match != negated
    }
}

fn unicode_property_ranges(property: &str) -> Option<Vec<(u32, u32)>> {
    use regex_syntax::hir::{Class, HirKind};

    fn parse_property(property: &str) -> Option<regex_syntax::hir::Hir> {
        let pattern = format!(r"\p{{{property}}}");
        regex_syntax::ParserBuilder::new()
            .unicode(true)
            .build()
            .parse(&pattern)
            .ok()
    }

    if let Some((name, value)) = property.split_once('=') {
        if matches!(name, "Script" | "sc") {
            return icu_script_ranges(value, false);
        }
        if matches!(name, "Script_Extensions" | "scx") {
            return icu_script_ranges(value, true);
        }
        if matches!(name, "General_Category" | "gc") {
            return icu_general_category_ranges(value);
        }
        return None;
    }

    if property == "Any" {
        return Some(vec![(0, 0x10ffff)]);
    }
    if property == "ASCII" {
        return Some(vec![(0, 0x7f)]);
    }
    if property == "Assigned" {
        return icu_general_category_ranges("Unassigned")
            .map(|ranges| complement_code_point_ranges(&ranges));
    }
    let binary_property = match property {
        "IDSB" | "IDS_Binary_Operator" => "Ids_Binary_Operator",
        "IDST" | "IDS_Trinary_Operator" => "Ids_Trinary_Operator",
        "IDC" | "ID_Continue" => "Id_Continue",
        "IDS" | "ID_Start" => "Id_Start",
        _ => property,
    };
    if let Some(set) = icu_properties::CodePointSetData::new_for_ecma262(binary_property.as_bytes())
    {
        return Some(
            set.iter_ranges()
                .map(|range| (*range.start(), *range.end()))
                .collect(),
        );
    }
    if let Some(ranges) = icu_general_category_ranges(property) {
        return Some(ranges);
    }

    let hir = parse_property(property)?;
    let HirKind::Class(Class::Unicode(class)) = hir.kind() else {
        return None;
    };
    Some(
        class
            .iter()
            .map(|range| (range.start() as u32, range.end() as u32))
            .collect(),
    )
}

fn icu_general_category_ranges(value: &str) -> Option<Vec<(u32, u32)>> {
    use icu_properties::props::{GeneralCategory, GeneralCategoryGroup};
    use icu_properties::{CodePointMapData, PropertyParser};

    let map = CodePointMapData::<GeneralCategory>::new();
    let group = match value {
        "C" | "Other" => Some(GeneralCategoryGroup::Other),
        "LC" | "Cased_Letter" => Some(GeneralCategoryGroup::CasedLetter),
        "L" | "Letter" => Some(GeneralCategoryGroup::Letter),
        "M" | "Mark" | "Combining_Mark" => Some(GeneralCategoryGroup::Mark),
        "N" | "Number" => Some(GeneralCategoryGroup::Number),
        "P" | "Punctuation" | "punct" => Some(GeneralCategoryGroup::Punctuation),
        "S" | "Symbol" => Some(GeneralCategoryGroup::Symbol),
        "Z" | "Separator" => Some(GeneralCategoryGroup::Separator),
        _ => None,
    };
    let ranges: Box<dyn Iterator<Item = std::ops::RangeInclusive<u32>>> = if let Some(group) = group
    {
        Box::new(map.iter_ranges_for_group(group))
    } else {
        let category = PropertyParser::<GeneralCategory>::new().get_strict(value)?;
        Box::new(map.iter_ranges_for_value(category))
    };
    Some(ranges.map(|range| (*range.start(), *range.end())).collect())
}

fn icu_script_ranges(value: &str, extensions: bool) -> Option<Vec<(u32, u32)>> {
    use icu_properties::props::Script;
    use icu_properties::script::ScriptWithExtensions;
    use icu_properties::{CodePointMapData, PropertyParser};

    let script = PropertyParser::<Script>::new().get_strict(value)?;
    let ranges: Box<dyn Iterator<Item = std::ops::RangeInclusive<u32>>> = if extensions {
        Box::new(ScriptWithExtensions::new().get_script_extensions_ranges(script))
    } else {
        Box::new(CodePointMapData::<Script>::new().iter_ranges_for_value(script))
    };
    Some(ranges.map(|range| (*range.start(), *range.end())).collect())
}

fn pattern_code_point(character: char) -> u32 {
    tape_surrogate_unit(character).map_or(character as u32, u32::from)
}

fn is_reserved_double_punctuator(character: char) -> bool {
    matches!(
        character,
        '&' | '!'
            | '#'
            | '$'
            | '%'
            | '*'
            | '+'
            | ','
            | '.'
            | ':'
            | ';'
            | '<'
            | '='
            | '>'
            | '?'
            | '@'
            | '^'
            | '`'
            | '~'
    )
}

fn is_unicode_set_syntax_character(character: char) -> bool {
    matches!(
        character,
        '(' | ')' | '[' | ']' | '{' | '}' | '/' | '-' | '\\' | '|'
    ) || is_reserved_double_punctuator(character)
}

fn is_unicode_atom_identity_escape(character: char) -> bool {
    matches!(
        character,
        '^' | '$' | '\\' | '.' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '/'
    )
}

fn is_unicode_class_identity_escape(character: char) -> bool {
    is_unicode_atom_identity_escape(character) || character == '-'
}

fn unicode_set_code_point_eq(actual: RegexChar, expected: u32, ignore_case: bool) -> bool {
    if actual.code_point() == expected {
        return true;
    }
    let (RegexChar::Scalar(actual), Some(expected)) = (actual, char::from_u32(expected)) else {
        return false;
    };
    ignore_case && unicode_case_equivalent(actual, expected)
}

fn unicode_string_property(_property: &str) -> Option<Vec<Vec<u32>>> {
    crate::regex_string_properties::get(_property)
        .map(|strings| strings.iter().map(|string| string.to_vec()).collect())
}

fn char_eq(a: RegexChar, b: char, ignore_case: bool, unicode: bool) -> bool {
    if a.code_point() == pattern_code_point(b) {
        return true;
    }
    let RegexChar::Scalar(a) = a else {
        return false;
    };
    if tape_surrogate_unit(b).is_some() {
        return false;
    }
    ignore_case
        && if unicode {
            unicode_case_equivalent(a, b)
        } else {
            a.to_ascii_lowercase() == b.to_ascii_lowercase()
        }
}

fn regex_char_eq(a: RegexChar, b: RegexChar, ignore_case: bool, unicode: bool) -> bool {
    match b {
        RegexChar::Scalar(b) => char_eq(a, b, ignore_case, unicode),
        RegexChar::Surrogate(b) => a == RegexChar::Surrogate(b),
    }
}

fn class_matches(
    c: RegexChar,
    ranges: &[(u32, u32)],
    negated: bool,
    ignore_case: bool,
    unicode: bool,
) -> bool {
    let code_point = c.code_point();
    let mut found = false;
    for &(lo, hi) in ranges {
        if code_point >= lo && code_point <= hi {
            found = true;
            break;
        }
        if ignore_case {
            if let RegexChar::Scalar(c) = c {
                let cl = if unicode {
                    c.to_lowercase().next().unwrap_or(c)
                } else {
                    c.to_ascii_lowercase()
                };
                let cu = if unicode {
                    c.to_uppercase().next().unwrap_or(c)
                } else {
                    c.to_ascii_uppercase()
                };
                if ((cl as u32) >= lo && (cl as u32) <= hi)
                    || ((cu as u32) >= lo && (cu as u32) <= hi)
                    || (unicode
                        && lo == hi
                        && char::from_u32(lo)
                            .is_some_and(|target| unicode_case_equivalent(c, target)))
                {
                    found = true;
                    break;
                }
            }
        }
    }
    found != negated
}

fn unicode_case_equivalent(left: char, right: char) -> bool {
    left == right
        || left.to_lowercase().eq(right.to_lowercase())
        || left.to_uppercase().eq(right.to_uppercase())
}

fn regexp_whitespace_ranges() -> Vec<(u32, u32)> {
    vec![
        (0x0009, 0x000d),
        (0x0020, 0x0020),
        (0x00a0, 0x00a0),
        (0x1680, 0x1680),
        (0x2000, 0x200a),
        (0x2028, 0x2029),
        (0x202f, 0x202f),
        (0x205f, 0x205f),
        (0x3000, 0x3000),
        (0xfeff, 0xfeff),
    ]
}

fn complement_code_point_ranges(ranges: &[(u32, u32)]) -> Vec<(u32, u32)> {
    let mut sorted = ranges.to_vec();
    sorted.sort_unstable();
    let mut result = Vec::new();
    let mut next = 0u32;
    for (start, end) in sorted {
        if next < start {
            result.push((next, start - 1));
        }
        next = next.max(end.saturating_add(1));
    }
    if next <= 0x10ffff {
        result.push((next, 0x10ffff));
    }
    result
}

// ---- Tests ----------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn m(pattern: &str, input: &str) -> bool {
        compile(pattern, "").unwrap().run(input, 0).is_some()
    }

    #[test]
    fn character_class_set_escapes_expand_to_ranges() {
        assert!(m(r"[\d]+", "123"));
        assert!(!m(r"[\d]+", "abc"));
        assert!(m(r"[\D]+", "abc"));
        assert!(!m(r"[\D]+", "123"));
        assert!(m(r"[\w]+", "a_9"));
        assert!(m(r"[\W]+", "!?"));
        assert!(m(r"[\s]+", "\u{FEFF}\n"));
        assert!(m(r"[\S]+", "abc"));
        assert!(m(r"[\b]", "\u{0008}"));
    }

    #[test]
    fn whitespace_escape_uses_the_complete_ecmascript_set() {
        let whitespace = "\u{9}\u{a}\u{b}\u{c}\u{d} \u{a0}\u{1680}\u{2000}\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}\u{feff}";
        assert!(compile(r"^\s+$", "").unwrap().run(whitespace, 0).is_some());
        assert!(compile(r"\S", "").unwrap().run(whitespace, 0).is_none());
    }

    #[test]
    fn literals() {
        assert!(m("abc", "abc"));
        assert!(!m("abc", "abd"));
        assert!(m("abc", "xabcx"));
    }

    #[test]
    fn dot_star() {
        assert!(m("a.c", "abc"));
        assert!(m("a.*c", "axxxc"));
        assert!(!m("a.*c", "axxxd"));
    }

    #[test]
    fn alternation() {
        assert!(m("cat|dog", "cat"));
        assert!(m("cat|dog", "dog"));
        assert!(!m("cat|dog", "bird"));
    }

    #[test]
    fn quantifiers() {
        assert!(m("ab+c", "abbbc"));
        assert!(!m("ab+c", "ac"));
        assert!(m("ab?c", "ac"));
        assert!(m("ab?c", "abc"));
    }

    #[test]
    fn enormous_bounded_quantifiers_remain_compact_and_fail_fast() {
        let exact = compile("b{9007199254740991}", "u").unwrap();
        assert!(exact.insns.is_empty());
        assert!(exact.run("", 0).is_none());

        let unbounded = compile("b{9007199254740991,}?", "").unwrap();
        assert!(unbounded.insns.is_empty());
        assert!(unbounded.run("a", 0).is_none());

        let range = compile("b{9007199254740991,9007199254740991}", "").unwrap();
        assert!(range.insns.is_empty());
        assert!(range.run("b", 0).is_none());
    }

    #[test]
    fn classes() {
        assert!(m("\\d+", "12345"));
        assert!(!m("\\d+", "abc"));
        assert!(m("[a-z]+", "hello"));
        assert!(m("[^0-9]+", "abc"));
        assert!(m("\\w+", "hello_world123"));
    }

    #[test]
    fn anchors() {
        assert!(m("^abc", "abc"));
        assert!(!m("^abc", "xabc"));
        assert!(m("abc$", "xabc"));
        assert!(!m("abc$", "abcx"));
    }

    #[test]
    fn inline_modifiers_are_lexically_scoped() {
        let add_i = compile("a(?i:b)c", "").unwrap();
        assert!(add_i.run("aBc", 0).is_some());
        assert!(add_i.run("ABC", 0).is_none());

        let remove_i = compile("(?-i:a)b", "i").unwrap();
        assert!(remove_i.run("aB", 0).is_some());
        assert!(remove_i.run("AB", 0).is_none());

        let nested = compile("(?i:a(?-i:b)c)d", "").unwrap();
        assert!(nested.run("AbCd", 0).is_some());
        assert!(nested.run("ABCd", 0).is_none());
    }

    #[test]
    fn inline_modifiers_cover_dot_anchors_classes_and_backrefs() {
        assert!(compile("(?s:.)", "").unwrap().run("\n", 0).is_some());
        assert!(compile("(?m:^a$)", "").unwrap().run("x\na\ny", 0).is_some());
        assert!(compile("(?i:[a-z])", "").unwrap().run("A", 0).is_some());
        assert!(compile("(?i:(a)\\1)", "").unwrap().run("aA", 0).is_some());
    }

    #[test]
    fn duplicate_named_groups_require_disjoint_alternatives() {
        assert!(compile("(?<x>a)|(?<x>b)", "").is_ok());
        assert!(compile("(?:(?<x>a)|(?<x>b))\\k<x>", "").is_ok());
        assert!(compile("(?<x>a)(?<x>b)", "").is_err());
        assert!(compile("(?<x>a|(?<x>b))", "").is_err());
    }

    #[test]
    fn capture_group_names_decode_unicode_escapes() {
        let program = compile("(?<\\u{03c0}>a)\\k<π>", "u").unwrap();
        assert_eq!(program.names, vec![("π".to_string(), 1)]);
        assert!(program.run("aa", 0).is_some());
        assert!(compile("(?<\\u{1f98a}>a)", "u").is_err());
    }

    #[test]
    fn non_unicode_matching_advances_by_utf16_code_unit() {
        let supplementary = "\u{10300}";
        assert!(compile(".", "").unwrap().run(supplementary, 0).is_some());
        assert!(compile("^..$", "").unwrap().run(supplementary, 0).is_some());
        assert!(compile("^.$", "").unwrap().run(supplementary, 0).is_none());
        assert!(compile("^.$", "u").unwrap().run(supplementary, 0).is_some());
    }

    #[test]
    fn lone_surrogate_pattern_and_input_remain_distinct_from_surrogate_pair() {
        let pattern = JsString::from_code_units(vec![0xdf06]);
        let input = JsString::from_code_units(vec![0xd834, 0xdf06]);
        let plain = compile(&pattern.regexp_pattern_text(), "").unwrap();
        let unicode = compile(&pattern.regexp_pattern_text(), "u").unwrap();
        assert_eq!(
            plain.run_js_string(&input, 0).unwrap().full_match_utf16(),
            Some((1, 2))
        );
        assert!(unicode.run_js_string(&input, 0).is_none());
    }

    #[test]
    fn private_use_scalar_does_not_alias_lone_surrogate() {
        let scalar = JsString::from("\u{fd800}");
        let surrogate = JsString::from_code_units(vec![0xd800]);
        let private_use = compile("^\\p{Private_Use}$", "u").unwrap();
        let surrogate_category = compile("^\\p{Surrogate}$", "u").unwrap();
        assert!(private_use.run_js_string(&scalar, 0).is_some());
        assert!(private_use.run_js_string(&surrogate, 0).is_none());
        assert!(surrogate_category.run_js_string(&surrogate, 0).is_some());
        assert!(surrogate_category.run_js_string(&scalar, 0).is_none());
    }

    #[test]
    fn groups() {
        let prog = compile("(\\d+)-(\\d+)", "").unwrap();
        let r = prog.run("12-34", 0).unwrap();
        assert_eq!(r.captures[0], Some((0, 5)));
        assert_eq!(r.captures[1], Some((0, 2)));
        assert_eq!(r.captures[2], Some((3, 5)));
    }

    #[test]
    fn case_insensitive() {
        let prog = compile("hello", "i").unwrap();
        assert!(prog.run("HELLO", 0).is_some());
        assert!(prog.run("HeLLo", 0).is_some());
    }

    #[test]
    fn unicode_escapes_case_folding_and_forward_named_references() {
        assert!(compile("\\0", "u").unwrap().run("\0", 0).is_some());
        assert!(compile("\\x3f", "u").unwrap().run("?", 0).is_some());
        assert!(compile("\\u{10ffff}", "u")
            .unwrap()
            .run("\u{10ffff}", 0)
            .is_some());
        assert!(compile("\\u212a", "iu").unwrap().run("k", 0).is_some());
        assert!(!compile("\\u212a", "i").unwrap().run("k", 0).is_some());
        assert!(compile("\\k<a>(?<a>x)", "").unwrap().run("x", 0).is_some());
    }

    #[test]
    fn unicode_property_escapes_compile_to_static_ranges() {
        let han = compile("^\\p{Script=Han}$", "u").unwrap();
        assert!(han.run("漢", 0).is_some());
        assert!(han.run("𠮷", 0).is_some());
        assert!(han.run("a", 0).is_none());

        let not_han = compile("^\\P{Script=Han}$", "v").unwrap();
        assert!(not_han.run("a", 0).is_some());
        assert!(not_han.run("漢", 0).is_none());
        assert!(compile("\\p{Definitely_Not_A_Property}", "u").is_err());

        for property in [
            "Script_Extensions=Unknown",
            "Script_Extensions=Zzzz",
            "scx=Unknown",
            "scx=Zzzz",
            "IDSB",
            "IDST",
            "IDC",
            "IDS",
            "Combining_Mark",
            "punct",
        ] {
            assert!(
                compile(&format!("\\p{{{property}}}"), "u").is_ok(),
                "property alias {property} should compile"
            );
        }

        let han = compile("^\\p{scx=Han}$", "u").unwrap();
        assert!(han.run("\u{33479}", 0).is_some());
        for (property, sample) in [
            ("Script=Beria_Erfe", '\u{16ea0}'),
            ("Script=Tai_Yo", '\u{1e6c0}'),
            ("Script=Tolong_Siki", '\u{11db0}'),
        ] {
            assert!(compile(&format!("^\\p{{{property}}}$"), "u")
                .unwrap()
                .run(&sample.to_string(), 0)
                .is_some());
        }
    }

    #[test]
    fn unicode_sets_support_nested_algebra_and_string_disjunctions() {
        let intersection = compile(r"^[[0-9]&&[5-9]]+$", "v").unwrap();
        assert!(intersection.run("578", 0).is_some());
        assert!(intersection.run("123", 0).is_none());

        let difference = compile(r"^[\d--[2468]]+$", "v").unwrap();
        assert!(difference.run("13579", 0).is_some());
        assert!(difference.run("123", 0).is_none());

        let union = compile(r"^[[a-c]\q{xy|z}]+$", "v").unwrap();
        assert!(union.needs_backtrack);
        assert!(union.run("abxyz", 0).is_some());
        assert!(union.run("abd", 0).is_none());
    }

    #[test]
    fn unicode_set_strings_match_longest_first() {
        let program = compile(r"^([\q{a|ab}])b$", "v").unwrap();
        let matched = program.run("abb", 0).unwrap();
        assert_eq!(matched.full_match(), Some((0, 3)));
        assert_eq!(matched.group("abb", 1), Some("ab"));
    }

    #[test]
    fn unicode_sets_reject_invalid_operator_and_negated_string_forms() {
        for pattern in [
            r"[a&&b--c]",
            r"[^\q{ab}]",
            r"[\P{Basic_Emoji}]",
            r"[&&]",
            r"[--]",
        ] {
            assert!(compile(pattern, "v").is_err(), "{pattern}");
        }
    }

    #[test]
    fn unicode_string_properties_match_variable_width_sequences() {
        let keycaps = compile(r"^\p{Emoji_Keycap_Sequence}+$", "v").unwrap();
        assert!(keycaps.needs_backtrack);
        assert!(keycaps
            .run("1\u{fe0f}\u{20e3}#\u{fe0f}\u{20e3}", 0)
            .is_some());
        assert!(keycaps.run("1\u{20e3}", 0).is_none());

        let flags = compile(r"^[\p{RGI_Emoji_Flag_Sequence}]$", "v").unwrap();
        assert!(flags.run("🇨🇳", 0).is_some());
        assert!(flags.run("🇨", 0).is_none());

        assert!(compile(r"\p{RGI_Emoji}", "u").is_err());
        assert!(compile(r"\P{RGI_Emoji}", "v").is_err());
    }

    #[test]
    fn compile_rejects_reversed_ranges_and_quantifiers() {
        for pattern in [r"[z-a]", r"[b-ac-e]", r"[\db-G]", r"[b-G\d]", r"0{2,1}"] {
            assert!(compile(pattern, "").is_err(), "{pattern}");
        }
        // Annex B keeps set escapes adjacent to `-` as separate class atoms.
        assert!(compile(r"[\d-a]", "").is_ok());
        assert!(compile(r"[a-\d]", "").is_ok());
        assert!(compile(r"[\d-a]", "u").is_err());
    }

    #[test]
    fn unicode_mode_rejects_annex_b_pattern_extensions() {
        for pattern in [
            r"\a", r"[\a]", r"\1", r"[\1]", r"\00", r"[\00]", r"a{1,", r"{1,2", r"(?=.)*",
            r"(?!.)+?", r"]", r"}",
        ] {
            assert!(compile(pattern, "u").is_err(), "{pattern}");
        }
        for pattern in [r"\cA", r"[\cz]", r"(a)\1", r"\1(a)"] {
            assert!(compile(pattern, "u").is_ok(), "{pattern}");
        }
        assert!(compile(r"(?=.)*", "").is_ok());
    }

    #[test]
    fn negated_unicode_properties_apply_case_folding_in_flag_specific_order() {
        let unicode = compile(r"^(?i:\P{Lu})$", "u").unwrap();
        assert!(unicode.run("A", 0).is_some());
        assert!(unicode.run("a", 0).is_some());

        let unicode_sets = compile(r"^\P{Lu}$", "iv").unwrap();
        assert!(unicode_sets.run("A", 0).is_none());
        assert!(unicode_sets.run("a", 0).is_none());

        for flags in ["iu", "iv"] {
            let positive = compile(r"^\p{Lu}$", flags).unwrap();
            assert!(positive.run("A", 0).is_some());
            assert!(positive.run("a", 0).is_some());
        }
    }

    #[test]
    fn empty_character_class_never_matches() {
        assert!(compile("[]", "").unwrap().run("]", 0).is_none());
        assert!(compile("[]a", "").unwrap().run("]a", 0).is_none());
        assert!(compile(r"[\]]", "").unwrap().run("]", 0).is_some());
    }

    #[test]
    fn nullable_quantifier_preserves_repeatmatcher_paths() {
        let matched = compile("^(a?b??)*$", "").unwrap().run("ab", 0).unwrap();
        assert_eq!(matched.full_match(), Some((0, 2)));
    }

    // ---- new feature tests ----

    #[test]
    fn braces() {
        assert!(m("a{3}", "aaa"));
        assert!(!m("a{3}", "aa"));
        assert!(m("a{2,4}", "aaaa"));
        assert!(m("a{2,4}", "aa"));
        assert!(!m("a{2,4}", "a"));
        assert!(m("a{2,}", "aaaaa"));
        assert!(!m("a{2,}", "a"));
        // expansion stays on the linear (Pike VM) path
        let prog = compile("a{2,3}", "").unwrap();
        assert!(!prog.needs_backtrack);
        assert!(prog.run("aaa", 0).is_some());
    }

    #[test]
    fn braces_lazy_and_capture() {
        let prog = compile("(a{2,})", "").unwrap();
        let r = prog.run("aaaa", 0).unwrap();
        assert_eq!(r.group("aaaa", 1), Some("aaaa"));
    }

    #[test]
    fn lookahead_positive() {
        let prog = compile("a(?=b)", "").unwrap();
        assert!(prog.needs_backtrack);
        // matches the 'a' only when followed by 'b'; consumes just 'a'
        let r = prog.run("xab", 0).unwrap();
        assert_eq!(r.full_match(), Some((1, 2)));
        assert!(prog.run("xac", 0).is_none());
    }

    #[test]
    fn lookahead_negative() {
        let prog = compile("a(?!b)", "").unwrap();
        assert!(prog.run("xac", 0).is_some());
        assert!(prog.run("xab", 0).is_none());
    }

    #[test]
    fn lookbehind_positive() {
        let prog = compile("(?<=a)b", "").unwrap();
        assert!(prog.needs_backtrack);
        let r = prog.run("xab", 0).unwrap();
        assert_eq!(r.full_match(), Some((2, 3))); // matches the 'b'
        assert!(prog.run("xb", 0).is_none());
    }

    #[test]
    fn lookbehind_negative() {
        let prog = compile("(?<!a)b", "").unwrap();
        assert!(prog.run("xb", 0).is_some());
        assert!(prog.run("ab", 0).is_none());
    }

    #[test]
    fn backref_numeric() {
        // a word, then the same word again
        let prog = compile("(\\w+) \\1", "").unwrap();
        assert!(prog.needs_backtrack);
        assert!(prog.run("hi hi", 0).is_some());
        assert!(prog.run("hi ho", 0).is_none());
    }

    #[test]
    fn backref_named() {
        let prog = compile("(?<word>\\w+)-\\k<word>", "").unwrap();
        assert!(prog.run("go-go", 0).is_some());
        assert!(prog.run("go-stop", 0).is_none());
    }

    #[test]
    fn lookahead_captures() {
        // captures inside positive lookahead are preserved
        let prog = compile("(?=(\\d+))", "").unwrap();
        let r = prog.run("abc123", 0).unwrap();
        assert_eq!(r.group("abc123", 1), Some("123"));
    }

    #[test]
    fn find_all_global() {
        let prog = compile("\\d+", "g").unwrap();
        let ms = prog.find_all("a1 b22 c333", 0);
        assert_eq!(ms.len(), 3);
        assert_eq!(ms[0].full_match(), Some((1, 2)));
        assert_eq!(ms[1].full_match(), Some((4, 6)));
        assert_eq!(ms[2].full_match(), Some((8, 11)));
    }
}
