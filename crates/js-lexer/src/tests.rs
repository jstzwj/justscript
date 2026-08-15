use crate::{tokenize, Cursor};
use js_syntax::token::TokenKind;

fn nontrivia(src: &str) -> Vec<TokenKind> {
    tokenize(src)
        .filter(|t| !t.kind.is_trivia() && !matches!(t.kind, TokenKind::Eof))
        .map(|t| t.kind)
        .collect()
}

#[test]
fn cursor_smoke() {
    let mut c = Cursor::new("ab");
    assert_eq!(c.bump(), 'a');
    assert_eq!(c.bump(), 'b');
    assert!(c.is_eof());
}

#[test]
fn lex_ident_and_keyword() {
    let toks = nontrivia("foo return");
    assert!(matches!(toks[0], TokenKind::Ident(_)));
    assert!(matches!(toks[1], TokenKind::Keyword(_)));
}

#[test]
fn lex_numbers() {
    let toks = nontrivia("42 0x1F 1.5e3 7n");
    assert_eq!(toks.len(), 4);
    assert!(matches!(toks[3], TokenKind::Bigint(_)));
}

#[test]
fn lex_string_unescapes() {
    for (source, expected) in [("'a\\nb'", "a\nb"), (r"'\uD83D\uDE00'", "😀")] {
        let toks = nontrivia(source);
        match &toks[0] {
            TokenKind::String(s) => assert_eq!(s, expected),
            other => panic!("expected string, got {other:?}"),
        }
    }
}

#[test]
fn template_raw_normalizes_cr_and_crlf_to_lf() {
    let tokens = nontrivia("`a\rb\r\nc`");
    match tokens.as_slice() {
        [TokenKind::Template {
            raw,
            cooked: Some(cooked),
            tail: true,
        }] => {
            assert_eq!(raw, "a\nb\nc");
            assert_eq!(cooked, "a\nb\nc");
        }
        other => panic!("unexpected template tokens: {other:?}"),
    }

    let tokens = nontrivia("`\\\r\\\r\n\\\n`");
    assert!(matches!(
        tokens.as_slice(),
        [TokenKind::Template {
            raw,
            cooked: Some(cooked),
            tail: true,
        }] if raw == "\\\n\\\n\\\n" && cooked.is_empty()
    ));
}

#[test]
fn lex_comments() {
    let toks = nontrivia("// hi\n/* block */ x");
    assert!(matches!(toks[0], TokenKind::Ident(_)));
}

#[test]
fn lex_html_comments() {
    // Annex B (B.1.3): `<!--` opens a to-end-of-line comment at any position.
    assert_eq!(nontrivia("<!-- html open\nvar x;").len(), 3);
    assert_eq!(nontrivia("var x = 1 <!-- trailing open comment\n;").len(), 5);
    // `-->` closes only at line start, optionally after whitespace and
    // line-terminator-free `/* */` comments; the rest of the line is comment.
    assert_eq!(nontrivia("x = 1\n--> close comment\ny = 2").len(), 6);
    assert_eq!(nontrivia("x = 1\n  /* c */ --> close\ny = 2").len(), 6);
    // Mid-line `-->` stays a decrement/greater-than pair (NOT a comment).
    let toks = nontrivia("x-->y");
    assert!(toks.iter().any(|t| matches!(
        t,
        TokenKind::Punctuator(js_syntax::Punctuator::Dec)
    )));
    // A `-->` before any line terminator, but with a prior significant token
    // on the same line, is also not a comment.
    let toks = nontrivia("x -->y");
    assert!(toks.iter().any(|t| matches!(
        t,
        TokenKind::Punctuator(js_syntax::Punctuator::Dec)
    )));
}

#[test]
fn lexes_ecmascript_unicode_space_separators() {
    for whitespace in ['\u{1680}', '\u{202f}', '\u{205f}'] {
        let src = format!("/x/g{whitespace};");
        let tokens: Vec<_> = tokenize(&src).collect();
        assert!(
            tokens
                .iter()
                .any(|token| matches!(token.kind, TokenKind::Whitespace)),
            "U+{:04X}",
            whitespace as u32
        );
        let significant = nontrivia(&src);
        assert!(matches!(
            significant.as_slice(),
            [
                TokenKind::Regex { .. },
                TokenKind::Punctuator(js_syntax::Punctuator::Semicolon)
            ]
        ));
    }

    // U+0085 NEXT LINE is Unicode whitespace, but not ECMAScript WhiteSpace.
    assert!(matches!(
        nontrivia("\u{0085}").as_slice(),
        [TokenKind::Unknown('\u{0085}')]
    ));
}

#[test]
fn unterminated_block_comment_is_not_trivia() {
    let toks = nontrivia("/*/");
    assert!(matches!(toks.as_slice(), [TokenKind::Unknown('/')]))
}

#[test]
fn lex_hashbang_only_at_start() {
    // A leading `#!` line is a comment; the identifier after it survives.
    let toks = nontrivia("#!/usr/bin/env node\nvar x");
    assert_eq!(toks.len(), 2);
    assert!(matches!(toks[1], TokenKind::Ident(_)));
    // `#!` NOT at the start is not a hashbang (it would be `#`/`!` tokens).
    let toks = nontrivia("x #! y");
    assert!(matches!(toks[0], TokenKind::Ident(_)));
}

#[test]
fn lex_escaped_identifiers() {
    // \uXXXX mid-identifier → cooked text.
    let toks = nontrivia("a\\u0062c");
    match &toks[0] {
        TokenKind::Ident(s) => assert_eq!(s, "abc"),
        other => panic!("expected Ident(abc), got {other:?}"),
    }
    // \u{...} brace form.
    let toks = nontrivia("\\u{61}\\u{62}");
    match &toks[0] {
        TokenKind::Ident(s) => assert_eq!(s, "ab"),
        other => panic!("expected Ident(ab), got {other:?}"),
    }
    // An escaped reserved word yields the Keyword token (accepted in property
    // names, rejected as a binding — the parser already enforces that).
    let toks = nontrivia("x.\\u0063ontinue");
    assert!(matches!(
        toks[1],
        TokenKind::Punctuator(js_syntax::Punctuator::Dot)
    ));
    assert!(matches!(&toks[2], TokenKind::Keyword(k) if k.as_str() == "continue"));
}

#[test]
fn lex_numeric_separators() {
    let toks = nontrivia("1_000 0xff_ff");
    match &toks[0] {
        TokenKind::Numeric(s) => assert_eq!(s, "1_000"),
        other => panic!("expected Numeric, got {other:?}"),
    }
    assert!(matches!(&toks[1], TokenKind::Numeric(_)));
}

#[test]
fn numeric_identifier_and_optional_chain_lookahead_boundaries() {
    let kinds = nontrivia("3in");
    assert!(matches!(kinds.first(), Some(TokenKind::Unknown('i'))));

    let kinds = nontrivia("true ?.30 : false");
    assert!(matches!(
        kinds.get(1),
        Some(TokenKind::Punctuator(js_syntax::Punctuator::QuestionMark))
    ));
    assert!(matches!(kinds.get(2), Some(TokenKind::Numeric(raw)) if raw == ".30"));
}
