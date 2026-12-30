//! Literal AST nodes.

use crate::{Span, Utf16String};

/// A literal expression.
#[derive(Clone, Debug)]
pub enum Lit {
    Null(Span),
    Boolean(Span, bool),
    /// A numeric literal. `raw` keeps the original source text so semantic
    /// checks (e.g. legacy-octal detection in strict mode) don't lose
    /// information to the `f64` conversion.
    Number(Span, f64, String),
    /// A bigint, stored as decimal-digit text to preserve full precision.
    BigInt(Span, String),
    /// A string value, whether its source contained a legacy octal/non-octal
    /// decimal escape, and whether it contained any escape or line
    /// continuation. The latter is needed because an escaped string remains in
    /// a Directive Prologue but cannot itself be a Use Strict Directive.
    String(Span, Utf16String, bool, bool),
    /// A regex literal: `pattern` + `flags`.
    Regex {
        span: Span,
        pattern: Utf16String,
        flags: String,
    },
    /// A template literal with no interpolation: `` `cooked` ``.
    TemplateString {
        span: Span,
        cooked: Option<Utf16String>,
        raw: Utf16String,
    },
}

impl Lit {
    pub fn span(&self) -> Span {
        match self {
            Lit::Null(s)
            | Lit::Boolean(s, _)
            | Lit::Number(s, _, _)
            | Lit::BigInt(s, _)
            | Lit::String(s, _, _, _) => *s,
            Lit::Regex { span, .. } | Lit::TemplateString { span, .. } => *span,
        }
    }
}
