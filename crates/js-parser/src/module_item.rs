//! 模块项解析：import/export 声明、ModuleRequest/WithClause、
//! ImportItem/ExportItem 与 import-attributes 合法性。阶段 5 从原 stmt.rs 机械搬出。

use crate::stmt::{
    async_function_ahead, let_is_declaration_ahead, parse_function_decl, parse_statement,
    parse_using_decl, parse_var, using_decl_kind,
};
use crate::expr;
use crate::token_stream::ParserTokenStream;
use js_diagnostics::Diagnostic;
use js_syntax::ast::expr::{Expr, ImportPhase};
use js_syntax::ast::lit::Lit;
use js_syntax::ast::pat::Pat;
use js_syntax::ast::stmt::{
    Decl, ExportItem, ExportSpec, ImportAttribute, ImportItem, ImportSpec,
    ModuleExportName, ModuleRequest, VarKind,
};
use js_syntax::ast::{FunctionDecl, ProgramItem};
use js_syntax::keyword::Keyword;
use js_syntax::punctuator::Punctuator;
use js_syntax::source::Span;
use js_syntax::token::TokenKind;
pub fn parse_program_item(tokens: &mut ParserTokenStream) -> Result<ProgramItem, Vec<Diagnostic>> {
    let span = tokens.span();
    // Decorated class declaration at the top level: `@dec class C {}`.
    if matches!(tokens.peek_kind(), TokenKind::Punctuator(Punctuator::At)) {
        let decorators = crate::class::parse_decorator_list(tokens)?;
        if !matches!(tokens.peek_kind(), TokenKind::Keyword(Keyword::Class)) {
            return Err(vec![Diagnostic::error(
                tokens.span(),
                "a decorator may only precede a class declaration",
            )]);
        }
        tokens.bump(); // `class`
        let c = crate::class::parse_class_decl(tokens, span, decorators)?;
        return Ok(ProgramItem::Decl(Decl::Class(Box::new(c))));
    }
    // `using`/`await using` at the top level of a module (or nested inside a
    // block within the program) introduce lexical bindings, so they must be
    // ProgramItem::Decl like `let`/`const`/`class` — otherwise the module
    // binder (`analyze_module`) never sees the binding, pre-initializes the
    // slot as an already-set `undefined`, and the later `InitLocal` fails with
    // "assignment to immutable binding". `using` is a contextual keyword
    // (lexed as an identifier), so this must be checked before the keyword
    // dispatch above.
    if let Some(kind) = using_decl_kind(tokens) {
        let decl = parse_using_decl(tokens, span, kind)?;
        return Ok(ProgramItem::Decl(decl));
    }
    // Hoisted declarations become ProgramItem::Decl; everything else is a Stmt.
    if let TokenKind::Keyword(kw) = tokens.peek_kind().clone() {
        match kw {
            Keyword::Function | Keyword::Class => {
                let span = tokens.span();
                tokens.bump();
                if kw == Keyword::Function {
                    let decl = parse_function_decl(tokens, span, false, false)?;
                    return Ok(ProgramItem::Decl(decl));
                }
                let c = crate::class::parse_class_decl(tokens, span, Vec::new())?;
                return Ok(ProgramItem::Decl(Decl::Class(Box::new(c))));
            }
            Keyword::Async if async_function_ahead(tokens) => {
                let span = tokens.span();
                tokens.bump(); // async
                tokens.bump(); // function
                let decl = parse_function_decl(tokens, span, true, false)?;
                return Ok(ProgramItem::Decl(decl));
            }
            Keyword::Var | Keyword::Let | Keyword::Const
                if !(kw == Keyword::Let && !let_is_declaration_ahead(tokens, true)) =>
            {
                let kind = match kw {
                    Keyword::Var => VarKind::Var,
                    Keyword::Let => VarKind::Let,
                    _ => VarKind::Const,
                };
                let span = tokens.span();
                tokens.bump();
                let decl = parse_var(tokens, span, kind)?;
                return Ok(ProgramItem::Decl(decl));
            }
            Keyword::Import => {
                // Could be a dynamic import expression — `import(...)`,
                // `import.meta`, `import.source(...)`, `import.defer(...)` — or
                // a static import declaration. Only the declaration is a
                // ProgramItem; the expressions fall through to statement
                // parsing. Distinguish by the token following `import`.
                let is_expr = match tokens.peek2().kind {
                    TokenKind::Punctuator(Punctuator::LParen) => true, // import(...)
                    TokenKind::Punctuator(Punctuator::Dot) => true, // import.meta / .source / .defer
                    _ => false,
                };
                if !is_expr {
                    let decl = parse_import(tokens, span)?;
                    return Ok(ProgramItem::Decl(decl));
                }
            }
            Keyword::Export => {
                let decl = parse_export(tokens, span)?;
                return Ok(ProgramItem::Decl(decl));
            }
            _ => {}
        }
    }
    let stmt = parse_statement(tokens)?;
    Ok(ProgramItem::Stmt(stmt))
}

