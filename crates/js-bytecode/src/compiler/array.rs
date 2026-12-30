//! Bound register pressure and bytecode size for large, dense literals.
//! Each segment is a small postfix program containing only constant data.
//! Dynamic expressions are still evaluated, in order, in the original frame.
use super::*;
use crate::module::{ArrayPart, ARRAY_SEGMENT_LIMIT};
use js_syntax::ast::{expr::ArrayExprElement, lit::Lit};

fn record(expr: &Expr, parts: &mut Vec<ArrayPart>, depth: usize) -> bool {
    if parts.len() == ARRAY_SEGMENT_LIMIT || depth > 16 {
        return false;
    }
    let part = match expr {
        Expr::Lit(Lit::String(_, s, ..)) => ArrayPart::String(s.code_units().to_vec()),
        Expr::Lit(Lit::Number(_, n, _)) => ArrayPart::Number(n.to_bits()),
        Expr::Lit(Lit::Boolean(_, b)) => ArrayPart::Boolean(*b),
        Expr::Lit(Lit::Null(_)) => ArrayPart::Null,
        Expr::Array { elements, .. } => {
            if elements.len() >= ARRAY_SEGMENT_LIMIT - parts.len() {
                return false;
            }
            for item in elements {
                let Some(ArrayExprElement::Expr(e)) = item else {
                    return false;
                };
                if !record(e, parts, depth + 1) {
                    return false;
                }
            }
            if parts.len() == ARRAY_SEGMENT_LIMIT {
                return false;
            }
            ArrayPart::Array(elements.len() as u16)
        }
        _ => return false,
    };
    parts.push(part);
    true
}

fn flush(func: &mut FuncEmitter, base: u16, parts: &mut Vec<ArrayPart>) {
    if parts.is_empty() {
        return;
    }
    let id = func.array_segments.len() as u32;
    func.array_segments.push(std::mem::take(parts));
    func.e3(
        Opcode::AppendArrayLiteral,
        base,
        id as u16,
        (id >> 16) as u16,
    );
}

pub(super) fn compile_dense_array(
    elements: &[Option<ArrayExprElement>],
    func: &mut FuncEmitter,
    ctx: &mut CompilerCtx,
) {
    let base = func.freereg();
    func.e3(Opcode::NewArray, base, base, 0);
    func.produced(base);
    let mut parts = Vec::new();
    for item in elements {
        let Some(ArrayExprElement::Expr(e)) = item else {
            unreachable!()
        };
        let checkpoint = parts.len();
        if record(e, &mut parts, 0) {
            continue;
        }
        parts.truncate(checkpoint);
        flush(func, base, &mut parts);
        if checkpoint != 0 && record(e, &mut parts, 0) {
            continue;
        }
        parts.clear();
        let value = func.freereg();
        compile_expr(e, func, ctx);
        func.e2(Opcode::ArrayPush, base, value);
        func.free_to(value);
    }
    flush(func, base, &mut parts);
}
