//! 绑定模式域：binding target/pattern（`var`/`let` 声明、函数参数、catch）、
//! 数组/对象解构模式、表达式→赋值目标模式的重解释。阶段 5 从原 expr.rs 机械搬出。

use crate::expr::{
    binding_identifier, expect_punctuator, parse_assignment, parse_property_key, propkey_name,
    propkey_span, shorthand_keyword_allowed,
};
use crate::token_stream::ParserTokenStream;
use js_diagnostics::Diagnostic;
use js_syntax::ast::expr::AssignTarget;
use js_syntax::ast::expr::{ArrayExprElement, Expr, ObjectPropValue};
use js_syntax::ast::op::AssignOp;
use js_syntax::ast::pat::{ArrayPatElement, ObjectPatProp, Pat};
use js_syntax::keyword::Keyword;
use std::str::FromStr;
use js_syntax::punctuator::Punctuator;
use js_syntax::source::Span;
use js_syntax::token::TokenKind;
/// A binding pattern *without* a trailing default. Used by `var`/`let`/`const`
/// declarators, where the `= init` belongs to the declarator, not the pattern.
/// (Defaults *inside* nested `[...]`/`{...}` are still parsed.)
pub(crate) fn parse_binding_target(tokens: &mut ParserTokenStream) -> Result<Pat, Vec<Diagnostic>> {
    let span = tokens.span();
    if let Some(name) = binding_identifier(tokens) {
        return Ok(Pat::Ident { span, name });
    }
    match tokens.peek_kind().clone() {
        TokenKind::Punctuator(Punctuator::LBracket) => parse_array_pattern(tokens),
        TokenKind::Punctuator(Punctuator::LBrace) => parse_object_pattern(tokens),
        other => Err(vec![Diagnostic::error(
            tokens.span(),
            format!("expected binding pattern, found {:?}", other),
        )]),
    }
}

/// A binding pattern with an optional default `= expr`. Used by function params,
/// arrow params, and `catch`.
pub(crate) fn parse_binding_pattern(
    tokens: &mut ParserTokenStream,
) -> Result<Pat, Vec<Diagnostic>> {
    let mut pat = parse_binding_target(tokens)?;
    // Default value: `x = expr`.
    if tokens.eat_punctuator(Punctuator::Assign) {
        let default = parse_assignment(tokens)?;
        let span = Span::new(pat.span().start, default.span().end);
        pat = Pat::Assignment {
            span,
            left: Box::new(pat),
            right: Box::new(default),
        };
    }
    Ok(pat)
}

fn parse_array_pattern(tokens: &mut ParserTokenStream) -> Result<Pat, Vec<Diagnostic>> {
    let start = tokens.span();
    tokens.bump(); // `[`
    let mut elements = Vec::new();
    while !matches!(
        tokens.peek_kind(),
        TokenKind::Punctuator(Punctuator::RBracket)
    ) {
        if matches!(tokens.peek_kind(), TokenKind::Punctuator(Punctuator::Comma)) {
            tokens.bump();
            elements.push(Some(ArrayPatElement::Hole(tokens.span())));
            continue;
        }
        if tokens.eat_punctuator(Punctuator::Spread) {
            let p = parse_binding_pattern(tokens)?;
            elements.push(Some(ArrayPatElement::Pat(Pat::Rest {
                span: p.span(),
                arg: Box::new(p),
            })));
            break;
        }
        let p = parse_binding_pattern(tokens)?;
        elements.push(Some(ArrayPatElement::Pat(p)));
        if matches!(tokens.peek_kind(), TokenKind::Punctuator(Punctuator::Comma)) {
            tokens.bump();
        } else {
            break;
        }
    }
    let close = expect_punctuator(tokens, Punctuator::RBracket)?;
    Ok(Pat::Array {
        span: Span::new(start.start, close.end),
        elements,
    })
}