/// An IdentifierName: an identifier or any keyword spelled out (`default`,
/// `await`, …). Used for the *imported* / *exported* names in import/export
/// specifiers, which permit reserved words.
fn ident_name(tokens: &mut ParserTokenStream) -> Result<String, Vec<Diagnostic>> {
    match tokens.peek_kind().clone() {
        TokenKind::Ident(n) => {
            tokens.bump();
            Ok(n)
        }
        TokenKind::Keyword(k) => {
            tokens.bump();
            Ok(k.as_str().to_string())
        }
        other => Err(vec![Diagnostic::error(
            tokens.span(),
            format!("expected an identifier name, found {:?}", other),
        )]),
    }
}

fn module_export_name(tokens: &mut ParserTokenStream) -> Result<ModuleExportName, Vec<Diagnostic>> {
    let span = tokens.span();
    match tokens.peek_kind().clone() {
        TokenKind::Ident(name) => {
            tokens.bump();
            Ok(ModuleExportName::Identifier(name))
        }
        TokenKind::Keyword(keyword) => {
            tokens.bump();
            Ok(ModuleExportName::Identifier(keyword.as_str().to_string()))
        }
        TokenKind::String(value) => {
            let well_formed = tokens
                .token_span_snippet(span)
                .is_some_and(string_literal_value_is_well_formed);
            if !well_formed {
                return Err(vec![Diagnostic::error(
                    span,
                    "a string ModuleExportName must be well-formed Unicode",
                )]);
            }
            tokens.bump();
            Ok(ModuleExportName::String(value.as_str().to_string()))
        }
        other => Err(vec![Diagnostic::error(
            span,
            format!("expected a module export name, found {:?}", other),
        )]),
    }
}

fn eat_unescaped_keyword(tokens: &mut ParserTokenStream, keyword: Keyword) -> bool {
    if tokens.is_unescaped_keyword_at(0, keyword) {
        tokens.bump();
        true
    } else {
        false
    }
}

/// Whether the token *after* the current one could begin a BindingIdentifier —
/// an IdentifierName (any `Ident`) or a contextual keyword usable as a binding
/// (`await`/`yield`/`let`/`static`/`async`/`of`/`from`/`as`/`get`/`set`/…).
/// Used by the source-phase import lookahead to disambiguate
/// `import source <binding> from` from `import source from`.
fn peek2_is_binding_start(tokens: &ParserTokenStream) -> bool {
    match &tokens.peek2().kind {
        TokenKind::Ident(_) => true,
        TokenKind::Keyword(k) => {
            crate::expr::keyword_binding_name(*k, tokens.current_ctx()).is_some()
        }
        _ => false,
    }
}

/// `from "module" WithClause?` — consume a complete module request.
fn parse_module_request(tokens: &mut ParserTokenStream) -> Result<ModuleRequest, Vec<Diagnostic>> {
    parse_module_request_at_phase(tokens, ImportPhase::Eval)
}

fn parse_module_request_at_phase(
    tokens: &mut ParserTokenStream,
    phase: ImportPhase,
) -> Result<ModuleRequest, Vec<Diagnostic>> {
    if !eat_unescaped_keyword(tokens, Keyword::From) {
        return Err(vec![Diagnostic::error(
            tokens.span(),
            "expected `from` in import/export",
        )]);
    }
    parse_module_request_tail(tokens, phase)
}

