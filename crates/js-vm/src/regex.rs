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

// ---- AST ------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Ast {
    Empty,
    Char(char, bool),
    Dot(bool),
    Class(Vec<(char, char)>, bool, bool), // ranges, negated, ignore-case
    Start(bool),                          // ^, multiline
    End(bool),                            // $, multiline
    WordBoundary(bool),                   // \b, ignore-case
    NotWordBoundary(bool),                // \B, ignore-case
    UnicodeProperty(String, bool, bool),  // property, negated, ignore-case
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
    Class(Vec<(char, char)>, bool, bool),
    Dot(bool),
    Start(bool),    // ^ (checks position)
    End(bool),      // $ (checks position)
    WordB(bool),    // \b, ignore-case
    NotWordB(bool), // \B, ignore-case
    UnicodeProperty(String, bool, bool),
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
    pub captures: Vec<Option<(usize, usize)>>,
}

impl RegexMatch {
    pub fn full_match(&self) -> Option<(usize, usize)> {
        self.captures.get(0).copied().flatten()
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
    modifiers: Modifiers,
}

impl<'a> Parser<'a> {
    fn parse(
        pattern: &'a str,
        unicode: bool,
        modifiers: Modifiers,
    ) -> Result<(Ast, usize, Vec<(String, usize)>), String> {
        let chars = regex_tape(pattern, unicode).0;
        let mut p = Parser {
            chars: &chars,
            pos: 0,
            group_count: 0,
            names: Vec::new(),
            unicode,
            modifiers,
        };
        let mut ast = p.parse_alt()?;
        if p.pos < p.chars.len() {
            return Err(format!("unexpected '{}' at {}", p.chars[p.pos], p.pos));
        }
        validate_duplicate_named_groups(&ast, &p.names)?;
        resolve_named_backrefs(&mut ast, &p.names)?;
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
        match self.peek() {
            Some('*') => {
                self.bump();
                let lazy = self.peek() == Some('?');
                if lazy {
                    self.bump();
                }
                Ok(Ast::Star(Box::new(reset_quantified_captures(atom)), !lazy))
            }
            Some('+') => {
                self.bump();
                let lazy = self.peek() == Some('?');
                if lazy {
                    self.bump();
                }
                Ok(Ast::Plus(Box::new(reset_quantified_captures(atom)), !lazy))
            }
            Some('?') => {
                self.bump();
                let lazy = self.peek() == Some('?');
                if lazy {
                    self.bump();
                }
                Ok(Ast::Quest(Box::new(reset_quantified_captures(atom)), !lazy))
            }
            Some('{') => {
                let save = self.pos;
                self.bump(); // {
                if let Some((min, max)) = self.try_braces() {
                    let greedy = self.peek() != Some('?');
                    if !greedy {
                        self.bump();
                    }
                    Ok(make_repeat(
                        reset_quantified_captures(atom),
                        min,
                        max,
                        greedy,
                    ))
                } else {
                    // Not a valid `{n,m}` — treat '{' as a literal.
                    self.pos = save;
                    Ok(atom)
                }
            }
            _ => Ok(atom),
        }
    }