fn parse_object_pattern(tokens: &mut ParserTokenStream) -> Result<Pat, Vec<Diagnostic>> {
    let start = tokens.span();
    tokens.bump(); // `{`
    let mut properties = Vec::new();
    while !matches!(
        tokens.peek_kind(),
        TokenKind::Punctuator(Punctuator::RBrace)
    ) {
        if tokens.eat_punctuator(Punctuator::Spread) {
            let p = parse_binding_pattern(tokens)?;
            properties.push(ObjectPatProp::Rest {
                span: p.span(),
                arg: Box::new(p),
            });
            break;
        }
        let (key, computed) = parse_property_key(tokens)?;
        let value = if tokens.eat_punctuator(Punctuator::Colon) {
            parse_binding_pattern(tokens)?
        } else {
            // Shorthand: the key is itself the binding name. A BindingIdentifier
            // may not be a ReservedWord, so `{ continue }` in a destructuring
            // pattern is a SyntaxError (computed keys exempt).
            let name = propkey_name(&key).unwrap_or_default();
            let span = propkey_span(&key);
            if !computed {
                let reserved_bad = Keyword::from_str(&name)
                    .map(|kw| !shorthand_keyword_allowed(kw))
                    .unwrap_or(false);
                if reserved_bad {
                    return Err(vec![Diagnostic::error(
                        span,
                        "a shorthand binding name may not be a reserved word",
                    )]);
                }
            }
            let mut p = Pat::Ident { span, name };
            if tokens.eat_punctuator(Punctuator::Assign) {
                let d = parse_assignment(tokens)?;
                p = Pat::Assignment {
                    span: Span::new(span.start, d.span().end),
                    left: Box::new(p),
                    right: Box::new(d),
                };
            }
            p
        };
        properties.push(ObjectPatProp::KeyValue {
            span: propkey_span(&key),
            key,
            value,
        });
        let _ = computed;
        if matches!(tokens.peek_kind(), TokenKind::Punctuator(Punctuator::Comma)) {
            tokens.bump();
        } else {
            break;
        }
    }
    let close = expect_punctuator(tokens, Punctuator::RBrace)?;
    Ok(Pat::Object {
        span: Span::new(start.start, close.end),
        properties,
    })
}

/// Reinterpret an array/object literal expression as an assignment-target
/// pattern (for destructuring assignment `[a, b] = x` / `{ a, b: c } = x`).
/// Nested patterns, defaults (`a = 1`), holes (`[a, , b]`), and rests
/// (`...r`) are handled. Member targets inside a pattern (`[a.b] = x`) are
/// syntactically valid but not represented by [`Pat`] and are rejected.
fn array_or_object_to_pat(expr: &Expr) -> Result<Pat, Diagnostic> {
    match expr {
        Expr::Array {
            span,
            elements,
            trailing_comma,
        } => {
            if *trailing_comma && matches!(elements.last(), Some(Some(ArrayExprElement::Spread(_))))
            {
                return Err(Diagnostic::error(
                    *span,
                    "an assignment rest element may not have a trailing comma",
                ));
            }
            let mut out = Vec::with_capacity(elements.len());
            for (idx, el) in elements.iter().enumerate() {
                match el {
                    None => out.push(None), // hole `,`
                    Some(ArrayExprElement::Spread(e)) => {
                        // `...rest` — must be the final element.
                        if idx != elements.len() - 1 {
                            return Err(Diagnostic::error(
                                e.span(),
                                "rest element must be last in an array pattern",
                            ));
                        }
                        let arg = expr_to_assignment_pat(e)?;
                        out.push(Some(ArrayPatElement::Pat(Pat::Rest {
                            span: e.span(),
                            arg: Box::new(arg),
                        })));
                    }
                    Some(ArrayExprElement::Expr(e)) => {
                        out.push(Some(ArrayPatElement::Pat(expr_to_assignment_pat(e)?)));
                    }
                }
            }
            Ok(Pat::Array {
                span: *span,
                elements: out,
            })
        }
        Expr::Object { span, props } => {
            let mut properties = Vec::with_capacity(props.len());
            for (idx, p) in props.iter().enumerate() {
                match &p.value {
                    ObjectPropValue::Spread(e) => {
                        // `...rest` — must be the final property.
                        if idx != props.len() - 1 {
                            return Err(Diagnostic::error(
                                p.span,
                                "rest property must be last in an object pattern",
                            ));
                        }
                        let arg = Box::new(expr_to_assignment_pat(e)?);
                        properties.push(ObjectPatProp::Rest { span: p.span, arg });
                    }
                    ObjectPropValue::Expr(v) => {
                        let value = expr_to_assignment_pat(v)?;
                        properties.push(ObjectPatProp::KeyValue {
                            span: p.span,
                            key: p.key.clone(),
                            value,
                        });
                    }
                    ObjectPropValue::Method(_) => {
                        return Err(Diagnostic::error(
                            p.span,
                            "a method cannot be a destructuring target",
                        ));
                    }
                }
            }
            Ok(Pat::Object {
                span: *span,
                properties,
            })
        }
        _ => Err(Diagnostic::error(
            expr.span(),
            "not a destructuring pattern",
        )),
    }
}

