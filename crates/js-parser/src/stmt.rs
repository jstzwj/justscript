//! Statement parsing.
//!
//! Statement-level grammar is driven by [`parse_statement`] / dispatch on the
//! current keyword. Expression statements fall through to [`crate::expr`].

use crate::expr;
use crate::token_stream::ParserTokenStream;
use js_diagnostics::Diagnostic;
use js_syntax::ast::expr::{Expr, ImportPhase};
use js_syntax::ast::lit::Lit;
use js_syntax::ast::pat::Pat;
use js_syntax::ast::stmt::{
    CatchClause, Decl, ExportItem, ExportSpec, ForInit, ForTarget, ImportAttribute, ImportItem,
    ImportSpec, ModuleExportName, ModuleRequest, Stmt, SwitchCase, TryBlock, VarDeclarator,
    VarKind,
};
use js_syntax::ast::{FunctionDecl, ProgramItem};
use js_syntax::keyword::Keyword;
use js_syntax::punctuator::Punctuator;
use js_syntax::source::Span;
use js_syntax::token::TokenKind;

/// Parse one statement.
pub fn parse_statement(tokens: &mut ParserTokenStream) -> Result<Stmt, Vec<Diagnostic>> {
    parse_statement_inner(tokens, false)
}

/// Parse a StatementListItem, where declarations are grammar alternatives in
/// addition to ordinary statements. This distinction matters for `let` plus a
/// line terminator: a block item continues as a declaration, while an unbraced
/// statement body may parse `let` as an expression and insert a semicolon.
pub(crate) fn parse_statement_list_item(
    tokens: &mut ParserTokenStream,
) -> Result<Stmt, Vec<Diagnostic>> {
    parse_statement_inner(tokens, true)
}

fn parse_statement_inner(
    tokens: &mut ParserTokenStream,
    in_statement_list: bool,
) -> Result<Stmt, Vec<Diagnostic>> {
    let span = tokens.span();

    if matches!(tokens.peek_kind(), TokenKind::Keyword(Keyword::Let))
        && tokens.preceded_by_newline_at(1)
        && matches!(
            tokens.peek2().kind,
            TokenKind::Punctuator(Punctuator::LBracket)
        )
    {
        return Err(vec![Diagnostic::error(
            span,
            "an expression statement may not begin with the token sequence `let [`",
        )]);
    }

    // Block statement.
    if matches!(
        tokens.peek_kind(),
        TokenKind::Punctuator(Punctuator::LBrace)
    ) {
        let (body, close) = expr::parse_block(tokens)?;
        let span = Span::new(span.start, close.end);
        return Ok(Stmt::Block {
            span,
            body,
            synthetic_if_clause: false,
        });
    }

    // Empty statement `;`.
    if tokens.eat_punctuator(Punctuator::Semicolon) {
        return Ok(Stmt::Empty(span));
    }

    // Labeled statement: `ident : stmt`. Detected at the top level (NOT inside
    // the keyword block below) because a label is an Identifier, not a keyword.
    // The `peek2 == ':'` guard avoids misreading e.g. object-literal keys.
    if kw_ppeks_colon(tokens) {
        // The label may be an `Ident` or a contextual keyword; extract its
        // spelling either way.
        let label = match tokens.bump().kind {
            TokenKind::Ident(n) => n,
            TokenKind::Keyword(k) => k.as_str().to_string(),
            _ => unreachable!(),
        };
        tokens.bump(); // `:`
        let body = Box::new(parse_statement(tokens)?);
        let end = body.span();
        return Ok(Stmt::Labeled {
            span: Span::new(span.start, end.end),
            label,
            body,
        });
    }

    // `using` / `await using` lexical declarations (explicit resource
    // management). `using` is a contextual keyword — see `using_decl_kind`.
    if let Some(kind) = using_decl_kind(tokens) {
        let decl = parse_using_decl(tokens, span, kind)?;
        return Ok(Stmt::Decl(Box::new(decl)));
    }

    // Decorated class declaration: `@dec class C {}` (stage-3 decorators).
    if matches!(tokens.peek_kind(), TokenKind::Punctuator(Punctuator::At)) {
        let decorators = crate::class::parse_decorator_list(tokens)?;
        if !matches!(tokens.peek_kind(), TokenKind::Keyword(Keyword::Class)) {
            return Err(vec![Diagnostic::error(
                tokens.span(),
                "a decorator may only precede a class declaration",
            )]);
        }
        tokens.bump(); // `class`
        return Ok(Stmt::Decl(Box::new(Decl::Class(Box::new(
            crate::class::parse_class_decl(tokens, span, decorators)?,
        )))));
    }

    // Keyword-led statements.
    if let TokenKind::Keyword(kw) = tokens.peek_kind().clone() {
        // `async function` declaration: hoisted like a function declaration.
        if matches!(kw, Keyword::Async) && async_function_ahead(tokens) {
            tokens.bump(); // `async`
            tokens.bump(); // `function`
            let decl = parse_function_decl(tokens, span, true, false)?;
            return Ok(Stmt::Decl(Box::new(decl)));
        }
        // Only consume the keyword for actual statement-leading keywords.
        // `let` is a statement keyword only when it introduces a lexical
        // declaration; otherwise (`let;`, `let = 1;`, `let.x;`) it is a plain
        // identifier reference and an expression statement.
        if !is_statement_keyword(kw)
            || (kw == Keyword::Let && !let_is_declaration_ahead(tokens, in_statement_list))
        {
            return parse_expr_statement(tokens, span);
        }
        tokens.bump();
        let stmt = match kw {
            Keyword::Var => Stmt::Decl(Box::new(parse_var(tokens, span, VarKind::Var)?)),
            Keyword::Let => Stmt::Decl(Box::new(parse_var(tokens, span, VarKind::Let)?)),
            Keyword::Const => Stmt::Decl(Box::new(parse_var(tokens, span, VarKind::Const)?)),
            Keyword::Return => parse_return(tokens, span)?,
            Keyword::Function => {
                Stmt::Decl(Box::new(parse_function_decl(tokens, span, false, false)?))
            }
            Keyword::Class => Stmt::Decl(Box::new(Decl::Class(Box::new(
                crate::class::parse_class_decl(tokens, span, Vec::new())?,
            )))),
            Keyword::If => parse_if(tokens, span)?,
            Keyword::While => parse_while(tokens, span)?,
            Keyword::Do => parse_do_while(tokens, span)?,
            Keyword::For => parse_for(tokens, span)?,
            Keyword::Switch => parse_switch(tokens, span)?,
            Keyword::Try => parse_try(tokens, span)?,
            Keyword::Throw => parse_throw(tokens, span)?,
            Keyword::Break => {
                let label = optional_label(tokens);
                expr::consume_asi(tokens)?;
                Stmt::Break { span, label }
            }
            Keyword::Continue => {
                let label = optional_label(tokens);
                expr::consume_asi(tokens)?;
                Stmt::Continue { span, label }
            }
            Keyword::Debugger => {
                expr::consume_asi(tokens)?;
                Stmt::Debugger(span)
            }
            Keyword::With => parse_with(tokens, span)?,
            _ => {
                // Not a statement keyword — treat the keyword as the start of
                // an expression statement (e.g. `this`/`true`/...).
                return parse_expr_statement_with_prefix_keyword(tokens, kw, span);
            }
        };
        return Ok(stmt);
    }

    // Expression statement.
    parse_expr_statement(tokens, span)
}

