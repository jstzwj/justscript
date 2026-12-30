//! Static validation for the ECMAScript RegExp Pattern grammar.
//!
//! The lexer owns literal boundaries (`/.../flags`). Pattern grammar is an
//! early error, so it is checked here after both the body and flags are known.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum GroupKind {
    Atom,
    LookAhead,
    Assertion,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ClassAtom {
    Singleton(char),
    Set,
}

pub(crate) fn validate_pattern(pattern: &str, flags: &str) -> Result<(), &'static str> {
    let chars: Vec<char> = pattern.chars().collect();
    let unicode_sets = flags.contains('v');
    if unicode_sets && flags.contains('u') {
        return Err("the u and v regular expression flags are mutually exclusive");
    }
    let unicode = flags.contains('u') || unicode_sets;
    let captures = capture_count(&chars);
    let mut groups = Vec::new();
    let mut pos = 0;
    let mut quantifiable = None;
    let mut just_quantified = false;
    // Named capture groups `(?<name>…)`. A `\k<name>` backreference must
    // resolve to a defined group (backwards or forwards). Duplicate names are
    // only an error when both groups can appear in one alternative.
    let mut named_groups: Vec<(String, Vec<u32>)> = Vec::new();
    let mut backrefs: Vec<String> = Vec::new();
    let mut saw_bare_k = false;
    // A `\k<` whose name failed to parse. Whether this is legal depends on
    // the WHOLE pattern (a later `(?<name>...)` still activates named-group
    // rules), so the verdict is deferred until the scan completes.
    let mut saw_malformed_k = false;
    // Alternative counters, one per disjunction level (level 0 is the pattern
    // top). A `|` at depth d increments alt_stack[d]. A group's signature is
    // the stack snapshot when it opens — two groups share an alternative iff
    // one signature is a prefix of the other.
    let mut alt_stack: Vec<u32> = vec![0];

    while pos < chars.len() {
        match chars[pos] {
            '\\' => {
                // Named backreference `\k<name>`.
                if chars.get(pos + 1) == Some(&'k') {
                    if chars.get(pos + 2) == Some(&'<') {
                        match read_group_name(&chars, pos + 3) {
                            Some((_, name)) => backrefs.push(name),
                            None => saw_malformed_k = true,
                        }
                    } else {
                        // Bare `\k` (not `\k<`): a literal only if the pattern
                        // has no named groups; once named groups are in play it
                        // is a SyntaxError.
                        saw_bare_k = true;
                    }
                }
                let (end, assertion) =
                    parse_escape(&chars, pos, unicode, unicode_sets, false, captures)?;
                pos = end;
                quantifiable = Some(if assertion {
                    GroupKind::Assertion
                } else {
                    GroupKind::Atom
                });
                just_quantified = false;
            }
            '[' => {
                pos = parse_class(&chars, pos, unicode, unicode_sets, captures)?;
                quantifiable = Some(GroupKind::Atom);
                just_quantified = false;
            }
            '(' => {
                let (kind, prefix_len) = group_prefix(&chars, pos)?;
                groups.push(kind);
                if kind == GroupKind::Atom {
                    alt_stack.push(0);
                }
                // Named capture group `(?<name>`.
                if chars.get(pos + 2) == Some(&'<')
                    && !matches!(chars.get(pos + 3), Some('=' | '!'))
                {
                    if let Some((_, name)) = read_group_name(&chars, pos + 3) {
                        named_groups.push((name, alt_stack.clone()));
                    }
                }
                pos += prefix_len;
                quantifiable = None;
                just_quantified = false;
            }
            ')' => {
                let Some(kind) = groups.pop() else {
                    return Err("unmatched `)` in regular expression");
                };
                if kind == GroupKind::Atom {
                    alt_stack.pop();
                }
                pos += 1;
                quantifiable = Some(kind);
                just_quantified = false;
            }
            '^' | '$' => {
                pos += 1;
                quantifiable = Some(GroupKind::Assertion);
                just_quantified = false;
            }
            '|' => {
                pos += 1;
                quantifiable = None;
                just_quantified = false;
                if let Some(last) = alt_stack.last_mut() {
                    *last += 1;
                }
            }
            '*' | '+' | '?' => {
                if chars[pos] == '?' && just_quantified {
                    pos += 1;
                    just_quantified = false;
                    continue;
                }
                require_quantifiable(quantifiable, unicode)?;
                pos += 1;
                quantifiable = None;
                just_quantified = true;
            }
            '{' => {
                if let Some((end, min, max)) = braced_quantifier(&chars, pos) {
                    require_quantifiable(quantifiable, unicode)?;
                    if max.is_some_and(|max| max < min) {
                        return Err("regular expression quantifier range is out of order");
                    }
                    pos = end;
                    quantifiable = None;
                    just_quantified = true;
                } else if unicode {
                    return Err("unescaped `{` is not allowed in a Unicode pattern");
                } else {
                    pos += 1;
                    quantifiable = Some(GroupKind::Atom);
                    just_quantified = false;
                }
            }
            ']' | '}' if unicode => {
                return Err("unescaped regular expression syntax character");
            }
            '.' => {
                pos += 1;
                quantifiable = Some(GroupKind::Atom);
                just_quantified = false;
            }
            _ => {
                pos += 1;
                quantifiable = Some(GroupKind::Atom);
                just_quantified = false;
            }
        }
    }

    // Duplicate group names are a SyntaxError only when both groups can appear
    // in one alternative (ECMA-262 22.2.2.1, NamedCapturingGroups): two groups
    // share an alternative iff one signature is a prefix of the other. This
    // permits `(?<x>a)|(?<x>b)` (disjoint alternatives, ES2025).
    for i in 0..named_groups.len() {
        let (name, sig) = &named_groups[i];
        for (other, other_sig) in &named_groups[i + 1..] {
            if name != other {
                continue;
            }
            let prefix = sig.len() <= other_sig.len() && sig[..] == other_sig[..sig.len()];
            let other_prefix =
                other_sig.len() <= sig.len() && other_sig[..] == sig[..other_sig.len()];
            if prefix || other_prefix {
                return Err("duplicate named capture group");
            }
        }
    }
    // A `\k<name>` backreference must resolve to a defined group (ECMA-262
    // 22.2.2.1/22.2.2.2, named-group early errors). Check after the walk so a
    // forward reference `/\k<a>(?<a>x)/` is caught too. A bare `\k` is a
    // literal only when the pattern has no named groups at all.
    let defined: Vec<&str> = named_groups.iter().map(|(n, _)| n.as_str()).collect();
    if (saw_bare_k) && (!named_groups.is_empty() || !backrefs.is_empty()) {
        return Err("bare `\\k` with named groups in play");
    }
    // A dangling `\k<name>` is an early error whenever named groups are in
    // play (any mode). A pattern with NO named groups keeps the Annex B legacy
    // reading in non-Unicode mode: `\k` is a literal `k` followed by the
    // literal `<name>` text (implemented by the matching engine). Unicode mode
    // always errors.
    if unicode || !named_groups.is_empty() {
        if let Some(name) = backrefs.iter().find(|n| !defined.contains(&n.as_str())) {
            return Err("dangling named backreference");
        }
        // Same rule for a malformed `\k<...` name: once named groups are in
        // play (or in Unicode mode) it is a syntax error; a pattern with NO
        // named groups keeps the Annex B legacy literal reading.
        if saw_malformed_k {
            return Err("invalid named backreference");
        }
    }

    if groups.is_empty() {
        Ok(())
    } else {
        Err("unterminated group in regular expression")
    }
}