/// Reinterpret a for-in/of expression head using AssignmentPattern as its
/// grammar goal. Conversion failures are syntax errors, never placeholder
/// targets.
/// Whether `expr` is a `CallExpression` in the assignment-target sense
/// (Annex B web-compat): a call, a tagged template, or either wrapped in
/// parentheses. Such a target is accepted syntactically in sloppy code and
/// throws `ReferenceError` at runtime after the call is evaluated.
pub(crate) fn expr_is_call_target(expr: &Expr) -> bool {
    match expr {
        // The web-compat rule covers the `CallExpression : ... Arguments`
        // form only — a tagged template (`f\`\``) is ES6 syntax with no
        // legacy reading and stays a syntax error as an assignment target.
        Expr::Call(_) => true,
        Expr::Paren { expr, .. } => expr_is_call_target(expr),
        _ => false,
    }
}

pub(crate) fn assignment_pattern_from_expr(expr: &Expr) -> Result<Pat, Diagnostic> {
    match expr {
        Expr::Paren { expr, .. }
            if matches!(expr.as_ref(), Expr::Ident { .. } | Expr::Member(_)) =>
        {
            assignment_pattern_from_expr(expr)
        }
        Expr::Ident { span, name } => Ok(Pat::Ident {
            span: *span,
            name: name.clone(),
        }),
        Expr::Member(member) => Ok(Pat::Member(member.clone())),
        Expr::Array { .. } | Expr::Object { .. } => array_or_object_to_pat(expr),
        _ => Err(Diagnostic::error(
            expr.span(),
            "invalid for-in/of assignment target",
        )),
    }
}

/// Convert an expression that appears in an assignment-target position into a
/// [`Pat`]: identifier, nested array/object pattern, or a defaulted target
/// (`x = default`). Plain member expressions (`a.b`) are not patterns and are
/// rejected (they are valid assignment targets, but [`Pat`] cannot represent
/// them).
fn expr_to_assignment_pat(e: &Expr) -> Result<Pat, Diagnostic> {
    match e {
        Expr::Ident { span, name } => Ok(Pat::Ident {
            span: *span,
            name: name.clone(),
        }),
        Expr::Array { .. } | Expr::Object { .. } => array_or_object_to_pat(e),
        Expr::Member(m) => Ok(Pat::Member(m.clone())),
        Expr::Assign {
            span,
            op: AssignOp::Assign,
            left,
            right,
        } => {
            let lp = assign_target_to_pat(left)?;
            Ok(Pat::Assignment {
                span: *span,
                left: Box::new(lp),
                right: right.clone(),
            })
        }
        _ => Err(Diagnostic::error(e.span(), "invalid destructuring target")),
    }
}

/// Convert an [`AssignTarget`] (the LHS of an already-parsed `=` expression)
/// into a [`Pat`], for nested defaults like `[a = 1, b = 2] = x`.
fn assign_target_to_pat(t: &AssignTarget) -> Result<Pat, Diagnostic> {
    match t {
        AssignTarget::Ident { span, name, .. } => Ok(Pat::Ident {
            span: *span,
            name: name.clone(),
        }),
        AssignTarget::Pat(p) => Ok(p.clone()),
        AssignTarget::Member(m) => Ok(Pat::Member(m.clone())),
        AssignTarget::Call(e) => Err(Diagnostic::error(
            e.span(),
            "a function call cannot appear in a destructuring pattern",
        )),
    }
}
