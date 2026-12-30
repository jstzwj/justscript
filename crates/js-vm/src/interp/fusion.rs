//! Short non-reentrant sequences. Commit only complete operations. On a
//! miss normal bytecode handles captures, TDZ, coercions and i32 overflow.
use super::*;
use js_bytecode::{fusion, Instruction};

/// Start a binding with fresh identity. Closures may still own the old cell.
#[inline]
pub(super) fn fresh_binding(kind: js_bytecode::local::BindingKind) -> js_runtime::value::Cell {
    use js_bytecode::local::BindingKind::*;
    use js_runtime::value::Cell;
    match kind {
        Let => Cell::inline_uninitialized(true),
        Const => Cell::inline_uninitialized(false),
        FunctionName => Cell::inline_uninitialized_immutable(false),
        Var | Parameter => Cell::inline_mutable(Value::undefined()),
    }
}

#[inline]
pub(super) fn update_local(
    frame: &mut CallFrame,
    dst: usize,
    slot: usize,
    increment: bool,
) -> bool {
    let Some(result) = frame.locals[slot].update_inline_integer(if increment { 1 } else { -1 })
    else {
        return false;
    };
    frame.registers[dst] = Value::integer(result);
    true
}

#[inline(always)]
pub(super) fn integer_branch(
    regs: &mut [Value],
    locals: &[js_runtime::value::Cell],
    module: &BytecodeModule,
    code: &[Instruction],
) -> Option<bool> {
    debug_assert!(fusion::local_test(code, true));
    let (left, right) = (code[0], code[1]);
    let a = locals[left.b as usize].get_inline()?;
    let b = if right.op == Opcode::LdaConst {
        module.constants.get(right.b).clone()
    } else {
        locals[right.b as usize].get_inline()?
    };
    let (ValueData::Integer(x), ValueData::Integer(y)) = (a.data(), b.data()) else {
        return None;
    };
    let bits = match code[2].op {
        Opcode::BitAnd => x & y,
        Opcode::BitOr => x | y,
        Opcode::BitXor => x ^ y,
        _ => return Some(commit_branch(regs, code, *x, *y)),
    };
    regs[left.a as usize] = a;
    regs[right.a as usize] = b;
    regs[code[2].a as usize] = Value::integer(bits);
    Some((bits != 0) == (code[3].op == Opcode::JumpIfTrue))
}

#[inline]
pub(super) fn commit_branch(regs: &mut [Value], code: &[Instruction], x: i32, y: i32) -> bool {
    let (left, right, cmp, jump) = (code[0], code[1], code[2], code[3]);
    let result = match cmp.op {
        Opcode::Lt => x < y,
        Opcode::Le => x <= y,
        Opcode::Gt => x > y,
        Opcode::Ge => x >= y,
        _ => unreachable!(),
    };
    // Preserve all visible register effects, even on the loop exit edge.
    regs[left.a as usize] = Value::integer(x);
    regs[right.a as usize] = Value::integer(y);
    regs[cmp.a as usize] = Value::boolean(result);
    result == (jump.op == Opcode::JumpIfTrue)
}

#[inline]
pub(super) fn local_group(
    frame: &mut CallFrame,
    module: &BytecodeModule,
    code: &[Instruction],
) -> u32 {
    if fusion::local_branch(code) {
        if let Some(taken) = integer_branch(&mut frame.registers, &frame.locals, module, code) {
            frame.pc = if taken {
                code[3].a as usize
            } else {
                frame.pc + 3
            };
            return 3;
        }
    }
    if let Some(increment) = fusion::local_update(code) {
        if update_local(frame, code[0].a as usize, code[0].b as usize, increment) {
            // The dispatcher reserved budget and polling ticks for all
            // five instructions. Report the jump PC for OSR accounting.
            if code[4].op == Opcode::Jump {
                frame.pc = code[4].a as usize;
                return 4;
            }
            frame.pc += 3;
            return 3;
        }
    }
    // Stage adjacent operands in one dispatch. An uninitialized or shared
    // binding stops the run before that load so the VM can report its PC.
    if !matches!(code[1].op, Opcode::LdaLocal | Opcode::LdaConst) {
        return 0;
    }
    let mut loaded = 0;
    for ins in code {
        let value = match ins.op {
            Opcode::LdaLocal => frame.locals[ins.b as usize].get_inline(),
            Opcode::LdaConst => Some(module.constants.get(ins.b).clone()),
            _ => break,
        };
        let Some(value) = value else { break };
        frame.registers[ins.a as usize] = value;
        loaded += 1u32;
    }
    // Fuse a numeric add and store after an operand pair. On a miss
    // retain only the already completed loads, never a partial add.
    if loaded == 2
        && code[2].op == Opcode::Add
        && code[3].op == Opcode::StaLocal
        && code[2].a == code[3].b
    {
        let x = &frame.registers[code[2].b as usize];
        let y = &frame.registers[code[2].c as usize];
        if fusion::is_number(x) && fusion::is_number(y) {
            let result = add_numbers(x, y);
            if frame.locals[code[3].a as usize].set_inline_mutable(result.clone()) {
                frame.registers[code[2].a as usize] = result;
                loaded = 4;
            }
        }
    }
    let extra = loaded.saturating_sub(1);
    frame.pc += extra as usize;
    extra
}

/// Preserve the register writes, including temporary keys. No allocation
/// or fallible operation after the first write.
pub(super) fn project(frame: &mut CallFrame, module: &BytecodeModule, pc: usize) -> Option<usize> {
    let code = &func_ref(module, frame.func_index).code[pc..];
    let len = fusion::projection(module, code)?;
    let dst = code[0].a as usize;
    if len == 3 {
        if frame.registers[dst].is_array_hole() {
            return None;
        }
    } else {
        let load = code[2];
        let value = if load.op == Opcode::LdaLocal {
            frame.locals[load.b as usize].get_inline()?
        } else {
            module.constants.get(load.b).clone()
        };
        frame.registers[load.a as usize] = value.clone();
        frame.registers[dst] = value;
    }
    frame.registers[code[1].a as usize] = module.constants.get(code[1].b).clone();
    Some(len)
}