fn require_quantifiable(kind: Option<GroupKind>, unicode: bool) -> Result<(), &'static str> {
    match kind {
        Some(GroupKind::Atom) => Ok(()),
        // Annex B permits quantified lookaheads in non-Unicode patterns.
        Some(GroupKind::LookAhead) if !unicode => Ok(()),
        _ => Err("regular expression quantifier has no valid atom"),
    }
}

/// Read a `RegExpIdentifierName` starting at `chars[start]` (the first name
/// char). The name is an ECMAScript identifier: first char ID_Start, the rest
/// ID_Continue, terminated by `>`. Returns `(end_after_gt, name)`.
fn read_group_name(chars: &[char], start: usize) -> Option<(usize, String)> {
    let mut name = String::new();
    let mut pos = start;
    loop {
        let c = match *chars.get(pos)? {
            '>' => return (!name.is_empty()).then_some((pos + 1, name)),
            '\\' if chars.get(pos + 1) == Some(&'u') => {
                pos += 2;
                let end = unicode_escape(chars, pos).ok()?;
                let braced = chars[pos] == '{';
                let hex = |digits: &[char]| {
                    digits
                        .iter()
                        .try_fold(0u32, |v, c| v.checked_mul(16)?.checked_add(c.to_digit(16)?))
                };
                let mut code = if braced {
                    hex(&chars[pos + 1..end - 1])?
                } else {
                    hex(&chars[pos..end])?
                };
                pos = end;
                // Group names always use UnicodeMode, even without /u.
                if !braced && (0xd800..=0xdbff).contains(&code) {
                    if chars.get(pos..pos + 2)? != ['\\', 'u'] {
                        return None;
                    }
                    let low = hex(chars.get(pos + 2..pos + 6)?)?;
                    if !(0xdc00..=0xdfff).contains(&low) {
                        return None;
                    }
                    code = 0x10000 + ((code - 0xd800) << 10) + low - 0xdc00;
                    pos += 6;
                }
                char::from_u32(code)?
            }
            c => {
                pos += 1;
                c
            }
        };
        let valid = if name.is_empty() {
            js_lexer::lexer::is_id_start(c)
        } else {
            js_lexer::lexer::is_id_continue(c)
        };
        if !valid {
            return None;
        }
        name.push(c);
    }
}

