//! Structural matches shared by the interpreter and native backends.
//! A match describes a straight-line path only. Other incoming edges can
//! still execute any instruction in the sequence individually.
use crate::{local::BindingKind, BytecodeFunction, BytecodeModule, Instruction, Opcode};
use js_runtime::value::{Value, ValueData};

/// Two distinct destinations, comparison in source order, then a branch
/// testing that comparison. The comparison can overwrite either input.
#[inline]
pub fn local_branch(code: &[Instruction]) -> bool {
    use Opcode::*;
    let [left, right, cmp, jump, ..] = code else {
        return false;
    };
    left.op == LdaLocal
        && matches!(right.op, LdaLocal | LdaConst)
        && matches!(cmp.op, Lt | Le | Gt | Ge)
        && matches!(jump.op, JumpIfFalse | JumpIfTrue)
        && left.a != right.a
        && cmp.b == left.a
        && cmp.c == right.a
        && jump.b == cmp.a
}

/// Match an in-place local update. Postfix forms whose old result is
/// observable use a separate register and cannot enter this fast path.
#[inline]
pub fn local_update(code: &[Instruction]) -> Option<bool> {
    use Opcode::*;
    let [load, convert, update, store, ..] = code else {
        return None;
    };
    (load.op == LdaLocal
        && convert.op == ToNumeric
        && matches!(update.op, Inc | Dec)
        && store.op == StaLocal
        && load.b == store.a
        && load.a == store.b
        && convert.a == load.a
        && convert.b == load.a
        && update.a == load.a
        && update.b == load.a)
        .then_some(update.op == Inc)
}

pub const LEAF_REGISTERS: usize = 8;

pub fn is_number(v: &Value) -> bool {
    matches!(v.data(), ValueData::Integer(_) | ValueData::Number(_))
}

// Prove a straight-line prefix ending at the first Return. Every register
// read must have a numeric producer. No user code, allocation, handler,
// environment lookup, observable call frame or other VM work is allowed.
pub fn numeric_leaf(module: &BytecodeModule, body: &BytecodeFunction) -> u8 {
    use Opcode::*;
    if !body.is_simple_params
        || body.arguments_object_slot.is_some()
        || body.is_async
        || body.is_generator
        || body.is_class_constructor
        || body.register_count as usize > LEAF_REGISTERS
        || body.param_count > 4
        || body.function_name_slot.is_some()
        || !body.eval_environments.is_empty()
        || !body.handlers.is_empty()
    {
        return 0;
    }
    let mut known = [false; LEAF_REGISTERS];
    for (pc, i) in body.code.iter().take(8).enumerate() {
        let dst = i.a as usize;
        match i.op {
            LdaLocal
                if i.b < body.param_count
                    && body.locals.kinds().get(i.b as usize) == Some(&BindingKind::Parameter) => {}
            LdaConst if is_number(module.constants.get(i.b)) => {}
            Mov | Neg | Pos | Inc | Dec | ToNumeric if known[i.b as usize] => {}
            Add | Sub | Mul | Div if known[i.b as usize] && known[i.c as usize] => {}
            Return if known[dst] => return (pc + 1) as u8,
            _ => return 0,
        }
        known[dst] = true;
    }
    0
}

/// A counted reduction. The two temporary registers are both overwritten
/// by the exit test. No other register may be written in the loop.
pub const REDUCTION_LEN: usize = 13;

pub fn reduction(code: &[Instruction], head: usize) -> bool {
    use Opcode::*;
    let Some(body) = code.get(head..).and_then(|tail| tail.get(..REDUCTION_LEN)) else {
        return false;
    };
    let [i, bound, cmp, branch, acc, operand, op, store, update, _, _, _, back] = body else {
        return false;
    };
    if !local_branch(body)
        || branch.op != JumpIfFalse
        || branch.a as usize != head + REDUCTION_LEN
        || back.op != Jump
        || back.a as usize != head
        || cmp.a != i.a
        || acc.a != i.a
        || operand.a != bound.a
        || update.a != i.a
        || op.a != i.a
        || op.b != acc.a
        || op.c != operand.a
        || !matches!(op.op, Add | Sub | Mul | Div)
        || acc.op != LdaLocal
        || !matches!(operand.op, LdaLocal | LdaConst)
        || store.op != StaLocal
        || store.a != acc.b
        || store.b != op.a
        || i.b == acc.b
        || update.b != i.b
        || (bound.op == LdaLocal && (bound.b == i.b || bound.b == acc.b))
        || (operand.op == LdaLocal && operand.b == acc.b)
    {
        return false;
    }
    matches!(
        (local_update(&body[8..]), cmp.op),
        (Some(true), Lt | Le) | (Some(false), Gt | Ge)
    )
}

/// Named field load, numeric constant, in-place arithmetic and store.
/// The receiver and computed key of the store survive every intermediate
/// write. Runtime guards still have to establish object and slot identity.
pub fn field_update(code: &[Instruction]) -> bool {
    use Opcode::*;
    let [get, constant, op, store, ..] = code else {
        return false;
    };
    let stable = |reg| reg != get.a && reg != constant.a;
    get.op == GetNamedProp
        && constant.op == LdaConst
        && constant.a != get.a
        && matches!(op.op, Add | Sub)
        && op.a == get.a
        && op.b == get.a
        && op.c == constant.a
        && store.c == op.a
        && stable(store.a)
        && match store.op {
            SetProp | SetPropStrict => stable(store.b),
            SetNamedProp | SetNamedPropStrict => true,
            _ => false,
        }
}

/// Load an element into a temporary, then add it to a register and write
/// the sum into a local. No assumption about the index computation.
pub fn element_add(code: &[Instruction]) -> bool {
    use Opcode::*;
    let [get, add, store, ..] = code else {
        return false;
    };
    get.op == GetProp
        && add.op == Add
        && add.c == get.a
        && add.b != get.a
        && store.op == StaLocal
        && store.b == add.a
}
