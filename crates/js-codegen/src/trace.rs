//! Selection for the adaptive JIT tier. The ordinary entry always remains
//! available. No second-tier code or profiling calls are emitted for AOT.
use js_bytecode::{fusion, Instruction, Opcode};

pub const SLOTS: usize = 16;
pub const TEMPS: usize = 24;
pub const ARRAYS: usize = 4;

pub(crate) fn candidate(code: &[Instruction], head: usize) -> bool {
    use Opcode::*;
    let [i, bound, cmp, exit, ..] = &code[head..] else {
        return false;
    };
    let end = exit.a as usize;
    if i.op != LdaLocal
        || !matches!(bound.op, LdaLocal | LdaConst | LdaUpvalue)
        || i.a == bound.a
        || !matches!(cmp.op, Lt | Le | Gt | Ge)
        || cmp.b != i.a
        || cmp.c != bound.a
        || exit.op != JumpIfFalse
        || exit.b != cmp.a
        || !(head + 11..=head + 80).contains(&end)
        || end > code.len()
    {
        return false;
    }
    let body = &code[head..end];
    let update = body.len() - 5;
    if body[update].b != i.b
        || body[update + 4].op != Jump
        || body[update + 4].a as usize != head
        || !matches!(
            (fusion::local_update(&body[update..]), cmp.op),
            (Some(true), Lt | Le) | (Some(false), Gt | Ge)
        )
        || fusion::reduction(body, head)
    {
        return false;
    }
    // A store is staged until the back edge. No read may need its value
    // before then, and it must dominate that edge.
    let mut store = false;
    let mut furthest = 0;
    for (pc, ins) in code[head + 4..head + update].iter().enumerate() {
        let pc = head + 4 + pc;
        match ins.op {
            Jump | JumpIfFalse | JumpIfTrue
                if (pc + 1..=head + update).contains(&(ins.a as usize)) =>
            {
                furthest = furthest.max(ins.a as usize);
            }
            GetProp if !store => (),
            SetProp | SetPropStrict if !store && pc >= furthest => store = true,
            StaLocal if ins.a != i.b && !(bound.op == LdaLocal && bound.b == ins.a) => (),
            Mov | LdaConst | LdaLocal | LdaUpvalue | Pos | Neg | Inc | Dec | ToNumeric | Add
            | Sub | Mul | Div | BitAnd | BitOr | BitXor | Shl | Shr | Ushr | BitNot | Lt | Le
            | Gt | Ge | StrictEq | Eq => (),
            _ => return false,
        }
    }
    true
}

/// A closed argument expression in a loop. Stop before the effectful call,
/// and require every input register to be defined inside this range. Small
/// indexed loads are common even when the surrounding function cannot inline.
pub fn call_inputs(code: &[Instruction]) -> Option<usize> {
    use Opcode::*;
    let mut defined = 0u64;
    let mut loads = 0;
    let mut indexed = false;
    for (n, ins) in code.iter().take(13).enumerate() {
        let live = |r: u16| r < 64 && (defined >> r) & 1 == 1;
        match ins.op {
            LdaLocal | LdaUpvalue | LdaConst if loads < 6 => loads += 1,
            GetProp | Add | Sub | Mul | BitAnd | BitOr | BitXor | Shl | Shr | Ushr
                if live(ins.b) && live(ins.c) =>
            {
                indexed |= ins.op == GetProp
            }
            Call | CallMethod if indexed => return Some(n),
            _ => return None,
        }
        if ins.a >= 64 {
            return None;
        }
        defined |= 1 << ins.a;
    }
    None
}