fn group_prefix(chars: &[char], pos: usize) -> Result<(GroupKind, usize), &'static str> {
    if chars.get(pos + 1) != Some(&'?') {
        return Ok((GroupKind::Atom, 1));
    }
    match (chars.get(pos + 2), chars.get(pos + 3)) {
        (Some(':'), _) => Ok((GroupKind::Atom, 3)),
        (Some('=' | '!'), _) => Ok((GroupKind::LookAhead, 3)),
        (Some('<'), Some('=' | '!')) => Ok((GroupKind::Assertion, 4)),
        (Some('<'), _) => match read_group_name(chars, pos + 3) {
            Some((end, _)) => Ok((GroupKind::Atom, end - pos)),
            None => Err("invalid named capture group"),
        },
        _ => modifier_group_prefix(chars, pos)
            .map(|length| (GroupKind::Atom, length))
            .ok_or("invalid regular expression group prefix"),
    }
}

fn modifier_group_prefix(chars: &[char], pos: usize) -> Option<usize> {
    let mut cursor = pos + 2;
    let mut add = 0u8;
    while let Some(flag) = chars.get(cursor).and_then(|flag| modifier_bit(*flag)) {
        if add & flag != 0 {
            return None;
        }
        add |= flag;
        cursor += 1;
    }
    let mut remove = 0u8;
    if chars.get(cursor) == Some(&'-') {
        cursor += 1;
        while let Some(flag) = chars.get(cursor).and_then(|flag| modifier_bit(*flag)) {
            if remove & flag != 0 {
                return None;
            }
            remove |= flag;
            cursor += 1;
        }
    }
    ((add != 0 || remove != 0) && add & remove == 0 && chars.get(cursor) == Some(&':'))
        .then_some(cursor - pos + 1)
}

fn modifier_bit(flag: char) -> Option<u8> {
    match flag {
        'i' => Some(1),
        'm' => Some(2),
        's' => Some(4),
        _ => None,
    }
}

fn braced_quantifier(chars: &[char], pos: usize) -> Option<(usize, usize, Option<usize>)> {
    let mut cursor = pos + 1;
    let min_start = cursor;
    while chars.get(cursor).is_some_and(char::is_ascii_digit) {
        cursor += 1;
    }
    if cursor == min_start {
        return None;
    }
    let min = decimal(chars, min_start, cursor)?;
    let max = if chars.get(cursor) == Some(&',') {
        cursor += 1;
        let max_start = cursor;
        while chars.get(cursor).is_some_and(char::is_ascii_digit) {
            cursor += 1;
        }
        if cursor == max_start {
            None
        } else {
            Some(decimal(chars, max_start, cursor)?)
        }
    } else {
        Some(min)
    };
    (chars.get(cursor) == Some(&'}')).then_some((cursor + 1, min, max))
}

fn decimal(chars: &[char], start: usize, end: usize) -> Option<usize> {
    chars[start..end].iter().try_fold(0usize, |value, digit| {
        value
            .checked_mul(10)?
            .checked_add(digit.to_digit(10)? as usize)
    })
}

fn parse_class(
    chars: &[char],
    start: usize,
    unicode: bool,
    unicode_sets: bool,
    captures: usize,
) -> Result<usize, &'static str> {
    if unicode_sets {
        return parse_unicode_set_class(chars, start, captures).map(|(end, _)| end);
    }
    let mut pos = start + 1;
    if chars.get(pos) == Some(&'^') {
        pos += 1;
    }
    while pos < chars.len() {
        if chars[pos] == ']' {
            return Ok(pos + 1);
        }
        let (next, left) = parse_class_atom(chars, pos, unicode, captures)?;
        pos = next;
        if chars.get(pos) == Some(&'-') && chars.get(pos + 1) != Some(&']') {
            let (next, right) = parse_class_atom(chars, pos + 1, unicode, captures)?;
            if unicode {
                match (left, right) {
                    (ClassAtom::Singleton(a), ClassAtom::Singleton(b)) if a <= b => {}
                    (ClassAtom::Singleton(_), ClassAtom::Singleton(_)) => {
                        return Err("regular expression character class range is out of order");
                    }
                    _ => return Err("character class escape cannot be a range endpoint"),
                }
            }
            pos = next;
        }
    }
    Err("unterminated regular expression character class")
}