    fn try_braces(&mut self) -> Option<(usize, Option<usize>)> {
        let start = self.pos;
        while self.peek().map_or(false, |c| c.is_ascii_digit()) {
            self.bump();
        }
        if self.pos == start {
            return None;
        }
        let min: usize = self.chars[start..self.pos]
            .iter()
            .collect::<String>()
            .parse()
            .ok()?;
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
                        .ok()?,
                )
            }
        } else {
            Some(min)
        };
        if self.peek() == Some('}') {
            self.bump();
            Some((min, max))
        } else {
            None
        }
    }

    /// atom: literal | '.' | '[' ... ']' | '(' ... ')' | '\' escape | '^' | '$'
    fn parse_atom(&mut self) -> Result<Ast, String> {
        match self.bump() {
            Some('.') => Ok(Ast::Dot(self.modifiers.dotall)),
            Some('^') => Ok(Ast::Start(self.modifiers.multiline)),
            Some('$') => Ok(Ast::End(self.modifiers.multiline)),
            Some('(') => self.parse_group(),
            Some('[') => self.parse_class(),
            Some('\\') => self.parse_escape(),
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
        let negated = self.peek() == Some('^');
        if negated {
            self.bump();
        }
        let mut ranges = Vec::new();
        let first = self.peek() == Some(']');
        if first {
            self.bump();
            ranges.push((']', ']'));
        }
        loop {
            match self.peek() {
                None => return Err("unterminated class".into()),
                Some(']') => {
                    self.bump();
                    break;
                }
                Some('\\') => {
                    self.bump();
                    let c = self.class_escape_char()?;
                    if self.peek() == Some('-') && self.chars.get(self.pos + 1) != Some(&']') {
                        self.bump();
                        let end = if self.peek() == Some('\\') {
                            self.bump();
                            self.class_escape_char()?
                        } else {
                            self.bump().unwrap_or('\0')
                        };
                        ranges.push((c, end));
                    } else {
                        ranges.push((c, c));
                    }
                }
                Some(c) => {
                    self.bump();
                    if self.peek() == Some('-') && self.chars.get(self.pos + 1) != Some(&']') {
                        self.bump();
                        let end = self.bump().unwrap_or(c);
                        ranges.push((c, end));
                    } else {
                        ranges.push((c, c));
                    }
                }
            }
        }
        Ok(Ast::Class(ranges, negated, self.modifiers.ignore_case))
    }

    fn class_escape_char(&mut self) -> Result<char, String> {
        let c = self.bump().ok_or("bad class escape")?;
        Ok(match c {
            '0' => '\0',
            'f' => '\u{000C}',
            'n' => '\n',
            't' => '\t',
            'r' => '\r',
            'v' => '\u{000B}',
            'x' => self.read_fixed_hex_escape(2)?,
            'u' => self.read_unicode_escape()?,
            _ => c,
        })
    }

    fn parse_escape(&mut self) -> Result<Ast, String> {
        let c = self.bump().ok_or("trailing backslash")?;
        match c {
            'd' => Ok(Ast::Class(
                vec![('0', '9')],
                false,
                self.modifiers.ignore_case,
            )),
            'D' => Ok(Ast::Class(
                vec![('0', '9')],
                true,
                self.modifiers.ignore_case,
            )),
            'w' => Ok(Ast::Class(
                vec![('a', 'z'), ('A', 'Z'), ('0', '9'), ('_', '_')],
                false,
                self.modifiers.ignore_case,
            )),
            'W' => Ok(Ast::Class(
                vec![('a', 'z'), ('A', 'Z'), ('0', '9'), ('_', '_')],
                true,
                self.modifiers.ignore_case,
            )),
            's' => Ok(Ast::Class(
                vec![
                    (' ', ' '),
                    ('\t', '\t'),
                    ('\n', '\n'),
                    ('\r', '\r'),
                    ('\u{000B}', '\u{000B}'),
                    ('\u{000C}', '\u{000C}'),
                ],
                false,
                self.modifiers.ignore_case,
            )),
            'S' => Ok(Ast::Class(
                vec![(' ', ' '), ('\t', '\t'), ('\n', '\n'), ('\r', '\r')],
                true,
                self.modifiers.ignore_case,
            )),
            'b' => Ok(Ast::WordBoundary(self.modifiers.ignore_case)),
            'B' => Ok(Ast::NotWordBoundary(self.modifiers.ignore_case)),
            'p' | 'P' if self.unicode => {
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
                let property = self.chars[start..self.pos - 1].iter().collect();
                Ok(Ast::UnicodeProperty(
                    property,
                    negated,
                    self.modifiers.ignore_case,
                ))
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
            'k' => {
                // named backreference: \k<name> or \k'name'
                let name = self.read_backref_name()?;
                Ok(Ast::NamedBackref(name, self.modifiers.ignore_case))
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
            _ => Ok(Ast::Char(c, self.modifiers.ignore_case)), // identity escape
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

        char::from_u32(value).ok_or_else(|| "invalid Unicode escape".into())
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

fn resolve_named_backrefs(ast: &mut Ast, names: &[(String, usize)]) -> Result<(), String> {
    match ast {
        Ast::NamedBackref(name, ignore_case) => {
            let numbers: Vec<_> = names
                .iter()
                .filter_map(|(candidate, number)| (candidate == name).then_some(*number))
                .collect();
            if numbers.is_empty() {
                return Err(format!("unknown group name '{name}'"));
            }
            *ast = Ast::Backref(numbers, *ignore_case);
        }
        Ast::Concat(nodes) | Ast::Alt(nodes) => {
            for node in nodes {
                resolve_named_backrefs(node, names)?;
            }
        }
        Ast::Star(node, _)
        | Ast::Plus(node, _)
        | Ast::Quest(node, _)
        | Ast::Repeat(node, ..)
        | Ast::ResetCaptures(node, _)
        | Ast::Group(node, _)
        | Ast::Look(node, _, _) => resolve_named_backrefs(node, names)?,
        _ => {}
    }
    Ok(())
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
        Ast::Star(x, _) | Ast::Plus(x, _) | Ast::Quest(x, _) | Ast::ResetCaptures(x, _) => {
            needs_backtrack(x)
        }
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
            Ast::UnicodeProperty(property, negated, ignore_case) => {
                self.emit(Insn::UnicodeProperty(
                    property.clone(),
                    *negated,
                    *ignore_case,
                ));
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
    let (ast, num_groups, names) = Parser::parse(pattern, unicode, modifiers)?;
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

// ---- Execution: dispatch ---------------------------------------------------

impl RegexProgram {
    /// Run the program against `input` starting at byte offset `start`.
    /// Tries each position from `start` onward (unanchored leftmost match).
    pub fn run(&self, input: &str, start: usize) -> Option<RegexMatch> {
        if self.needs_backtrack {
            self.run_backtrack(input, start)
        } else {
            self.run_pike(input, start)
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

    fn run_pike(&self, input: &str, start: usize) -> Option<RegexMatch> {
        let (chars, byte_of) = regex_tape(input, self.unicode);
        let start_idx = tape_index_for_byte(&byte_of, start);
        for s in start_idx..=chars.len() {
            if let Some(m) = self.pike_chars(&chars, &byte_of, s, input) {
                return Some(m);
            }
        }
        None
    }

    fn pike_chars(
        &self,
        chars: &[char],
        byte_of: &[usize],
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
        let mut matched: Option<Vec<Option<usize>>> = None;

        vm.add(
            0,
            vec![None; num_slots],
            &mut clist,
            &mut cvisited,
            start,
            &mut matched,
        );

        for pos in start..n {
            let c = chars[pos];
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
                                &mut matched,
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
                                &mut matched,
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
                                &mut matched,
                            );
                        }
                    }
                    Insn::UnicodeProperty(property, negated, ignore_case) => {
                        if unicode_property_matches(c, property, *negated, *ignore_case) {
                            vm.add(
                                pc + 1,
                                caps.clone(),
                                &mut nlist,
                                &mut nvisited,
                                pos + 1,
                                &mut matched,
                            );
                        }
                    }
                    _ => {}
                }
            }
            std::mem::swap(&mut clist, &mut nlist);
            nlist.clear();
            std::mem::swap(&mut cvisited, &mut nvisited);
            nvisited.fill(false);
            if clist.is_empty() {
                break;
            }
        }

        for &(pc, ref caps) in &clist {
            if matches!(self.insns[pc], Insn::Match) {
                matched = Some(caps.clone());
                break;
            }
        }

        matched.map(|caps| build_match(input, byte_of, &caps))
    }

    // ---- Backtracking simulator (lookaround + backrefs) --------------------

    fn run_backtrack(&self, input: &str, start: usize) -> Option<RegexMatch> {
        let (chars, byte_of) = regex_tape(input, self.unicode);
        let start_idx = tape_index_for_byte(&byte_of, start);
        let num_slots = (self.num_groups + 1) * 2;
        for s in start_idx..=chars.len() {
            let mut caps: Vec<Option<usize>> = vec![None; num_slots];
            let origin = s;
            // The top continuation records group 0 (whole match) and accepts.
            let done = |p: usize, c: &mut Vec<Option<usize>>| -> Option<usize> {
                c[0] = Some(origin);
                c[1] = Some(p);
                Some(p)
            };
            if let Some(_) = self.match_at(&self.ast, &chars, s, &mut caps, &done) {
                return Some(build_match(input, &byte_of, &caps));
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
        chars: &[char],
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
                if pos == 0 || (*multiline && pos > 0 && chars[pos - 1] == '\n') {
                    cont(pos, caps)
                } else {
                    None
                }
            }
            Ast::End(multiline) => {
                if pos == chars.len() || (*multiline && pos < chars.len() && chars[pos] == '\n') {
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
            Ast::UnicodeProperty(property, negated, ignore_case) => {
                if pos < chars.len()
                    && unicode_property_matches(chars[pos], property, *negated, *ignore_case)
                {
                    cont(pos + 1, caps)
                } else {
                    None
                }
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
                if *greedy {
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
                                .all(|(a, b)| char_eq(*a, *b, *ignore_case, self.unicode))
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
        chars: &[char],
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
        chars: &[char],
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
        chars: &[char],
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
        chars: &[char],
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
        chars: &[char],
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
            let reversed_chars: Vec<char> = chars.iter().rev().copied().collect();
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
fn build_match(input: &str, byte_of: &[usize], caps: &[Option<usize>]) -> RegexMatch {
    let to_byte = |ci: usize| {
        if ci < byte_of.len() {
            byte_of[ci]
        } else {
            input.len()
        }
    };

    let captures = caps
        .chunks(2)
        .map(|chunk| match (chunk[0], chunk[1]) {
            (Some(s), Some(e)) => Some((to_byte(s), to_byte(e))),
            _ => None,
        })
        .collect();
    RegexMatch { captures }
}

// ---- Pike VM thread runner (follows non-consuming instructions) -----------

struct VmCtx<'a> {
    insns: &'a [Insn],
    chars: &'a [char],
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
            if pc >= self.insns.len() || visited[pc] {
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
                    if pos == 0 || (*multiline && pos > 0 && self.chars[pos - 1] == '\n') {
                        pc += 1;
                    } else {
                        return;
                    }
                }
                Insn::End(multiline) => {
                    if pos == self.n || (*multiline && pos < self.n && self.chars[pos] == '\n') {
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

fn is_boundary(chars: &[char], pos: usize, ignore_case: bool, unicode: bool) -> bool {
    let prev = pos > 0 && is_word_char(chars[pos - 1], ignore_case, unicode);
    let curr = pos < chars.len() && is_word_char(chars[pos], ignore_case, unicode);
    prev != curr
}

const SURROGATE_TAPE_BASE: u32 = 0xF0000;

fn regex_tape(input: &str, unicode: bool) -> (Vec<char>, Vec<usize>) {
    if unicode {
        let mut chars = Vec::new();
        let mut byte_of = Vec::new();
        for (byte, character) in input.char_indices() {
            byte_of.push(byte);
            chars.push(character);
        }
        byte_of.push(input.len());
        return (chars, byte_of);
    }

    let mut chars = Vec::new();
    let mut byte_of = Vec::new();
    for (byte, character) in input.char_indices() {
        let mut units = [0u16; 2];
        let encoded = character.encode_utf16(&mut units);
        for (index, unit) in encoded.iter().enumerate() {
            byte_of.push(if index == 0 { byte } else { byte });
            chars.push(code_unit_tape_char(*unit));
        }
    }
    byte_of.push(input.len());
    (chars, byte_of)
}

fn code_unit_tape_char(unit: u16) -> char {
    if (0xD800..=0xDFFF).contains(&unit) {
        char::from_u32(SURROGATE_TAPE_BASE + u32::from(unit)).unwrap()
    } else {
        char::from_u32(u32::from(unit)).unwrap()
    }
}

fn tape_surrogate_unit(character: char) -> Option<u16> {
    let value = character as u32;
    (SURROGATE_TAPE_BASE + 0xD800..=SURROGATE_TAPE_BASE + 0xDFFF)
        .contains(&value)
        .then(|| (value - SURROGATE_TAPE_BASE) as u16)
}

fn tape_index_for_byte(byte_of: &[usize], byte: usize) -> usize {
    byte_of
        .iter()
        .position(|candidate| *candidate >= byte)
        .unwrap_or_else(|| byte_of.len().saturating_sub(1))
}

fn is_regex_line_terminator(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

fn is_word_char(c: char, ignore_case: bool, unicode: bool) -> bool {
    c.is_ascii_alphanumeric()
        || c == '_'
        || (ignore_case && unicode && matches!(c, '\u{017f}' | '\u{212a}'))
}

fn unicode_property_matches(c: char, property: &str, negated: bool, ignore_case: bool) -> bool {
    let base_matches = |candidate: char| match property {
        "Lu" | "Uppercase_Letter" | "General_Category=Uppercase_Letter" => candidate.is_uppercase(),
        "Ll" | "Lowercase_Letter" | "General_Category=Lowercase_Letter" => candidate.is_lowercase(),
        _ => false,
    };
    let mut candidates = vec![c];
    if ignore_case {
        candidates.extend(c.to_lowercase());
        candidates.extend(c.to_uppercase());
    }
    if negated {
        candidates
            .into_iter()
            .any(|candidate| !base_matches(candidate))
    } else {
        candidates.into_iter().any(base_matches)
    }
}

fn char_eq(a: char, b: char, ignore_case: bool, unicode: bool) -> bool {
    if a == b {
        return true;
    }
    if ignore_case && unicode {
        a.to_lowercase().eq(b.to_lowercase())
    } else if ignore_case {
        a.to_ascii_lowercase() == b.to_ascii_lowercase()
    } else {
        false
    }
}

fn class_matches(
    c: char,
    ranges: &[(char, char)],
    negated: bool,
    ignore_case: bool,
    unicode: bool,
) -> bool {
    let mut found = false;
    for &(lo, hi) in ranges {
        if c >= lo && c <= hi {
            found = true;
            break;
        }
        if ignore_case {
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
            if (cl >= lo && cl <= hi) || (cu >= lo && cu <= hi) {
                found = true;
                break;
            }
        }
    }
    found != negated
}

// ---- Tests ----------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn m(pattern: &str, input: &str) -> bool {
        compile(pattern, "").unwrap().run(input, 0).is_some()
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