/// Whether `kw` introduces a statement (and thus should be consumed by the
/// statement dispatcher). Anything else (`new`, `typeof`, `delete`, `this`,
/// `super`, literals, `await`, `yield`, ...) starts an expression statement.
fn is_statement_keyword(kw: Keyword) -> bool {
    matches!(
        kw,
        Keyword::Var
            | Keyword::Let
            | Keyword::Const
            | Keyword::Return
            | Keyword::Function
            | Keyword::Class
            | Keyword::If
            | Keyword::While
            | Keyword::Do
            | Keyword::For
            | Keyword::Switch
            | Keyword::Try
            | Keyword::Throw
            | Keyword::Break
            | Keyword::Continue
            | Keyword::Debugger
            | Keyword::With
    )
}

/// `async function` and `async function*` start with two literal grammar
/// terminals separated by no LineTerminator. Cooked keyword values are not
/// enough here: `\u0061sync` remains an IdentifierName, not the `async`
/// terminal.
pub(crate) fn async_function_ahead(tokens: &ParserTokenStream) -> bool {
    tokens.is_unescaped_keyword_at(0, Keyword::Async)
        && tokens.is_unescaped_keyword_at(1, Keyword::Function)
        && !tokens.preceded_by_newline_at(1)
}

/// True when the current token is a label identifier immediately followed by
/// `:`. A label may be an `Ident` or a contextual keyword usable as a binding
/// (`await`/`yield`/`let`/`static`/`async`/`of`/…), per `LabelIdentifier`.
fn kw_ppeks_colon(tokens: &ParserTokenStream) -> bool {
    // `[no LineTerminator here]` between the label and `:`.
    if tokens.preceded_by_newline_at(1) {
        return false;
    }
    if !matches!(tokens.peek_kind(), TokenKind::Ident(_))
        && expr::peek_binding_name(tokens).is_none()
    {
        return false;
    }
    matches!(
        tokens.peek2().kind,
        TokenKind::Punctuator(Punctuator::Colon)
    )
}