fn parse_module_request_tail(
    tokens: &mut ParserTokenStream,
    phase: ImportPhase,
) -> Result<ModuleRequest, Vec<Diagnostic>> {
    let specifier = match tokens.peek_kind().clone() {
        TokenKind::String(src) => {
            tokens.bump();
            src
        }
        other => Err(vec![Diagnostic::error(
            tokens.span(),
            format!("expected a module specifier string, found {:?}", other),
        )])?,
    };
    let attributes = parse_with_clause(tokens)?;
    Ok(ModuleRequest {
        specifier: specifier.as_str().to_string(),
        phase,
        attributes,
    })
}

fn parse_with_clause(
    tokens: &mut ParserTokenStream,
) -> Result<Vec<ImportAttribute>, Vec<Diagnostic>> {
    if !eat_unescaped_keyword(tokens, Keyword::With) {
        return Ok(Vec::new());
    }
    expr::expect_punctuator(tokens, Punctuator::LBrace)?;
    let mut attributes = Vec::new();
    while !matches!(
        tokens.peek_kind(),
        TokenKind::Punctuator(Punctuator::RBrace)
    ) {
        let start = tokens.span();
        let key = match tokens.peek_kind().clone() {
            TokenKind::String(key) => {
                tokens.bump();
                key.as_str().to_string()
            }
            TokenKind::Ident(_) | TokenKind::Keyword(_) => ident_name(tokens)?,
            other => {
                return Err(vec![Diagnostic::error(
                    tokens.span(),
                    format!("expected an import attribute key, found {:?}", other),
                )]);
            }
        };
        expr::expect_punctuator(tokens, Punctuator::Colon)?;
        let (value, end) = match tokens.peek_kind().clone() {
            TokenKind::String(value) => {
                let span = tokens.span();
                tokens.bump();
                (value, span.end)
            }
            other => {
                return Err(vec![Diagnostic::error(
                    tokens.span(),
                    format!(
                        "expected a string import attribute value, found {:?}",
                        other
                    ),
                )]);
            }
        };
        attributes.push(ImportAttribute {
            span: Span::new(start.start, end),
            key,
            value: value.as_str().to_string(),
        });
        if !tokens.eat_punctuator(Punctuator::Comma) {
            break;
        }
        if matches!(
            tokens.peek_kind(),
            TokenKind::Punctuator(Punctuator::RBrace)
        ) {
            break;
        }
    }
    expr::expect_punctuator(tokens, Punctuator::RBrace)?;
    Ok(attributes)
}

/// Module export string names must denote well-formed Unicode strings. The
/// lexer stores cooked values as Rust UTF-8 and therefore substitutes lone
/// UTF-16 surrogates; inspect the raw literal here so that distinction is not
/// lost before applying the module-specific Early Error.
fn string_literal_value_is_well_formed(raw: &str) -> bool {
    let Some(body) = raw.get(1..raw.len().saturating_sub(1)) else {
        return false;
    };
    let mut chars = body.chars().peekable();
    let mut units = Vec::new();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            let mut encoded = [0; 2];
            units.extend(ch.encode_utf16(&mut encoded).iter().copied());
            continue;
        }

        let Some(escape) = chars.next() else {
            return false;
        };
        if escape == 'u' {
            let value = if chars.next_if_eq(&'{').is_some() {
                let mut hex = String::new();
                loop {
                    match chars.next() {
                        Some('}') if !hex.is_empty() => break,
                        Some(digit) if digit.is_ascii_hexdigit() => hex.push(digit),
                        _ => return false,
                    }
                }
                u32::from_str_radix(&hex, 16).ok()
            } else {
                let hex: String = chars.by_ref().take(4).collect();
                (hex.len() == 4)
                    .then(|| u32::from_str_radix(&hex, 16).ok())
                    .flatten()
            };
            let Some(value) = value.filter(|value| *value <= 0x10ffff) else {
                return false;
            };
            if value <= 0xffff {
                units.push(value as u16);
            } else {
                let value = value - 0x10000;
                units.push(0xd800 | ((value >> 10) as u16));
                units.push(0xdc00 | ((value & 0x3ff) as u16));
            }
        } else if matches!(escape, '\n' | '\u{2028}' | '\u{2029}') {
            // LineContinuation contributes no code units.
        } else if escape == '\r' {
            let _ = chars.next_if_eq(&'\n');
        } else {
            // Every non-Unicode escape contributes a non-surrogate code unit.
            units.push(0);
        }
    }

    let mut index = 0;
    while index < units.len() {
        match units[index] {
            0xd800..=0xdbff => {
                if !matches!(units.get(index + 1), Some(0xdc00..=0xdfff)) {
                    return false;
                }
                index += 2;
            }
            0xdc00..=0xdfff => return false,
            _ => index += 1,
        }
    }
    true
}

