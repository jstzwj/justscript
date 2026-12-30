//! Pattern parsing: pattern string → AST.

use super::*;
use super::vm::*;

// ---- Parser (pattern string → AST) ----------------------------------------

pub(super) struct Parser<'a> {
    chars: &'a [char],
    pos: usize,
    group_count: usize,
    total_captures: Option<usize>,
    names: Vec<(String, usize)>,
    unicode: bool,
    unicode_sets: bool,
    modifiers: Modifiers,
}

impl<'a> Parser<'a> {
    pub(super) fn parse(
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
            total_captures: None,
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
            'w' => Ok(UnicodeSet::from_ranges(self.word_ranges())),
            'W' => UnicodeSet::from_ranges(self.word_ranges()).complement(),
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

    fn word_ranges(&self) -> Vec<(u32, u32)> {
        let mut ranges = vec![(48, 57), (65, 90), (95, 95), (97, 122)];
        if self.unicode && self.modifiers.ignore_case {
            ranges.extend([(0x017f, 0x017f), (0x212a, 0x212a)]);
        }
        ranges
    }

    fn class_escape_ranges(&mut self) -> Result<Vec<(u32, u32)>, String> {
        let c = self.bump().ok_or("bad class escape")?;
        let singleton = |value: char| {
            let value = pattern_code_point(value);
            vec![(value, value)]
        };
        let digits = vec![(u32::from('0'), u32::from('9'))];
        let word = self.word_ranges();
        let whitespace = regexp_whitespace_ranges();
        Ok(match c {
            'd' => digits,
            'D' => complement_code_point_ranges(&digits),
            'w' => word,
            'W' => complement_code_point_ranges(&word),
            's' => whitespace,
            'S' => complement_code_point_ranges(&whitespace),
            '0'..='9' if !self.unicode => singleton(self.legacy_digit()),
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
            'x' => singleton(self.read_character_escape('x')?),
            'u' => singleton(self.read_character_escape('u')?),
            'c' if self.peek().is_some_and(|next| {
                next.is_ascii_alphabetic()
                    || (!self.unicode && (next.is_ascii_digit() || next == '_'))
            }) => singleton(char::from(self.bump().unwrap() as u8 % 32)),
            'c' if !self.unicode => {
                self.pos -= 1;
                singleton('\\')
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
            'w' | 'W' => Ok(Ast::Class(
                self.word_ranges(),
                c == 'W',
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
            '0' if !self.unicode => Ok(Ast::Char(self.legacy_digit(), self.modifiers.ignore_case)),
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
                self.read_character_escape('x')?,
                self.modifiers.ignore_case,
            )),
            'u' => Ok(Ast::Char(
                self.read_character_escape('u')?,
                self.modifiers.ignore_case,
            )),
            'c' if self.peek().is_some_and(|next| next.is_ascii_alphabetic()) => {
                let letter = self.bump().unwrap() as u32;
                Ok(Ast::Char(
                    char::from_u32(letter % 32).unwrap(),
                    self.modifiers.ignore_case,
                ))
            }
            'c' if !self.unicode => {
                self.pos -= 1;
                Ok(Ast::Char('\\', self.modifiers.ignore_case))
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
            '1'..='9' => {
                // An escaped decimal is a backreference only when the whole
                // number names an existing capture, including a later one.
                // Saturation avoids a panic on an arbitrarily long sequence.
                let mut end = self.pos - 1;
                let mut index = 0usize;
                while let Some(digit) = self.chars.get(end).and_then(|ch| ch.to_digit(10)) {
                    index = index.saturating_mul(10).saturating_add(digit as usize);
                    end += 1;
                }
                if !self.unicode && index > self.group_count {
                    let count = self.total_captures.get_or_insert_with(|| {
                        js_parser::regexp_capture_count(self.chars)
                    });
                    if index > *count {
                        return Ok(Ast::Char(self.legacy_digit(), self.modifiers.ignore_case));
                    }
                }
                self.pos = end;
                Ok(Ast::Backref(vec![index], self.modifiers.ignore_case))
            }
            character if self.unicode && !is_unicode_atom_identity_escape(character) => {
                Err("invalid identity escape in Unicode pattern".into())
            }
            _ => Ok(Ast::Char(c, self.modifiers.ignore_case)), // Annex B identity escape
        }
    }

    fn legacy_digit(&mut self) -> char {
        let (value, used) = js_parser::legacy_regexp_digit(&self.chars[self.pos - 1..])
            .expect("first decimal digit was already consumed");
        self.pos += used - 1;
        value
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

    /// Annex B CharacterEscape: in a non-Unicode pattern an incomplete
    /// hexadecimal escape is an identity escape. Leave subsequent characters
    /// for the normal atom or quantifier parser (including braces after u).
    fn read_character_escape(&mut self, prefix: char) -> Result<char, String> {
        let digits = if prefix == 'x' { 2 } else { 4 };
        if !self.unicode {
            let valid = self.chars.get(self.pos..self.pos + digits)
                .is_some_and(|hex| hex.iter().all(char::is_ascii_hexdigit));
            if !valid {
                return Ok(prefix);
            }
        }
        if prefix == 'u' {
            self.read_unicode_escape()
        } else {
            self.read_fixed_hex_escape(digits)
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
        if (0xd800..=0xdfff).contains(&value) {
            Ok(code_unit_tape_char(value as u16))
        } else {
            char::from_u32(value).ok_or_else(|| "invalid Unicode code point escape".into())
        }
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

pub(super) fn collect_group_numbers(ast: &Ast, groups: &mut Vec<usize>) {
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
pub(super) fn needs_backtrack(ast: &Ast) -> bool {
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
pub(super) fn min_match_width(ast: &Ast) -> usize {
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

pub(super) fn is_always_zero_width(ast: &Ast) -> bool {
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