/// Whether the current position starts a `using` / `await using` lexical
/// declaration (explicit resource management). `using` is a contextual
/// keyword: it introduces a declaration only when followed by a binding
/// pattern (`x`, `[`, `{`), not when used as a plain identifier
/// (`using = 1`, `using.x`, `using(...)`).
pub(crate) fn using_decl_kind(tokens: &ParserTokenStream) -> Option<VarKind> {
    fn binding_identifier_start(tokens: &ParserTokenStream, offset: usize) -> bool {
        match &tokens.peek_at(offset).kind {
            TokenKind::Ident(_) => true,
            TokenKind::Keyword(keyword) => {
                expr::keyword_binding_name(*keyword, tokens.current_ctx()).is_some()
            }
            _ => false,
        }
    }
    // `await using x = …` (valid only in async; legality is checked later).
    // `[no LineTerminator here]` between `await`/`using` and the binding.
    if matches!(tokens.peek_kind(), TokenKind::Keyword(Keyword::Await))
        && !tokens.preceded_by_newline_at(1)
        && matches!(tokens.peek2().kind, TokenKind::Ident(ref n) if n == "using")
        && !tokens.preceded_by_newline_at(2)
        && binding_identifier_start(tokens, 2)
    {
        return Some(VarKind::AwaitUsing);
    }
    // `using x = …` / `using { x } = …` / `using [x] = …`. A line terminator
    // between `using` and the binding makes `using` a plain identifier.
    if let TokenKind::Ident(ref n) = tokens.peek_kind() {
        if n == "using" && !tokens.preceded_by_newline_at(1) && binding_identifier_start(tokens, 1)
        {
            return Some(VarKind::Using);
        }
    }
    None
}

/// Whether `let` (the current token) introduces a `let` lexical declaration
/// rather than being a plain identifier reference (sloppy mode). Per the spec
/// `let` is a declaration when followed by a binding: `{`/`[` (destructuring)
/// or an identifier-name binding. Otherwise (`let in`, `let =`, `let .`, …)
/// it is an identifier.
pub(crate) fn let_is_declaration_ahead(tokens: &ParserTokenStream, allow_binding_after_newline: bool) -> bool {
    if !tokens.is_unescaped_keyword_at(0, Keyword::Let) {
        return false;
    }
    let newline = tokens.preceded_by_newline_at(1);
    match &tokens.peek2().kind {
        // `let\n{}` may remain an expression statement followed by a block.
        // The `let [` lookahead restriction applies even across a line break.
        TokenKind::Punctuator(Punctuator::LBrace) => !newline,
        TokenKind::Punctuator(Punctuator::LBracket) => true,
        TokenKind::Ident(_) => allow_binding_after_newline || !newline,
        // `let <contextual-keyword binding>` — e.g. `let async = …`,
        // `let await = …`. `await` and `yield` still have the syntactic shape
        // of BindingIdentifier when their grammar parameter is set; contextual
        // early errors reject them later. They must therefore participate in
        // declaration lookahead even when they are illegal in this context.
        TokenKind::Keyword(Keyword::Await | Keyword::Yield) => {
            allow_binding_after_newline || !newline
        }
        TokenKind::Keyword(k) => {
            (allow_binding_after_newline || !newline)
                && expr::keyword_binding_name(*k, tokens.current_ctx()).is_some()
        }
        _ => false,
    }
}

/// Parse a `using`/`await using` declaration, consuming the leading keywords.
pub(crate) fn parse_using_decl(
    tokens: &mut ParserTokenStream,
    start: Span,
    kind: VarKind,
) -> Result<Decl, Vec<Diagnostic>> {
    if matches!(kind, VarKind::AwaitUsing) {
        tokens.bump(); // `await`
    }
    tokens.bump(); // `using`
    parse_var(tokens, start, kind)
}

/// Parse a top-level [`ProgramItem`].

fn parse_expr_statement(
    tokens: &mut ParserTokenStream,
    span: Span,
) -> Result<Stmt, Vec<Diagnostic>> {
    let e = expr::parse_expression(tokens)?;
    expr::consume_asi(tokens)?;
    let end = tokens.span();
    let span = Span::new(span.start, end.start);
    Ok(Stmt::Expr {
        span,
        expr: Box::new(e),
    })
}

/// An expression statement that begins with a keyword the lexer tagged (e.g.
/// `true`, `this`). We reconstruct an identifier-like primary where possible.
fn parse_expr_statement_with_prefix_keyword(
    tokens: &mut ParserTokenStream,
    kw: Keyword,
    span: Span,
) -> Result<Stmt, Vec<Diagnostic>> {
    let primary = match kw {
        Keyword::This => Expr::This(span),
        Keyword::True => Expr::Lit(Lit::Boolean(span, true)),
        Keyword::False => Expr::Lit(Lit::Boolean(span, false)),
        Keyword::Null => Expr::Lit(Lit::Null(span)),
        _ => {
            return Err(vec![Diagnostic::error(
                span,
                format!("unexpected keyword {:?}", kw),
            )]);
        }
    };
    expr::consume_asi(tokens)?;
    let end = tokens.span();
    Ok(Stmt::Expr {
        span: Span::new(span.start, end.start),
        expr: Box::new(primary),
    })
}

