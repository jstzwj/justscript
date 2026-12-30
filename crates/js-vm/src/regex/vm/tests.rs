use super::*;

#[test]
fn merged_starts_agree_with_independent_ordered_threads() {
    // Use the full capture VM as an oracle at each possible start.
    let mut inputs = vec![String::new(), "😀ab😀".into(), "a\nb\nA".into()];
    for n in 1..=6 {
        for mask in 0..1 << n {
            inputs.push(
                (0..n)
                    .map(|i| if mask & (1 << i) != 0 { 'a' } else { 'b' })
                    .collect(),
            );
        }
    }
    for (source, flags) in [
        ("a.*b|a", ""),
        ("ab|b", ""),
        ("aaab|aa", ""),
        ("a.+?b|a+", ""),
        ("(a+)(b?)", ""),
        ("(a|ab)(b*)", ""),
        ("(ab|a)+b", ""),
        ("(b*)(a*?)$", ""),
        ("(a?)b|a$", ""),
        ("a.*z|b", ""),
        ("^a+|b$", "mi"),
        ("[ab]*?b", ""),
        (r"\b(a+)|b\B", ""),
        ("(a)|(b)", ""),
        ("(?:b|a*)", ""),
        ("[^a]+|a+", "u"),
        ("(.)b|.a", "u"),
        ("😀|a.", "u"),
        ("a.*b|b", "s"),
        ("", ""),
    ] {
        let program = compile(source, flags).unwrap();
        assert!(!program.needs_backtrack, "{source}");
        for input in &inputs {
            let tape = regex_tape(input, program.unicode);
            for start in 0..=tape.chars.len() {
                let expected = (start..=tape.chars.len())
                    .find_map(|s| program.pike_chars_capturing(&tape, s, input));
                let actual = program.run_from_tape(input, &tape, start, false);
                assert_eq!(
                    actual.as_ref().map(|m| &m.captures_utf16),
                    expected.as_ref().map(|m| &m.captures_utf16),
                    "{source}/{flags} on {input:?} starting at {start}"
                );
                let sticky = program.run_from_tape(input, &tape, start, true);
                let fixed = program.pike_chars_capturing(&tape, start, input);
                assert_eq!(
                    sticky.map(|m| m.captures),
                    fixed.map(|m| m.captures),
                    "sticky {source}/{flags} on {input:?} at {start}"
                );
            }
        }
    }
}

#[test]
fn sticky_search_limits_origins_in_both_matchers() {
    for pattern in [r"(ab)+", r"(ab)\1", r"(?=ab)abab", r"(?<=x)abab"] {
        let program = compile(pattern, "y").unwrap();
        let input = JsString::from("xabab");
        assert!(program.exec_cached(&input, 0, 1, true).is_none());
        for (start, sticky) in [(1, true), (0, false)] {
            let m = program.exec_cached(&input, start, 1, sticky).unwrap();
            assert_eq!(m.full_match_utf16(), Some((1, 5)));
        }
    }
}

#[test]
fn long_greedy_failure_keeps_the_earliest_pending_match() {
    let input = "a".repeat(30000);
    let p = compile("a.*z|aa", "").unwrap();
    assert_eq!(p.run(&input, 0).unwrap().full_match(), Some((0, 2)));
    assert!(compile("a+b", "").unwrap().run(&input, 0).is_none());
}

#[test]
fn literal_search_and_mandatory_substrings_agree_with_decoded_execution() {
    let inputs = [
        "", "abc", "a\nabc", "abcxabc", "⛄abc", "ab", "cabc", "xyz", "xyz!",
        "ABc", "😀a", "abc😀abc", "axbabcxdef", "aaa\0abc", "d1aaaaad1",
    ];
    let mut inputs: Vec<_> = inputs.into_iter().map(JsString::from).collect();
    inputs.push(JsString::from_code_units(vec![0xd800, 97, 98, 99, 0xdc00]));
    for source in [
        "abc", "d1", "a", "^abc", "(abc)", "(?:abc)+", "x*abc", "[ab]*abc",
        "(abc)?xyz", "(abc|xyz)", "(?:abc)*", "abc(?:xyz)?", "(?:x?abc)?",
        "(?=abc)", "(?<=abc)x", ".*abc", "(abc)\\1", "😀a", "abc.*def", "",
    ] {
        for flags in ["", "u", "i", "m", "iu"] {
            let program = compile(source, flags).unwrap();
            for input in &inputs {
                let tape = regex_tape_js_string(input, program.unicode);
                for start in 0..=input.len() + 1 {
                    let offset = tape.start_index_utf16(start);
                    for sticky in [false, true] {
                        let expected = program.run_from_tape(input.as_str(), &tape, offset, sticky);
                        let actual = program.exec_cached(input, start, 0, sticky);
                        assert_eq!(
                            actual.map(|m| (m.captures_utf16, m.captures)),
                            expected.map(|m| (m.captures_utf16, m.captures)),
                            "/{source}/{flags} on {input:?}, start={start}, sticky={sticky}"
                        );
                    }
                }
            }
        }
    }
}