fn parse_unicode_set_class(
    chars: &[char],
    start: usize,
    captures: usize,
) -> Result<(usize, bool), &'static str> {
    let mut pos = start + 1;
    let negated = chars.get(pos) == Some(&'^');
    if negated {
        pos += 1;
    }
    if chars.get(pos) == Some(&']') {
        return Ok((pos + 1, false));
    }

    let (next, first_strings) = parse_unicode_set_operand(chars, pos, captures)?;
    pos = next;
    let mut may_contain_strings = first_strings;
    let operator = match (chars.get(pos), chars.get(pos + 1)) {
        (Some('&'), Some('&')) => Some('&'),
        (Some('-'), Some('-')) => Some('-'),
        _ => None,
    };
    if let Some(operator) = operator {
        while chars.get(pos) == Some(&operator) && chars.get(pos + 1) == Some(&operator) {
            let (next, strings) = parse_unicode_set_operand(chars, pos + 2, captures)?;
            may_contain_strings |= strings;
            pos = next;
        }
        if chars.get(pos) != Some(&']') {
            return Err("cannot mix Unicode set operators");
        }
    } else {
        while chars.get(pos) != Some(&']') {
            if pos >= chars.len() {
                return Err("unterminated Unicode set character class");
            }
            let (next, strings) = parse_unicode_set_operand(chars, pos, captures)?;
            may_contain_strings |= strings;
            pos = next;
        }
    }
    if negated && may_contain_strings {
        return Err("cannot negate a Unicode set containing strings");
    }
    Ok((pos + 1, may_contain_strings))
}

fn parse_unicode_set_operand(
    chars: &[char],
    pos: usize,
    captures: usize,
) -> Result<(usize, bool), &'static str> {
    if chars.get(pos) == Some(&'[') {
        return parse_unicode_set_class(chars, pos, captures);
    }
    let (mut end, left, strings) = parse_unicode_set_atom(chars, pos, captures)?;
    if matches!(left, ClassAtom::Singleton(_))
        && chars.get(end) == Some(&'-')
        && chars.get(end + 1) != Some(&'-')
        && chars.get(end + 1) != Some(&']')
    {
        let (next, right, right_strings) = parse_unicode_set_atom(chars, end + 1, captures)?;
        match (left, right) {
            (ClassAtom::Singleton(a), ClassAtom::Singleton(b)) if a <= b => {}
            (ClassAtom::Singleton(_), ClassAtom::Singleton(_)) => {
                return Err("regular expression character class range is out of order");
            }
            _ => return Err("Unicode set range endpoint must be a character"),
        }
        end = next;
        return Ok((end, strings || right_strings));
    }
    Ok((end, strings))
}

fn parse_unicode_set_atom(
    chars: &[char],
    pos: usize,
    captures: usize,
) -> Result<(usize, ClassAtom, bool), &'static str> {
    if chars.get(pos) != Some(&'\\') {
        let Some(&character) = chars.get(pos) else {
            return Err("unterminated Unicode set character class");
        };
        if matches!(character, ']' | '(' | ')' | '{' | '}' | '/' | '-' | '|')
            || (is_reserved_double_punctuator(character) && chars.get(pos + 1) == Some(&character))
        {
            return Err("unescaped character is not allowed in a Unicode set");
        }
        return Ok((pos + 1, ClassAtom::Singleton(character), false));
    }

    if chars.get(pos + 1) == Some(&'q') {
        let end = parse_class_string_disjunction(chars, pos + 2)?;
        return Ok((end, ClassAtom::Set, true));
    }
    if matches!(chars.get(pos + 1), Some('p' | 'P')) {
        let (end, strings) = parse_property_name(chars, pos + 2, true, chars[pos + 1] == 'P')?;
        return Ok((end, ClassAtom::Set, strings));
    }
    let (end, atom) = parse_escape_kind(chars, pos, true, true, captures)?;
    Ok((end, atom, false))
}