pub(crate) fn parse_var(
    tokens: &mut ParserTokenStream,
    start: Span,
    kind: VarKind,
) -> Result<Decl, Vec<Diagnostic>> {
    let mut declarations = Vec::new();
    loop {
        let name = crate::pattern::parse_binding_target(tokens)?;
        if matches!(kind, VarKind::Using | VarKind::AwaitUsing)
            && !matches!(name, Pat::Ident { .. })
        {
            return Err(vec![Diagnostic::error(
                name.span(),
                "using declarations require a binding identifier",
            )]);
        }
        let name_span = name.span();
        let init = if tokens.eat_punctuator(Punctuator::Assign) {
            Some(expr::parse_assignment(tokens)?)
        } else {
            None
        };
        let decl_span = Span::new(name_span.start, tokens.span().start);
        declarations.push(VarDeclarator {
            span: decl_span,
            name,
            init,
        });
        if !tokens.eat_punctuator(Punctuator::Comma) {
            break;
        }
    }
    expr::consume_asi(tokens)?;
    let end = tokens.span();
    Ok(Decl::Var {
        span: Span::new(start.start, end.start),
        kind,
        declarations,
    })
}

fn parse_return(tokens: &mut ParserTokenStream, start: Span) -> Result<Stmt, Vec<Diagnostic>> {
    if !tokens.in_function() {
        return Err(vec![Diagnostic::error(
            start,
            "a return statement is only allowed inside a function body",
        )]);
    }
    // Restricted production: `return [no LineTerminator here] Expression? ;`.
    let arg = if matches!(
        tokens.peek_kind(),
        TokenKind::Punctuator(Punctuator::Semicolon)
            | TokenKind::Punctuator(Punctuator::RBrace)
            | TokenKind::Eof
    ) || tokens.preceded_by_newline()
    {
        None
    } else {
        Some(Box::new(expr::parse_expression(tokens)?))
    };
    expr::consume_asi(tokens)?;
    let end = tokens.span();
    Ok(Stmt::Return {
        span: Span::new(start.start, end.start),
        arg,
    })
}

fn parse_throw(tokens: &mut ParserTokenStream, start: Span) -> Result<Stmt, Vec<Diagnostic>> {
    // Unlike `return`, `throw` has no operand-less production. A line
    // terminator before its required Expression is therefore always a syntax
    // error; ASI cannot turn it into a valid `throw;` statement.
    if tokens.preceded_by_newline() {
        return Err(vec![Diagnostic::error(
            start,
            "a line terminator is not allowed after `throw`",
        )]);
    }
    let arg = expr::parse_expression(tokens)?;
    expr::consume_asi(tokens)?;
    Ok(Stmt::Throw {
        span: Span::new(start.start, arg.span().end),
        arg: Box::new(arg),
    })
}

pub(crate) fn parse_function_decl(
    tokens: &mut ParserTokenStream,
    start: Span,
    is_async: bool,
    allow_anonymous: bool,
) -> Result<Decl, Vec<Diagnostic>> {
    let is_generator = tokens.eat_punctuator(Punctuator::Mul);
    let name = match expr::binding_identifier(tokens) {
        Some(n) => Some(n),
        None if !allow_anonymous => {
            return Err(vec![Diagnostic::error(
                tokens.span(),
                format!("expected function name, found {:?}", tokens.peek_kind()),
            )]);
        }
        None => None,
    };
    // Params + body are parsed in this function's async/generator context.
    tokens.enter_fn(is_async, is_generator);
    let result = (|| {
        let params = expr::parse_params(tokens)?;
        let (body, close) = expr::parse_block(tokens)?;
        Ok(Decl::Function(Box::new(FunctionDecl {
            span: Span::new(start.start, close.end),
            name,
            params,
            body,
            is_async,
            is_generator,
        })))
    })();
    tokens.pop_ctx();
    result
}

/// Annex B (B.3.3) `IfStatement` augmentation: in sloppy code a plain
/// `function` declaration may BE the body of an `if`/`else` clause. The form
/// is normalized here into an implicit block wrapping the declaration, so the
/// block-level-function semantics (block-scoped binding + conditional `var`
/// hoisting) apply exactly as for `{ function f() {} }`. Strict-mode rejection
/// is preserved by the early-error checker via `synthetic_if_clause`.
/// Async/generator declarations are NOT part of the Annex B production and
/// keep the ordinary unbraced-body error.
fn normalize_if_clause(stmt: Stmt) -> Stmt {
    if let Stmt::Decl(decl) = &stmt {
        if let Decl::Function(f) = decl.as_ref() {
            if !f.is_async && !f.is_generator {
                return Stmt::Block {
                    span: f.span,
                    body: vec![stmt],
                    synthetic_if_clause: true,
                };
            }
        }
    }
    stmt
}

