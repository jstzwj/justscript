//! The JustScript parser: source text → [`js_syntax::ast::Program`].
//!
//! A hand-written recursive-descent parser for statements, paired with a
//! Pratt (precedence-climbing) loop for expressions. Diagnostics are reported
//! through [`js_diagnostics::DiagResult`]; the parser keeps going after a
//! non-fatal error to surface as many problems as possible in one run.

pub mod class;
pub mod early_errors;
pub mod expr;
pub mod module_item;
pub mod parser;
mod pattern;
mod regexp;
pub use regexp::{capture_count as regexp_capture_count, legacy_regexp_digit, RegExpProperty};
pub mod sess;
mod static_semantics;
pub mod stmt;
pub mod token_stream;

pub use parser::{parse, parse_eval, parse_module, parse_script, script_needs_more_input, Parser};
pub use sess::ParseSess;
pub use token_stream::ParserTokenStream;