fn parse_class_string_disjunction(chars: &[char], mut pos: usize) -> Result<usize, &'static str> {
    if chars.get(pos) != Some(&'{') {
        return Err("invalid class string disjunction");
    }
    pos += 1;
    loop {
        match chars.get(pos) {
            None => return Err("unterminated class string disjunction"),
            Some('}') => return Ok(pos + 1),
            Some('\\') => {
                let escaped = chars
                    .get(pos + 1)
                    .copied()
                    .ok_or("bad class string escape")?;
                pos = match escaped {
                    'b' | 'f' | 'n' | 'r' | 't' | 'v' => pos + 2,
                    'x' => fixed_hex_escape(chars, pos + 2, 2)?,
                    'u' => unicode_escape(chars, pos + 2)?,
                    character if is_unicode_set_syntax_character(character) => pos + 2,
                    _ => return Err("invalid class string escape"),
                };
            }
            Some(_) => pos += 1,
        }
    }
}

/// Recognize exactly the Unicode property names permitted by ECMAScript.
/// Literal validation and the dynamic RegExp compiler share this classifier.
/// Loose Unicode alias matching (case folding or whitespace) is forbidden.
pub enum RegExpProperty {
    Binary(icu_properties::CodePointSetDataBorrowed<'static>),
    Category(icu_properties::props::GeneralCategoryGroup),
    Script(icu_properties::props::Script, bool),
    Any,
    Ascii,
    Assigned,
    Strings,
}

impl RegExpProperty {
    pub fn parse(property: &str) -> Option<Self> {
        use icu_properties::props::{GeneralCategory, GeneralCategoryGroup as Group, Script};
        use icu_properties::PropertyParser;
        let category = |value: &str| {
            let group = match value {
                "C" | "Other" => Group::Other,
                "LC" | "Cased_Letter" => Group::CasedLetter,
                "L" | "Letter" => Group::Letter,
                "M" | "Mark" | "Combining_Mark" => Group::Mark,
                "N" | "Number" => Group::Number,
                "P" | "Punctuation" | "punct" => Group::Punctuation,
                "S" | "Symbol" => Group::Symbol,
                "Z" | "Separator" => Group::Separator,
                "cntrl" => GeneralCategory::Control.into(),
                "digit" => GeneralCategory::DecimalNumber.into(),
                _ => PropertyParser::<GeneralCategory>::new().get_strict(value)?.into(),
            };
            Some(Self::Category(group))
        };
        if let Some((key,value)) = property.split_once('=') {
            return match key {
                "Script" | "sc" | "Script_Extensions" | "scx" => {
                    let script = PropertyParser::<Script>::new().get_strict(value)?;
                    Some(Self::Script(script, matches!(key,"Script_Extensions"|"scx")))
                }
                "General_Category" | "gc" => category(value),
                _ => None,
            };
        }
        let name = match property {
            "Any" => return Some(Self::Any),
            "ASCII" => return Some(Self::Ascii),
            "Assigned" => return Some(Self::Assigned),
            "Basic_Emoji" | "Emoji_Keycap_Sequence" | "RGI_Emoji" | "RGI_Emoji_Flag_Sequence"
            | "RGI_Emoji_Modifier_Sequence" | "RGI_Emoji_Tag_Sequence" | "RGI_Emoji_ZWJ_Sequence"
                => return Some(Self::Strings),
            "space" => "White_Space",
            "IDSB" | "IDS_Binary_Operator" => "Ids_Binary_Operator",
            "IDST" | "IDS_Trinary_Operator" => "Ids_Trinary_Operator",
            "IDC" | "ID_Continue" => "Id_Continue",
            "IDS" | "ID_Start" => "Id_Start",
            "Ids_Binary_Operator" | "Ids_Trinary_Operator" | "Id_Continue" | "Id_Start" => return None,
            _ => property,
        };
        icu_properties::CodePointSetData::new_for_ecma262(name.as_bytes())
            .map(Self::Binary)
            .or_else(|| category(property))
    }
}

fn parse_property_name(chars: &[char], mut pos: usize, sets:bool, negated:bool) -> Result<(usize, bool), &'static str> {
    if chars.get(pos) != Some(&'{') {
        return Err("invalid Unicode property escape");
    }
    pos += 1;
    let start = pos;
    while chars.get(pos).is_some_and(|character| *character != '}') { pos += 1; }
    if pos == start || chars.get(pos) != Some(&'}') {
        return Err("invalid Unicode property escape");
    }
    let name = chars[start..pos].iter().collect::<String>();
    let property=RegExpProperty::parse(&name).ok_or("unknown Unicode property")?;
    let strings=matches!(property,RegExpProperty::Strings);
    if strings && !sets {return Err("properties of strings require the Unicode Sets flag");}
    if strings && negated {return Err("a Unicode property of strings cannot be negated");}
    Ok((pos+1,strings))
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

fn parse_class_atom(
    chars: &[char],
    pos: usize,
    unicode: bool,
    captures: usize,
) -> Result<(usize, ClassAtom), &'static str> {
    if chars.get(pos) == Some(&'\\') {
        let (end, kind) = parse_escape_kind(chars, pos, unicode, true, captures)?;
        Ok((end, kind))
    } else {
        chars
            .get(pos)
            .copied()
            .map(|character| (pos + 1, ClassAtom::Singleton(character)))
            .ok_or("unterminated regular expression character class")
    }
}

