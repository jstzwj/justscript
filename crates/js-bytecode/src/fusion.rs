//! Structural matches shared by the interpreter and native backends.
//! A match describes a straight-line path only. Other incoming edges can
//! still execute any instruction in the sequence individually.
use crate::{local::BindingKind, BytecodeFunction, BytecodeModule, Instruction, Opcode};
use js_runtime::value::{Value, ValueData};

/// Two distinct destinations, comparison in source order, then a branch
/// testing that comparison. The comparison can overwrite either input.
#[inline]
pub fn local_branch(code: &[Instruction]) -> bool {
    local_test(code, false)
}

/// A bitwise result can be tested for truthiness, but cannot serve as
/// the ordered comparison in a counted loop or an SSA reduction.
#[inline]
pub fn local_test(code: &[Instruction], allow_bits: bool) -> bool {
    use Opcode::*;
    let [left, right, cmp, jump, ..] = code else {
        return false;
    };
    left.op == LdaLocal
        && matches!(right.op, LdaLocal | LdaConst)
        && (matches!(cmp.op, Lt | Le | Gt | Ge)
            || (allow_bits && matches!(cmp.op, BitAnd | BitOr | BitXor)))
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

/// A simple reduction uses two temporaries. The extended form also
/// computes an invariant operand and leaves its last iteration to the VM.
pub const REDUCTION_LEN: usize = 13;

pub fn reduction(body: &[Instruction], head: usize) -> bool {
    use Opcode::*;
    let [i, bound, cmp, branch, acc, operand, tail @ ..] = body else {
        return false;
    };
    let tail = match tail {
        [rhs, combine, rest @ ..] if body.len() == REDUCTION_LEN + 2 => {
            // Both parts must be invariant. Exclude writes to the
            // accumulator register and aliases with the counter.
            if !matches!(rhs.op, LdaLocal | LdaConst)
                || (rhs.op == LdaLocal && (rhs.b == i.b || rhs.b == acc.b))
                || (operand.op == LdaLocal && operand.b == i.b)
                || rhs.a == acc.a
                || rhs.a == operand.a
                || !matches!(combine.op, Add | Sub | Mul | Div)
                || combine.a != operand.a
                || combine.b != operand.a
                || combine.c != rhs.a
            {
                return false;
            }
            rest
        }
        _ => tail,
    };
    let [op, store, update, _, _, _, back] = tail else {
        return false;
    };
    if !local_branch(body)
        || branch.op != JumpIfFalse
        || branch.a as usize != head + body.len()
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
        (local_update(&tail[2..]), cmp.op),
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
    matches!(get.op, GetProp | GetNamedProp)
        && add.op == Add
        && add.c == get.a
        && add.b != get.a
        && store.op == StaLocal
        && store.b == add.a
}

/// A local index combined with an integer mask immediately before a
/// dense addition. No input to the load/add may be clobbered by the key.
pub fn indexed_add(module: &BytecodeModule, code: &[Instruction]) -> bool {
    use Opcode::*;
    let [load, mask, op, get, add, _, ..] = code else {
        return false;
    };
    let independent = |reg| reg != load.a && reg != mask.a;
    load.op == LdaLocal
        && mask.op == LdaConst
        && mask.a != load.a
        && matches!(op.op, BitAnd | BitOr | BitXor)
        && op.a == load.a
        && op.b == load.a
        && op.c == mask.a
        && get.op == GetProp
        && get.c == op.a
        && independent(get.b)
        && independent(add.b)
        && element_add(&code[3..])
        && matches!(module.constants.get(mask.b).data(), ValueData::Integer(_))
}

/// A fresh single-property container is immediately projected back into
/// its own register. Strict register constraints rule out every escape.
pub fn projection(module: &BytecodeModule, code: &[Instruction]) -> Option<usize> {
    use Opcode::*;
    match code {
        [new, key, get, ..]
            if new.op == NewArray
                && new.c == 1
                && new.a == new.b
                && key.op == LdaConst
                && key.a != new.a
                && get.op == GetProp
                && get.a == new.a
                && get.b == new.a
                && get.c == key.a
                && matches!(module.constants.get(key.b).data(), ValueData::Integer(0)) =>
        {
            Some(3)
        }
        [new, key, load, set, get, ..]
            if new.op == NewObject
                && key.op == LdaConst
                && key.a != new.a
                && matches!(load.op, LdaLocal | LdaConst)
                && load.a != new.a
                && load.a != key.a
                && set.op == DefineDataProperty
                && set.a == new.a
                && set.b == key.a
                && set.c == load.a
                && get.op == GetNamedProp
                && get.a == new.a
                && get.b == new.a
                && get.c == key.b
                && matches!(module.constants.get(key.b).data(),ValueData::String(s) if s.as_str()!="__proto__") =>
        {
            Some(5)
        }
        _ => None,
    }
}