fn parse_if(tokens: &mut ParserTokenStream, start: Span) -> Result<Stmt, Vec<Diagnostic>> {
    let _ = expr::expect_punctuator(tokens, Punctuator::LParen)?;
    let test = expr::parse_expression(tokens)?;
    let _ = expr::expect_punctuator(tokens, Punctuator::RParen)?;
    let cons = Box::new(normalize_if_clause(parse_statement(tokens)?));
    let alt = if matches!(tokens.peek_kind(), TokenKind::Keyword(Keyword::Else)) {
        tokens.bump();
        Some(Box::new(normalize_if_clause(parse_statement(tokens)?)))
    } else {
        None
    };
    let end = tokens.span();
    Ok(Stmt::If {
        span: Span::new(start.start, end.start),
        test: Box::new(test),
        cons,
        alt,
    })
}

fn parse_while(tokens: &mut ParserTokenStream, start: Span) -> Result<Stmt, Vec<Diagnostic>> {
    let _ = expr::expect_punctuator(tokens, Punctuator::LParen)?;
    let test = expr::parse_expression(tokens)?;
    let _ = expr::expect_punctuator(tokens, Punctuator::RParen)?;
    let body = Box::new(parse_statement(tokens)?);
    let end = tokens.span();
    Ok(Stmt::While {
        span: Span::new(start.start, end.start),
        test: Box::new(test),
        body,
    })
}

fn parse_do_while(tokens: &mut ParserTokenStream, start: Span) -> Result<Stmt, Vec<Diagnostic>> {
    let body = Box::new(parse_statement(tokens)?);
    // `while` is required.
    let _ = match tokens.peek_kind() {
        TokenKind::Keyword(Keyword::While) => tokens.bump(),
        other => {
            return Err(vec![Diagnostic::error(
                tokens.span(),
                format!("expected `while`, found {:?}", other),
            )]);
        }
    };
    let _ = expr::expect_punctuator(tokens, Punctuator::LParen)?;
    let test = expr::parse_expression(tokens)?;
    let _ = expr::expect_punctuator(tokens, Punctuator::RParen)?;
    // Optional trailing `;` (ASI also applies).
    let _ = tokens.eat_punctuator(Punctuator::Semicolon);
    let end = tokens.span();
    Ok(Stmt::DoWhile {
        span: Span::new(start.start, end.start),
        body,
        test: Box::new(test),
    })
}