fn parse_escape(
    chars: &[char],
    pos: usize,
    unicode: bool,
    unicode_sets: bool,
    in_class: bool,
    captures: usize,
) -> Result<(usize, bool), &'static str> {
    if unicode && matches!(chars.get(pos + 1), Some('p' | 'P')) {
        let (end, _) = parse_property_name(chars, pos + 2, unicode_sets, chars[pos + 1]=='P')?;
        return Ok((end,false));
    }
    let (end, kind) = parse_escape_kind(chars, pos, unicode, in_class, captures)?;
    let assertion = !in_class
        && matches!(chars.get(pos + 1), Some('b' | 'B'))
        && matches!(kind, ClassAtom::Set);
    Ok((end, assertion))
}

fn parse_escape_kind(
    chars: &[char],
    pos: usize,
    unicode: bool,
    in_class: bool,
    captures: usize,
) -> Result<(usize, ClassAtom), &'static str> {
    let Some(&escaped) = chars.get(pos + 1) else {
        return Err("incomplete regular expression escape");
    };
    let mut end = pos + 2;
    let result = match escaped {
        'd' | 'D' | 's' | 'S' | 'w' | 'W' => ClassAtom::Set,
        'b' if !in_class => ClassAtom::Set,
        'B' if !in_class => ClassAtom::Set,
        'b' if in_class => ClassAtom::Singleton('\u{0008}'),
        'f' | 'n' | 'r' | 't' | 'v' => ClassAtom::Singleton(escaped),
        'c' => {
            match chars.get(end).copied() {
                Some(control) if control.is_ascii_alphabetic()
                    || (!unicode && in_class && (control.is_ascii_digit() || control == '_')) =>
                {
                    end += 1;
                    ClassAtom::Singleton(char::from(control as u8 % 32))
                }
                _ if unicode => return Err("invalid regular expression control escape"),
                _ => {
                    // Annex B treats the slash as literal and parses c next.
                    end -= 1;
                    ClassAtom::Singleton('\\')
                }
            }
        }
        '0'..='9' if !unicode && in_class => {
            let (value, used) = legacy_regexp_digit(&chars[pos + 1..]).unwrap();
            end = pos + 1 + used;
            ClassAtom::Singleton(value)
        }
        'x' if unicode => {
            end = fixed_hex_escape(chars, end, 2)?;
            ClassAtom::Singleton('\0')
        }
        'u' if unicode => {
            end = unicode_escape(chars, end)?;
            ClassAtom::Singleton('\0')
        }
        '0' => {
            if unicode && chars.get(end).is_some_and(char::is_ascii_digit) {
                return Err("legacy octal escape is not allowed in a Unicode pattern");
            }
            ClassAtom::Singleton('\0')
        }
        '1'..='9' if unicode => {
            if in_class {
                return Err("decimal escape is not allowed in a Unicode character class");
            }
            let start = pos + 1;
            while chars.get(end).is_some_and(char::is_ascii_digit) {
                end += 1;
            }
            if decimal(chars, start, end).is_none_or(|index| index > captures) {
                return Err("invalid decimal backreference in Unicode pattern");
            }
            ClassAtom::Singleton('\0')
        }
        'k' if unicode => {
            if chars.get(end) != Some(&'<') {
                return Err("invalid named backreference in Unicode pattern");
            }
            end += 1;
            let name_start = end;
            while end < chars.len() && chars[end] != '>' {
                end += 1;
            }
            if end == name_start || end == chars.len() {
                return Err("invalid named backreference in Unicode pattern");
            }
            end += 1;
            ClassAtom::Singleton('\0')
        }
        'p' | 'P' if unicode => {
            (end, _) = parse_property_name(chars,end,false,escaped=='P')?;
            ClassAtom::Set
        }
        _ if unicode => {
            let syntax = "^$\\.*+?()[]{}|/".contains(escaped) || (in_class && escaped == '-');
            if !syntax {
                return Err("invalid identity escape in Unicode pattern");
            }
            ClassAtom::Singleton(escaped)
        }
        _ => ClassAtom::Singleton(escaped),
    };
    Ok((end, result))
}

