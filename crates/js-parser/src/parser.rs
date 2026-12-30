//! The parser entry point and main driver.
//!
//! Delegates statement parsing to [`crate::stmt`] and expression parsing to
//! [`crate::expr`]. The driver owns a [`ParseSess`] and a
//! [`ParserTokenStream`], and reports problems via [`js_diagnostics`].

use crate::sess::ParseSess;
use crate::stmt::StmtParser;
use crate::token_stream::ParserTokenStream;
use js_diagnostics::{DiagResult, DiagnosticPhase};
use js_syntax::ast::Program;
use js_syntax::ast::ProgramKind;
use js_syntax::source::SourceFile;
use js_syntax::Span;

/// The top-level parser. Borrows the [`ParseSess`] (its source text) for the
/// duration of the parse; the produced [`Program`] is fully owned.
pub struct Parser {
    tokens: ParserTokenStream,
}

impl Parser {
    pub fn new(sess: &ParseSess) -> Parser {
        Parser {
            tokens: ParserTokenStream::from_source(&sess.source),
        }
    }

    /// Parse the source assembled by CreateDynamicFunction. Neither half
    /// may supply tokens that close a construct opened in the other half.
    /// The synthetic display name is not a FunctionExpression binding.
    pub fn parse_dynamic_function(
        mut self,
        params_close: usize,
        source_end: usize,
    ) -> DiagResult<Program> {
        use js_syntax::ast::expr::{Expr, FunctionExpr};
        use js_syntax::ast::stmt::Stmt;
        use js_syntax::ast::ProgramItem;
        use js_syntax::{Keyword, Punctuator};

        let tokens = &mut self.tokens;
        let start = tokens.span().start;
        let invalid = |span| {
            vec![js_diagnostics::Diagnostic::error(
                span,
                "invalid dynamic function parameters or body",
            )]
        };
        let is_async = tokens.eat_keyword(Keyword::Async);
        if !tokens.eat_keyword(Keyword::Function) {
            return Err(invalid(tokens.span()));
        }
        let is_generator = tokens.eat_punctuator(Punctuator::Mul);
        if !tokens.is_unescaped_ident_at(0, "anonymous") {
            return Err(invalid(tokens.span()));
        }
        tokens.bump();
        tokens.enter_fn(is_async, is_generator);
        let params = crate::expr::parse_params(tokens)?;
        if tokens.previous_span().start.to_usize() != params_close {
            return Err(invalid(tokens.previous_span()));
        }
        let (body, close) = crate::expr::parse_block(tokens)?;
        if close.end.to_usize() != source_end {
            return Err(invalid(close));
        }
        let span = Span::new(start, close.end);
        let expr = Expr::Function(Box::new(FunctionExpr {
            span,
            name: None,
            params,
            body,
            is_async,
            is_generator,
        }));
        Ok(Program::new(
            span,
            ProgramKind::Script,
            vec![ProgramItem::Stmt(Stmt::Expr { span, expr: Box::new(expr) })],
        ))
    }

    /// Parse a full program (script or module).
    pub fn parse(self, kind: ProgramKind) -> DiagResult<Program> {
        let program = self.parse_syntax(kind)?;

        // Semantic early errors (strict-mode + spec constraints) — only worth
        // running once the syntactic parse succeeded cleanly.
        let mut early = crate::early_errors::check(&program);
        for diagnostic in &mut early {
            diagnostic.classify(DiagnosticPhase::EarlyError, "JS-EARLY");
        }
        if !early.is_empty() {
            return Err(early);
        }
        Ok(program)
    }

    /// Parse grammar productions without applying a top-level early-error
    /// context. Runtime eval uses this and supplies the caller's context after
    /// parsing.
    pub fn parse_syntax(mut self, kind: ProgramKind) -> DiagResult<Program> {
        if matches!(kind, ProgramKind::Module) {
            self.tokens.set_module();
            // HTML-like comments (`<!--` / line-start `-->`) are Script-only
            // Annex B syntax (B.1.3); module goals reject them.
            if let Some(span) = self.tokens.html_comment_spans().first().copied() {
                return Err(vec![js_diagnostics::Diagnostic::error(
                    span,
                    "HTML-like comments are not allowed in module code",
                )]);
            }
        }
        let start = self.tokens.span();
        let mut stmt = StmtParser::new(&mut self.tokens);
        let mut body = Vec::new();
        let mut errors = Vec::new();

        while !stmt.is_eof() {
            match stmt.parse_program_item() {
                Ok(item) => body.push(item),
                Err(mut diags) => {
                    for diagnostic in &mut diags {
                        diagnostic.classify(DiagnosticPhase::Parse, "JS-PARSE");
                    }
                    errors.extend(diags);
                    // Error recovery: advance past the failed statement so the
                    // loop always makes progress (otherwise a single bad token
                    // would spin forever).
                    stmt.recover_to_statement_boundary();
                }
            }
        }

        let end = stmt.span();
        if !errors.is_empty() {
            return Err(errors);
        }
        Ok(Program::new(Span::new(start.start, end.end), kind, body))
    }
}

/// Check a REPL buffer without compiling, executing, or retaining partial
/// source snapshots. Only a failure at EOF or inside an open multiline token
/// warrants another line. Earlier syntax errors should be reported immediately.
pub fn script_needs_more_input(src: &str) -> bool {
    let tokens = ParserTokenStream::new(src);
    let unfinished = tokens.unfinished_token();
    let parser = Parser { tokens };
    match parser.parse_syntax(ProgramKind::Script) {
        Ok(_) => false,
        Err(errors) => errors.first().is_some_and(|error| {
            error.span.start.to_usize() == src.len() || Some(error.span) == unfinished
        }),
    }
}

/// Parse `src` as a classic script.
pub fn parse(src: &str) -> DiagResult<Program> {
    parse_named("script", src, ProgramKind::Script)
}

/// Parse `src` as a script.
pub fn parse_script(src: &str) -> DiagResult<Program> {
    parse_named("script", src, ProgramKind::Script)
}

/// Parse `src` as a module.
pub fn parse_module(src: &str) -> DiagResult<Program> {
    parse_named("module", src, ProgramKind::Module)
}

/// Parse direct eval code using the syntax context inherited from its caller.
pub fn parse_eval(src: &str, context: &crate::early_errors::EvalContext) -> DiagResult<Program> {
    let source = SourceFile::new("eval", std::sync::Arc::from(src));
    let sess = ParseSess::new(source);
    let program = Parser::new(&sess).parse_syntax(ProgramKind::Script)?;
    let mut errors = crate::early_errors::check_eval(&program, context);
    for diagnostic in &mut errors {
        diagnostic.classify(DiagnosticPhase::EarlyError, "JS-EARLY");
    }
    if errors.is_empty() {
        Ok(program)
    } else {
        Err(errors)
    }
}

fn parse_named(name: &str, src: &str, kind: ProgramKind) -> DiagResult<Program> {
    let source = SourceFile::new(name, std::sync::Arc::from(src));
    let sess = ParseSess::new(source);
    Parser::new(&sess).parse(kind)
}