/// `for (` — C-style, for-in, or for-of.
fn parse_for(tokens: &mut ParserTokenStream, start: Span) -> Result<Stmt, Vec<Diagnostic>> {
    // Modules and async function bodies set the Await grammar parameter.
    // A direct eval parses a new Script and does not inherit this flag.
    let for_await = if matches!(tokens.peek_kind(), TokenKind::Keyword(Keyword::Await)) {
        if !tokens.current_ctx().is_async || tokens.current_token_contains_escape() {
            return Err(vec![Diagnostic::error(
                tokens.span(),
                "expected an unescaped `await` in an async function or module",
            )]);
        }
        tokens.bump();
        true
    } else {
        false
    };

    let _ = expr::expect_punctuator(tokens, Punctuator::LParen)?;

    // Parse the init/left-hand side.
    let init_decl_kind = match tokens.peek_kind() {
        TokenKind::Keyword(Keyword::Var) => Some(VarKind::Var),
        // `let` is a declaration only when a binding pattern follows
        // (`let {`, `let [`, `let ident`); otherwise `let` is a plain
        // identifier reference (sloppy mode: `for (let in obj)`, `for (let = 1;;)`).
        TokenKind::Keyword(Keyword::Let) if let_is_declaration_ahead(tokens, true) => {
            Some(VarKind::Let)
        }
        TokenKind::Keyword(Keyword::Const) => Some(VarKind::Const),
        _ => {
            let kind = using_decl_kind(tokens);
            // ForIn/Of head disambiguation (Explicit Resource Management, PR
            // #166): `for (using of X)` is the legacy for-of form whose loop
            // variable is an identifier named `using` — the `of` terminal may
            // not double as a `using` declaration's binding (`[lookahead ≠ of]`).
            // Two refinements keep the rest of the grammar intact:
            //   * `await using of …` stays a declaration — `await using` is an
            //     unambiguous keyword pair, so `of` is its binding name.
            //   * `for (using of = … ;)`, `for (using of, …;;)` and
            //     `for (using of;;)` are C-style declarations of a binding named
            //     `of` (the token after `of` is `=`/`,`/`;`), NOT for-of.
            // So only a bare `using` immediately followed by `of` followed by
            // an expression start is parsed as the identifier for-of.
            let is_using_of_for_of = matches!(kind, Some(VarKind::Using))
                && matches!(tokens.peek_at(1).kind, TokenKind::Keyword(Keyword::Of))
                && !matches!(
                    tokens.peek_at(2).kind,
                    TokenKind::Punctuator(
                        Punctuator::Assign | Punctuator::Comma | Punctuator::Semicolon
                    )
                );
            if is_using_of_for_of {
                None
            } else {
                kind
            }
        }
    };

    if let Some(kind) = init_decl_kind {
        // `using`/`await using` carry a leading contextual keyword to consume.
        if matches!(kind, VarKind::Using | VarKind::AwaitUsing) {
            if matches!(kind, VarKind::AwaitUsing) {
                tokens.bump(); // `await`
            }
            tokens.bump(); // `using`
        } else {
            tokens.bump();
        }
        // A binding *target* (no default) — the `= init` belongs to the
        // declarator, not the pattern. (`parse_binding_pattern` would wrongly
        // swallow `= 0` as a default and leave the binding uninitialized.)
        let mut pat = crate::pattern::parse_binding_target(tokens)?;
        // `= AssignmentExpression` — parsed once here because BOTH forms use
        // it: the C-style declarator init, and the Annex B (B.3.7) sloppy
        // `for (var a = 0 in obj)` initializer. The next terminal (`in`/`of`/
        // `;`/`,`) decides which production this is.
        let mut head_init = if tokens.eat_punctuator(Punctuator::Assign) {
            Some(expr::parse_assignment_no_in(tokens)?)
        } else {
            None
        };
        // for-in / for-of: `pat of expr` / `pat in expr`.
        if matches!(tokens.peek_kind(), TokenKind::Keyword(Keyword::Of)) {
            if tokens.current_token_contains_escape() {
                return Err(vec![Diagnostic::error(
                    tokens.span(),
                    "the `of` terminal may not contain an escape sequence",
                )]);
            }
            tokens.bump();
            if head_init.is_some() {
                return Err(vec![Diagnostic::error(
                    pat.span(),
                    "a for-of head may not declare an initializer",
                )]);
            }
            let right = Box::new(expr::parse_assignment(tokens)?);
            let _ = expr::expect_punctuator(tokens, Punctuator::RParen)?;
            let body = Box::new(parse_statement(tokens)?);
            let end = tokens.span();
            return Ok(Stmt::ForOf {
                span: Span::new(start.start, end.start),
                left: ForTarget::Var(Box::new(make_var_decl(kind, pat, None))),
                right,
                body,
                is_async: for_await,
            });
        }
        // `for await` permits only a `for...of` body.
        if for_await {
            return Err(vec![Diagnostic::error(
                tokens.span(),
                "`for await` requires a `for...of` body",
            )]);
        }
        if matches!(tokens.peek_kind(), TokenKind::Keyword(Keyword::In)) {
            tokens.bump();
            // Annex B (B.3.7): a for-in head initializer is legal only for a
            // sloppy-mode simple `var` binding (`for (var a = 0 in obj)`).
            // Destructuring or `let`/`const` initializers are errors in every
            // mode; strict-mode rejection happens in the early-error checker.
            if let Some(init) = head_init.take() {
                if kind != VarKind::Var || !matches!(pat, Pat::Ident { .. }) {
                    return Err(vec![Diagnostic::error(
                        pat.span(),
                        "a for-in head initializer is only valid for a simple `var` binding",
                    )]);
                }
                let decl = make_var_decl(kind, pat, Some(init));
                let right = Box::new(expr::parse_expression(tokens)?);
                let _ = expr::expect_punctuator(tokens, Punctuator::RParen)?;
                let body = Box::new(parse_statement(tokens)?);
                let end = tokens.span();
                return Ok(Stmt::ForIn {
                    span: Span::new(start.start, end.start),
                    left: ForTarget::Var(Box::new(decl)),
                    right,
                    body,
                });
            }
            // `for (x in Expression)` — the RHS is a full Expression[+In]
            // (commas / sequence allowed), not a single AssignmentExpression.
            let right = Box::new(expr::parse_expression(tokens)?);
            let _ = expr::expect_punctuator(tokens, Punctuator::RParen)?;
            let body = Box::new(parse_statement(tokens)?);
            let end = tokens.span();
            return Ok(Stmt::ForIn {
                span: Span::new(start.start, end.start),
                left: ForTarget::Var(Box::new(make_var_decl(kind, pat, None))),
                right,
                body,
            });
        }
        // C-style with a declaration init: `pat [= init] [, pat2 [= init2]]* ;`
        let mut declarators = Vec::new();
        loop {
            let pat_span = pat.span();
            let vinit = match head_init.take() {
                Some(init) => Some(init),
                None => {
                    if tokens.eat_punctuator(Punctuator::Assign) {
                        Some(expr::parse_assignment_no_in(tokens)?)
                    } else {
                        None
                    }
                }
            };
            let decl_span = Span::new(pat_span.start, tokens.span().start);
            declarators.push(VarDeclarator {
                span: decl_span,
                name: pat.clone(),
                init: vinit,
            });
            if !tokens.eat_punctuator(Punctuator::Comma) {
                break;
            }
            // Subsequent declarators reuse the full binding-target grammar.
            pat = crate::pattern::parse_binding_target(tokens)?;
        }
        let decl = Decl::Var {
            span: Span::new(start.start, tokens.span().start),
            kind,
            declarations: declarators,
        };
        return finish_c_for(tokens, start, Some(ForInit::Var(Box::new(decl))));
    }

    // No declaration: empty init (`;`), an expression init (C-style), or a
    // for-in/of with an expression LHS.
    if !for_await && matches!(
        tokens.peek_kind(),
        TokenKind::Punctuator(Punctuator::Semicolon)
    ) {
        return finish_c_for(tokens, start, None);
    }
    let lhs = expr::parse_expression_inner(tokens, false)?;
    if matches!(tokens.peek_kind(), TokenKind::Keyword(Keyword::Of)) {
        if !for_await
            && matches!(
            &lhs,
            Expr::Ident { span, name }
                if name == "async" && !tokens.token_span_contains_escape(*span)
            )
        {
            return Err(vec![Diagnostic::error(
                lhs.span(),
                "an unparenthesized `async` may not precede `of` in a for-of statement",
            )]);
        }
        if tokens.current_token_contains_escape() {
            return Err(vec![Diagnostic::error(
                tokens.span(),
                "the `of` terminal may not contain an escape sequence",
            )]);
        }
        tokens.bump();
        let right = Box::new(expr::parse_assignment(tokens)?);
        let _ = expr::expect_punctuator(tokens, Punctuator::RParen)?;
        let body = Box::new(parse_statement(tokens)?);
        let end = tokens.span();
        // Annex B web-compat: `for (f() of it)` — call target, ReferenceError
        // at runtime (see AssignTarget::Call).
        let left = if crate::pattern::expr_is_call_target(&lhs) {
            ForTarget::Call(Box::new(lhs))
        } else {
            ForTarget::Pat(
                crate::pattern::assignment_pattern_from_expr(&lhs).map_err(|error| vec![error])?,
            )
        };
        return Ok(Stmt::ForOf {
            span: Span::new(start.start, end.start),
            left,
            right,
            body,
            is_async: for_await,
        });
    }
    // `for await` permits only a `for...of` body.
    if for_await {
        return Err(vec![Diagnostic::error(
            tokens.span(),
            "`for await` requires a `for...of` body",
        )]);
    }
    if matches!(tokens.peek_kind(), TokenKind::Keyword(Keyword::In)) {
        tokens.bump();
        // for-in RHS is a full Expression[+In] (sequence / commas allowed).
        let right = Box::new(expr::parse_expression(tokens)?);
        let _ = expr::expect_punctuator(tokens, Punctuator::RParen)?;
        let body = Box::new(parse_statement(tokens)?);
        let end = tokens.span();
        // Annex B web-compat: `for (f() in obj)` — call target.
        let left = if crate::pattern::expr_is_call_target(&lhs) {
            ForTarget::Call(Box::new(lhs))
        } else {
            ForTarget::Pat(
                crate::pattern::assignment_pattern_from_expr(&lhs).map_err(|error| vec![error])?,
            )
        };
        return Ok(Stmt::ForIn {
            span: Span::new(start.start, end.start),
            left,
            right,
            body,
        });
    }
    finish_c_for(tokens, start, Some(ForInit::Expr(lhs)))
}