/// `{ a, b as c, ... }` import bindings.
fn parse_import_items(tokens: &mut ParserTokenStream) -> Result<Vec<ImportItem>, Vec<Diagnostic>> {
    let _ = expr::expect_punctuator(tokens, Punctuator::LBrace)?;
    let mut items = Vec::new();
    while !matches!(
        tokens.peek_kind(),
        TokenKind::Punctuator(Punctuator::RBrace)
    ) {
        let shorthand_local = expr::peek_binding_name(tokens);
        let imported = module_export_name(tokens)?;
        let local = if eat_unescaped_keyword(tokens, Keyword::As) {
            expr::binding_identifier(tokens).ok_or_else(|| {
                vec![Diagnostic::error(
                    tokens.span(),
                    "expected a binding name after `as`",
                )]
            })?
        } else {
            shorthand_local.ok_or_else(|| {
                vec![Diagnostic::error(
                    tokens.span(),
                    "this imported name requires a local binding after `as`",
                )]
            })?
        };
        items.push(ImportItem { imported, local });
        if !tokens.eat_punctuator(Punctuator::Comma) {
            break;
        }
    }
    let _ = expr::expect_punctuator(tokens, Punctuator::RBrace)?;
    Ok(items)
}

/// Parse a static `import` declaration.
fn parse_import(tokens: &mut ParserTokenStream, span: Span) -> Result<Decl, Vec<Diagnostic>> {
    tokens.bump(); // `import`
                   // Bare side-effect import: `import "mod"`.
    if let TokenKind::String(src) = tokens.peek_kind().clone() {
        tokens.bump();
        let attributes = parse_with_clause(tokens)?;
        expr::consume_asi(tokens)?;
        return Ok(Decl::Import {
            span,
            spec: ImportSpec::Bare {
                request: ModuleRequest {
                    specifier: src.as_str().to_string(),
                    phase: ImportPhase::Eval,
                    attributes,
                },
            },
        });
    }

    // `defer` remains a valid default binding unless the complete deferred
    // namespace prefix is present. Escapes never match the grammar terminal.
    let is_deferred_namespace = tokens.is_unescaped_ident_at(0, "defer")
        && matches!(tokens.peek2().kind, TokenKind::Punctuator(Punctuator::Mul));
    if is_deferred_namespace {
        tokens.bump();
    }

    // `source` is a contextual terminal: it introduces the source-phase import
    // production `import source ImportedBinding FromClause` ONLY when three
    // conditions hold simultaneously:
    //   (1) the current token is the *literal* spelling `source` — a Unicode
    //       escape like `source` decodes to the same identifier name but,
    //       per ECMA-262, contextual grammar terminals must be present
    //       literally. `is_unescaped_ident_at` enforces this by inspecting the
    //       raw source span for `\`, so an escaped `source` cannot masquerade
    //       as the source-phase terminal. It is then free to be an ordinary
    //       binding identifier elsewhere.
    //   (2) the next token can begin a BindingIdentifier (an IdentifierName or
    //       a contextual keyword); reserved words like `if` will be rejected
    //       later by `binding_identifier`, surfacing a SyntaxError rather than
    //       a silent misparse.
    //   (3) the token after THAT is the `from` keyword — this is the
    //       disambiguator that separates `import source x from "m"` (source
    //       phase, binding `x`) from `import source from "m"` (an ordinary
    //       eval-phase default import whose local name is the identifier
    //       `source`). The two-token lookahead is required because `from` is
    //       itself a valid BindingIdentifier in the eval-phase default form.
    // The production has no `[no LineTerminator here]` restrictions, so
    // newlines between `import`/`source`/`binding`/`from` are permitted (the
    // `import-source-newlines_FIXTURE.js` test exercises this).
    let is_source_phase = tokens.is_unescaped_ident_at(0, "source")
        && peek2_is_binding_start(tokens)
        && matches!(tokens.peek3().kind, TokenKind::Keyword(Keyword::From));
    if is_source_phase {
        tokens.bump();
    }

    let spec = if is_source_phase {
        // `import source ImportedBinding from "m"` — a single binding only.
        // The source-phase grammar does not admit the combined default+named
        // or default+namespace forms; a trailing comma is therefore a
        // SyntaxError (it surfaces as "expected `from`" below).
        let local = expr::binding_identifier(tokens).ok_or_else(|| {
            vec![Diagnostic::error(
                tokens.span(),
                "expected a source-phase import binding",
            )]
        })?;
        ImportSpec::Default {
            local,
            namespace: None,
            named: Vec::new(),
            request: parse_module_request_at_phase(tokens, ImportPhase::Source)?,
        }
    } else if tokens.eat_punctuator(Punctuator::Mul) {
        // `import * as ns from "mod"`
        if !eat_unescaped_keyword(tokens, Keyword::As) {
            return Err(vec![Diagnostic::error(
                tokens.span(),
                "expected `as` after `*`",
            )]);
        }
        let ns = expr::binding_identifier(tokens).ok_or_else(|| {
            vec![Diagnostic::error(
                tokens.span(),
                "expected a namespace name",
            )]
        })?;
        ImportSpec::Namespace {
            ns,
            request: if is_deferred_namespace {
                parse_module_request_at_phase(tokens, ImportPhase::Defer)?
            } else {
                parse_module_request(tokens)?
            },
        }
    } else if matches!(
        tokens.peek_kind(),
        TokenKind::Punctuator(Punctuator::LBrace)
    ) {
        // `import { a, b } from "mod"`
        let items = parse_import_items(tokens)?;
        ImportSpec::Named {
            items,
            request: parse_module_request(tokens)?,
        }
    } else {
        // `import def from "mod"` / `import def, { a } from "mod"`
        let local = expr::binding_identifier(tokens).ok_or_else(|| {
            vec![Diagnostic::error(
                tokens.span(),
                "expected a default import name",
            )]
        })?;
        let mut namespace = None;
        let mut named = Vec::new();
        if tokens.eat_punctuator(Punctuator::Comma) {
            if tokens.eat_punctuator(Punctuator::Mul) {
                // `import def, * as ns from "mod"` — combined default+namespace.
                if !eat_unescaped_keyword(tokens, Keyword::As) {
                    return Err(vec![Diagnostic::error(
                        tokens.span(),
                        "expected `as` after `*`",
                    )]);
                }
                namespace = Some(expr::binding_identifier(tokens).ok_or_else(|| {
                    vec![Diagnostic::error(
                        tokens.span(),
                        "expected a namespace name",
                    )]
                })?);
            } else {
                named = parse_import_items(tokens)?;
            }
        }
        ImportSpec::Default {
            local,
            namespace,
            named,
            request: parse_module_request(tokens)?,
        }
    };
    expr::consume_asi(tokens)?;
    Ok(Decl::Import { span, spec })
}