fn fixed_hex_escape(chars: &[char], start: usize, digits: usize) -> Result<usize, &'static str> {
    let end = start + digits;
    if end <= chars.len() && chars[start..end].iter().all(char::is_ascii_hexdigit) {
        Ok(end)
    } else {
        Err("invalid hexadecimal escape in Unicode pattern")
    }
}

fn unicode_escape(chars: &[char], start: usize) -> Result<usize, &'static str> {
    if chars.get(start) != Some(&'{') {
        return fixed_hex_escape(chars, start, 4);
    }
    let mut end = start + 1;
    let digit_start = end;
    let mut value = 0u32;
    while let Some(digit) = chars.get(end).and_then(|character| character.to_digit(16)) {
        value = value
            .checked_mul(16)
            .and_then(|current| current.checked_add(digit))
            .ok_or("Unicode escape is out of range")?;
        end += 1;
    }
    if end == digit_start || chars.get(end) != Some(&'}') || value > 0x10ffff {
        Err("invalid Unicode code point escape")
    } else {
        Ok(end + 1)
    }
}

/// Decode one non-Unicode decimal escape that is not a backreference.
/// Octal digits starting with 0..3 consume up to three digits, 4..7 only
/// two. 8 and 9 are identity escapes. The returned length excludes the slash.
pub fn legacy_regexp_digit(digits: &[char]) -> Option<(char, usize)> {
    let &first = digits.first()?;
    let width = match first {
        '0'..='3' => 3,
        '4'..='7' => 2,
        '8' | '9' => return Some((first, 1)),
        _ => return None,
    };
    let mut value = 0u8;
    let mut consumed = 0;
    for digit in digits.iter().take(width).map_while(|c| c.to_digit(8)) {
        value = value * 8 + digit as u8;
        consumed += 1;
    }
    Some((char::from(value), consumed))
}

/// Count the capturing groups in the entire pattern, including forward
/// references, without counting escaped parentheses or class contents.
pub fn capture_count(chars: &[char]) -> usize {
    let mut count = 0;
    let mut pos = 0;
    let mut in_class = false;
    while pos < chars.len() {
        match chars[pos] {
            '\\' => pos += 2,
            '[' => {
                in_class = true;
                pos += 1;
            }
            ']' => {
                in_class = false;
                pos += 1;
            }
            '(' if !in_class => {
                if chars.get(pos + 1) != Some(&'?')
                    || matches!(chars.get(pos + 2), Some('<'))
                        && !matches!(chars.get(pos + 3), Some('=' | '!'))
                {
                    count += 1;
                }
                pos += 1;
            }
            _ => pos += 1,
        }
    }
    count
}

#[cfg(test)]
mod tests {
    use super::validate_pattern;

    #[test]
    fn validates_quantifier_and_assertion_positions() {
        for pattern in ["?", "{2}", "{2,}", "{2,3}", ".(?<=.)?", ".(?<!.){2,3}"] {
            assert!(validate_pattern(pattern, "").is_err(), "{pattern}");
        }
        assert!(validate_pattern(".(?=.)?", "").is_ok());
        assert!(validate_pattern(".(?=.)?", "u").is_err());
    }

    #[test]
    fn validates_unicode_escapes_and_class_ranges() {
        for pattern in [
            "\\c0",
            "\\M",
            "\\1",
            "\\8",
            "\\k",
            "\\u{110000}",
            "\\u{1,}",
            "[\\d-a]",
            "[\\s-\\d]",
            "[%-\\d]",
        ] {
            assert!(validate_pattern(pattern, "u").is_err(), "{pattern}");
        }
        for pattern in ["\\cA", "\\u{10ffff}", "[a-z]", "(?<a>a)\\1"] {
            assert!(validate_pattern(pattern, "u").is_ok(), "{pattern}");
        }
    }

    #[test]
    fn validates_inline_modifier_groups() {
        for pattern in ["(?i:a)", "(?-m:^a$)", "(?s-:.)"] {
            assert!(validate_pattern(pattern, "").is_ok(), "{pattern}");
        }
        for pattern in ["(?-:a)", "(?ii:a)", "(?i-ii:a)", "(?i-i:a)", "(?g:a)"] {
            assert!(validate_pattern(pattern, "").is_err(), "{pattern}");
        }
    }