fn finish_c_for(
    tokens: &mut ParserTokenStream,
    start: Span,
    init: Option<ForInit>,
) -> Result<Stmt, Vec<Diagnostic>> {
    let _ = expr::expect_punctuator(tokens, Punctuator::Semicolon)?;
    let test = if matches!(
        tokens.peek_kind(),
        TokenKind::Punctuator(Punctuator::Semicolon)
    ) {
        None
    } else {
        Some(Box::new(expr::parse_expression(tokens)?))
    };
    let _ = expr::expect_punctuator(tokens, Punctuator::Semicolon)?;
    let update = if matches!(
        tokens.peek_kind(),
        TokenKind::Punctuator(Punctuator::RParen)
    ) {
        None
    } else {
        Some(Box::new(expr::parse_expression(tokens)?))
    };
    let _ = expr::expect_punctuator(tokens, Punctuator::RParen)?;
    let body = Box::new(parse_statement(tokens)?);
    let end = tokens.span();
    Ok(Stmt::For {
        span: Span::new(start.start, end.start),
        init,
        test,
        update,
        body,
    })
}

fn make_var_decl(kind: VarKind, name: Pat, init: Option<Expr>) -> Decl {
    let span = name.span();
    Decl::Var {
        span,
        kind,
        declarations: vec![VarDeclarator { span, name, init }],
    }
}