/// `{ a, b as c }` export list items.
fn parse_export_items(tokens: &mut ParserTokenStream) -> Result<Vec<ExportItem>, Vec<Diagnostic>> {
    let _ = expr::expect_punctuator(tokens, Punctuator::LBrace)?;
    let mut items = Vec::new();
    while !matches!(
        tokens.peek_kind(),
        TokenKind::Punctuator(Punctuator::RBrace)
    ) {
        let local = module_export_name(tokens)?;
        let exported = if eat_unescaped_keyword(tokens, Keyword::As) {
            module_export_name(tokens)?
        } else {
            local.clone()
        };
        items.push(ExportItem { local, exported });
        if !tokens.eat_punctuator(Punctuator::Comma) {
            break;
        }
    }
    let _ = expr::expect_punctuator(tokens, Punctuator::RBrace)?;
    Ok(items)
}

/// Parse an `export` declaration.
fn parse_export(tokens: &mut ParserTokenStream, span: Span) -> Result<Decl, Vec<Diagnostic>> {
    tokens.bump(); // `export`

    // `export default …`
    if eat_unescaped_keyword(tokens, Keyword::Default) {
        // HoistableDeclaration and ClassDeclaration are declaration grammar,
        // not call/member expressions. Preserve that distinction in the AST.
        let declaration = match tokens.peek_kind().clone() {
            TokenKind::Keyword(Keyword::Function) => {
                let start = tokens.span();
                tokens.bump();
                Some(parse_function_decl(tokens, start, false, true)?)
            }
            TokenKind::Keyword(Keyword::Async) if async_function_ahead(tokens) => {
                let start = tokens.span();
                tokens.bump();
                tokens.bump();
                Some(parse_function_decl(tokens, start, true, true)?)
            }
            TokenKind::Keyword(Keyword::Class) => {
                let start = tokens.span();
                tokens.bump();
                Some(Decl::Class(Box::new(crate::class::parse_class_decl(
                    tokens,
                    start,
                    Vec::new(),
                )?)))
            }
            _ => None,
        };
        if let Some(declaration) = declaration {
            return Ok(Decl::Export {
                span,
                spec: ExportSpec::DefaultDecl(Box::new(declaration)),
            });
        }
        let value = expr::parse_assignment(tokens)?;
        expr::consume_asi(tokens)?;
        return Ok(Decl::Export {
            span,
            spec: ExportSpec::Default(value),
        });
    }

    // `export * [as ns] from "mod"`
    if tokens.eat_punctuator(Punctuator::Mul) {
        let exported = if eat_unescaped_keyword(tokens, Keyword::As) {
            Some(module_export_name(tokens)?)
        } else {
            None
        };
        let request = parse_module_request(tokens)?;
        expr::consume_asi(tokens)?;
        return Ok(Decl::Export {
            span,
            spec: ExportSpec::All { exported, request },
        });
    }

    // `export { a, b as c } [from "mod"]`
    if matches!(
        tokens.peek_kind(),
        TokenKind::Punctuator(Punctuator::LBrace)
    ) {
        let items = parse_export_items(tokens)?;
        if matches!(tokens.peek_kind(), TokenKind::Keyword(Keyword::From)) {
            let request = parse_module_request(tokens)?;
            expr::consume_asi(tokens)?;
            return Ok(Decl::Export {
                span,
                spec: ExportSpec::ReExport { items, request },
            });
        }
        expr::consume_asi(tokens)?;
        return Ok(Decl::Export {
            span,
            spec: ExportSpec::Named { items },
        });
    }

    // `export <declaration>` (var/let/const/function/class/async function)
    let inner = match tokens.peek_kind().clone() {
        TokenKind::Keyword(Keyword::Var) => {
            tokens.bump();
            parse_var(tokens, span, VarKind::Var)?
        }
        TokenKind::Keyword(Keyword::Let) => {
            tokens.bump();
            parse_var(tokens, span, VarKind::Let)?
        }
        TokenKind::Keyword(Keyword::Const) => {
            tokens.bump();
            parse_var(tokens, span, VarKind::Const)?
        }
        TokenKind::Keyword(Keyword::Function) => {
            let start = tokens.span();
            tokens.bump();
            parse_function_decl(tokens, start, false, false)?
        }
        TokenKind::Keyword(Keyword::Async) if async_function_ahead(tokens) => {
            let start = tokens.span();
            tokens.bump();
            tokens.bump();
            parse_function_decl(tokens, start, true, false)?
        }
        TokenKind::Keyword(Keyword::Class) => {
            let start = tokens.span();
            tokens.bump();
            Decl::Class(Box::new(crate::class::parse_class_decl(
                tokens,
                start,
                Vec::new(),
            )?))
        }
        other => {
            return Err(vec![Diagnostic::error(
                tokens.span(),
                format!("expected a declaration after `export`, found {:?}", other),
            )]);
        }
    };
    Ok(Decl::Export {
        span,
        spec: ExportSpec::Decl(Box::new(inner)),
    })
}
