//! Guard live loop inputs outside the generated, non-reentrant scalar loop.
//! The Cranelift matcher allows two mutable locals and invariant inputs.
use super::*;
use js_bytecode::fusion::{is_number, reduction, REDUCTION_LEN};
use js_codegen::abi::LoopInputs;

/// The lowering proves that the update and header use the same slot
/// and register, and that the bound is independent of the update.
pub(super) fn step(frame: &mut CallFrame, pc: usize, head: usize) -> Option<bool> {
    let crate::frame::FrameCodeSource::Stored { module, .. } = &frame.code_source else {
        return None;
    };
    let code = &func_ref(module, frame.func_index).code;
    let header = &code[head..];
    let bound = header[1];
    let limit = if bound.op == Opcode::LdaConst {
        module.constants.get(bound.b).clone()
    } else {
        frame.locals[bound.b as usize].get_inline()?
    };
    let ValueData::Integer(y) = limit.data() else {
        return None;
    };
    // No fallible operations after the update. The comparison restores
    // all temporary registers even on exit or a branch into shared code.
    let delta = if code[pc + 2].op == Opcode::Inc {
        1
    } else {
        -1
    };
    let x = frame.locals[header[0].b as usize].update_inline_integer(delta)?;
    Some(fusion::commit_branch(&mut frame.registers, header, x, *y))
}

pub(super) fn prepare(frame: &CallFrame, pc: usize) -> Option<LoopInputs> {
    let module = frame.stored_module()?;
    let code = &func_ref(module, frame.func_index).code;
    let head = code.get(pc)?.a as usize;
    let body = code.get(head..=pc)?;
    if !reduction(body, head) {
        return None;
    }
    let read = |offset: usize| {
        let ins = body[offset];
        if ins.op == Opcode::LdaConst {
            Some(module.constants.get(ins.b).clone())
        } else {
            frame.locals[ins.b as usize].get_inline()
        }
    };
    let index = frame.locals[body[0].b as usize].get_inline_mutable()?;
    let limit = read(1)?;
    let (ValueData::Integer(start), ValueData::Integer(end)) = (index.data(), limit.data()) else {
        return None;
    };
    // Inclusive bounds that would widen the counter use regular arithmetic.
    let stop = match body[2].op {
        Opcode::Lt | Opcode::Gt => *end,
        Opcode::Le => end.checked_add(1)?,
        Opcode::Ge => end.checked_sub(1)?,
        _ => unreachable!(),
    };
    let acc = frame.locals[body[4].b as usize].get_inline_mutable()?;
    let rhs = read(5)?;
    if !is_number(&acc) || !is_number(&rhs) {
        return None;
    }
    let mut operand = num_f64(&rhs);
    if body.len() != REDUCTION_LEN {
        let second = read(6)?;
        if !is_number(&second) {
            return None;
        }
        let other = num_f64(&second);
        operand = match body[7].op {
            Opcode::Add => operand + other,
            Opcode::Sub => operand - other,
            Opcode::Mul => operand * other,
            Opcode::Div => operand / other,
            _ => unreachable!(),
        };
    }
    Some(LoopInputs {
        start: *start,
        stop,
        accumulator: num_f64(&acc),
        operand,
    })
}

pub(super) fn finish(frame: &CallFrame, pc: usize, stop: i32, value: f64) -> bool {
    let Some(module) = frame.stored_module() else {
        return false;
    };
    let code = &func_ref(module, frame.func_index).code;
    let body = &code[code[pc].a as usize..=pc];
    // Same bitwise i32 round trip as the native register store, including -0.
    let value = Value::number(value);
    let result = as_int(&value).map_or(value, Value::integer);
    // No user code or allocation between prepare and this commit. Both
    // distinct, initialized inline cells are still mutable.
    frame.locals[body[0].b as usize].set_inline_mutable(Value::integer(stop))
        && frame.locals[body[4].b as usize].set_inline_mutable(result)
}