fn parse_switch(tokens: &mut ParserTokenStream, start: Span) -> Result<Stmt, Vec<Diagnostic>> {
    let _ = expr::expect_punctuator(tokens, Punctuator::LParen)?;
    let disc = expr::parse_expression(tokens)?;
    let _ = expr::expect_punctuator(tokens, Punctuator::RParen)?;
    let _ = expr::expect_punctuator(tokens, Punctuator::LBrace)?;
    let mut cases = Vec::new();
    while !matches!(
        tokens.peek_kind(),
        TokenKind::Punctuator(Punctuator::RBrace) | TokenKind::Eof
    ) {
        let case_span = tokens.span();
        let test = if tokens.eat_keyword(Keyword::Case) {
            Some(expr::parse_expression(tokens)?)
        } else if tokens.eat_keyword(Keyword::Default) {
            None
        } else {
            return Err(vec![Diagnostic::error(
                tokens.span(),
                "expected `case` or `default` in switch body",
            )]);
        };
        let _ = expr::expect_punctuator(tokens, Punctuator::Colon)?;
        let mut body = Vec::new();
        while !matches!(
            tokens.peek_kind(),
            TokenKind::Punctuator(Punctuator::RBrace)
                | TokenKind::Keyword(Keyword::Case)
                | TokenKind::Keyword(Keyword::Default)
                | TokenKind::Eof
        ) {
            match parse_statement_list_item(tokens) {
                Ok(s) => body.push(s),
                Err(e) => {
                    expr::recover_to_statement_boundary(tokens);
                    return Err(e);
                }
            }
        }
        cases.push(SwitchCase {
            span: case_span,
            test,
            body,
        });
    }
    let close = expr::expect_punctuator(tokens, Punctuator::RBrace)?;
    Ok(Stmt::Switch {
        span: Span::new(start.start, close.end),
        disc: Box::new(disc),
        cases,
    })
}

fn parse_try(tokens: &mut ParserTokenStream, start: Span) -> Result<Stmt, Vec<Diagnostic>> {
    let (block_body, close) = expr::parse_block(tokens)?;
    let block = TryBlock {
        span: Span::new(start.start, close.end),
        body: block_body,
    };
    let handler = if tokens.eat_keyword(Keyword::Catch) {
        let catch_start = close.end;
        let param = if tokens.eat_punctuator(Punctuator::LParen) {
            let p = crate::pattern::parse_binding_pattern(tokens)?;
            let _ = expr::expect_punctuator(tokens, Punctuator::RParen)?;
            Some(p)
        } else {
            None
        };
        let (body, cclose) = expr::parse_block(tokens)?;
        Some(Box::new(CatchClause {
            span: Span::new(catch_start, cclose.end),
            param,
            body,
        }))
    } else {
        None
    };
    let finalizer = if tokens.eat_keyword(Keyword::Finally) {
        let (body, _) = expr::parse_block(tokens)?;
        Some(body)
    } else {
        None
    };
    let end = tokens.span();
    if handler.is_none() && finalizer.is_none() {
        return Err(vec![Diagnostic::error(
            end,
            "expected `catch` or `finally` after `try`",
        )]);
    }
    Ok(Stmt::Try {
        span: Span::new(start.start, end.start),
        block: Box::new(block),
        handler,
        finalizer,
    })
}

fn parse_with(tokens: &mut ParserTokenStream, start: Span) -> Result<Stmt, Vec<Diagnostic>> {
    let _ = expr::expect_punctuator(tokens, Punctuator::LParen)?;
    let obj = expr::parse_expression(tokens)?;
    let _ = expr::expect_punctuator(tokens, Punctuator::RParen)?;
    let body = Box::new(parse_statement(tokens)?);
    let end = tokens.span();
    Ok(Stmt::With {
        span: Span::new(start.start, end.start),
        obj: Box::new(obj),
        body,
    })
}

fn optional_label(tokens: &mut ParserTokenStream) -> Option<String> {
    // Restricted production: `continue`/`break` may only take a label when no
    // line terminator separates them (`[no LineTerminator here]`). Otherwise ASI
    // inserts `;` first and the identifier begins the next statement.
    if tokens.preceded_by_newline() {
        return None;
    }
    if let TokenKind::Ident(n) = tokens.peek_kind().clone() {
        tokens.bump();
        Some(n)
    } else {
        None
    }
}

/// The statement-parsing handle used by the top-level driver.
pub struct StmtParser<'a> {
    tokens: &'a mut ParserTokenStream,
}

impl<'a> StmtParser<'a> {
    pub fn new(tokens: &'a mut ParserTokenStream) -> StmtParser<'a> {
        StmtParser { tokens }
    }

    pub fn is_eof(&mut self) -> bool {
        self.tokens.is_eof()
    }

    pub fn span(&self) -> Span {
        self.tokens.span()
    }

    pub fn parse_program_item(&mut self) -> Result<ProgramItem, Vec<Diagnostic>> {
        crate::module_item::parse_program_item(self.tokens)
    }

    pub fn recover_to_statement_boundary(&mut self) {
        if self.tokens.is_eof() {
            return;
        }
        expr::recover_to_statement_boundary(self.tokens);
    }
}