    #[test]
    fn decodes_capture_identifiers_before_comparing_them() {
        for flags in ["", "u", "v"] {
            for pattern in [
                r"(?<\u0061>b)\k<a>",
                r"(?<𝑓>a)\k<\ud835\udc53>",
                r"(?<\u{1D453}>a)\k<𝑓>",
            ] {
                assert!(
                    validate_pattern(pattern, flags).is_ok(),
                    "{pattern}/{flags}"
                );
            }
            for pattern in [
                r"(?<a>a)(?<\u0061>b)",
                r"(?<\ud800>a)",
                r"(?<\u{110000}>a)",
                r"(?<\u0030>a)",
            ] {
                assert!(
                    validate_pattern(pattern, flags).is_err(),
                    "{pattern}/{flags}"
                );
            }
        }
    }

    #[test]
    fn validates_named_group_names_and_backreferences() {
        // Valid names and backreferences.
        for pattern in [
            "(?<a>a)\\k<a>",
            "(?<a>.)",
            "(?<a>a)(?<b>b)",
            "(?<_>a)",
            "(?<$>a)",
            "(?<__proto__>.)",
            "(?<a42>a)",
            "(?<the2>the)",
        ] {
            assert!(validate_pattern(pattern, "").is_ok(), "{pattern}");
            assert!(validate_pattern(pattern, "u").is_ok(), "{pattern}");
        }
        // Disjoint-alternative duplicate names are legal (ES2025).
        for pattern in ["(?<x>a)|(?<x>b)", "(?:(?<x>a)|(?<x>b)){2}"] {
            assert!(validate_pattern(pattern, "").is_ok(), "{pattern}");
        }
        // Duplicate names sharing one alternative.
        for pattern in ["(?<a>a)(?<a>a)", "(?<a>a)(?<b>b)(?<a>a)"] {
            assert!(validate_pattern(pattern, "").is_err(), "{pattern}");
        }
        // A named group anywhere in the pattern disables Annex B's legacy
        // identity escape for `\k`, including in forward references.
        assert!(validate_pattern(r"\k<missing>", "").is_ok());
        assert!(validate_pattern(r"\k<missing>", "u").is_err());
        for pattern in [
            "(?<a>a)\\k<ab>",
            "(?<ab>a)\\k<a>",
            "\\k<a>(?<ab>a)",
            "(?<a>.)\\k<b>",
        ] {
            assert!(validate_pattern(pattern, "").is_err(), "{pattern}");
            assert!(validate_pattern(pattern, "u").is_err(), "{pattern}");
        }
        // Name character validity.
        for pattern in [
            "(?<42a>a)",
            "(?<:a>a)",
            "(?<a:>a)",
            "(?<❤>a)",
            "(?<a\\uD83D\\uDF12>.)",
        ] {
            assert!(validate_pattern(pattern, "").is_err(), "{pattern}");
        }
        // Bare `\k` is a literal only without named groups; with them it is an
        // early error.
        assert!(validate_pattern("\\k", "").is_ok());
        assert!(validate_pattern("a\\k", "").is_ok());
        for pattern in ["(?<a>.)\\k", "\\k(?<a>.)"] {
            assert!(validate_pattern(pattern, "").is_err(), "{pattern}");
        }
    }

    #[test]
    fn validates_unicode_sets_grammar_and_string_properties() {
        for pattern in [
            r"[[0-9]&&[5-9]]",
            r"[\d--[2468]]",
            r"[[a-c]\q{xy|z}]",
            r"\p{RGI_Emoji}",
            r"[\p{Emoji_Keycap_Sequence}&&\q{1\uFE0F\u20E3}]",
        ] {
            assert!(validate_pattern(pattern, "v").is_ok(), "{pattern}");
        }
        for pattern in [
            r"[a&&b--c]",
            r"[^\q{ab}]",
            r"[\P{Basic_Emoji}]",
            r"[&&]",
            r"[--]",
        ] {
            assert!(validate_pattern(pattern, "v").is_err(), "{pattern}");
        }
        assert!(validate_pattern(r"\p{RGI_Emoji}", "u").is_err());
        assert!(validate_pattern(r"\P{RGI_Emoji}", "v").is_err());
    }
}

#[test]
fn unicode_property_aliases_are_exact_in_literals_and_classes() {
    for name in ["ASCII", "L", "gc=Letter", "scx=Grek", "Script=Latin", "space", "ID_Start"] {
        assert!(validate_pattern(&format!(r"\p{{{name}}}"),"u").is_ok(),"{name}");
    }
    for name in ["ascii", "ASCII=Y", "Id_Start", "sc=latin", "scx= Grek", "Letter=Y", "Latin"] {
        for flags in ["u","v"] {
            assert!(validate_pattern(&format!(r"[\P{{{name}}}]"), flags).is_err(),"{name}");
        }
    }
    assert!(validate_pattern(".","uv").is_err());
}
