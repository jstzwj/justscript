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
    /// 字符类:ranges + negated + ignore_case + **ASCII 位图**(编译期
    /// 预计算,低 128 位每字符一 bit;ASCII 输入 O(1) 位查替代区间
    /// 线性扫——class_matches 是懒捕获后的第 4 热点)。位图只覆盖
    /// 精确命中;非 ASCII 或 case 变体回退 `class_matches` 全语义。
    Class(Vec<(u32, u32)>, bool, bool, u128),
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

impl Insn {
    /// 编译 `Class` 指令并预计算 ASCII 位图(逐位置位,编译期一次)。
    pub(crate) fn class(ranges: Vec<(u32, u32)>, negated: bool, ignore_case: bool) -> Self {
        let mut bitmap: u128 = 0;
        for &(lo, hi) in &ranges {
            let lo = lo.max(0);
            let hi = hi.min(127);
            let mut cp = lo;
            while cp <= hi {
                bitmap |= 1u128 << cp;
                cp += 1;
            }
        }
        Insn::Class(ranges, negated, ignore_case, bitmap)
    }
}

/// A compiled regex program (AST + optional NFA instructions + flags + groups).
#[derive(Debug, Clone)]
pub struct RegexProgram {
    filter: filter::Filter,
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


use vm::complement_code_point_ranges;

mod compiler;
mod filter;
mod parser;
mod properties;
mod vm;

pub use compiler::{compile, compile_js_string};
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
