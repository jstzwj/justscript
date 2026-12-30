//! Immutable guards for a counted loop. Plans contain only indices into the
//! verified module. No closure, object, binding or frame address is retained.

pub const MAX_INPUTS: usize = 16;

#[derive(Clone, Copy, Debug)]
pub enum Destination {
    Local(u16),
    Field { receiver: u16, key: u16 },
}

#[derive(Clone, Copy, Debug)]
pub enum Input {
    Local(u16),
    Field {
        receiver: u16,
        key: u16,
    },
    /// The caller loads a method and invokes it with its original receiver.
    /// The VM proves the live method is a pure read of a data property.
    Method {
        receiver: u16,
        key: u16,
    },
    Dense {
        receiver: u16,
        mask: u8,
    },
}

impl Input {
    /// Each source owns a disjoint range in the numeric snapshot. The VM
    /// and the generated loads must advance by exactly the same width.
    pub fn width(self) -> usize {
        match self {
            Self::Dense { mask, .. } => usize::from(mask) + 1,
            _ => 1,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Callee {
    Global { key: u16, index: u32, steps: u8 },
    Method,
}

#[derive(Debug)]
pub struct Region {
    pub head: usize,
    pub back: usize,
    pub destination: Destination,
    pub inputs: Box<[Input]>,
    pub call: Option<(u32, Callee)>,
}

/// Guarded scalar inputs for a counted loop. The stop value is exclusive.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct LoopInputs {
    pub start: i32,
    pub stop: i32,
    pub accumulator: f64,
    pub operand: f64,
}

#[derive(Default)]
pub struct RegionInputs {
    pub bounds: LoopInputs,
    pub values: [f64; crate::region::MAX_INPUTS],
}

use crate::fusion::{self, numeric_leaf};
use crate::{BytecodeFunction, BytecodeModule, Instruction, Opcode};
use js_runtime::value::{Value, ValueData};

fn number(value: &Value) -> Option<f64> {
    match value.data() {
        ValueData::Integer(i) => Some(f64::from(*i)),
        ValueData::Number(n) => Some(*n),
        _ => None,
    }
}

pub fn target_index(module: &BytecodeModule, load: Instruction) -> Option<u32> {
    match load.op {
        Opcode::LdaFunction => Some(u32::from(load.b)),
        Opcode::GetGlobal | Opcode::GetGlobalObject => {
            let ValueData::String(name) = module.constants.get(load.b).data() else {
                return None;
            };
            module
                .global_declarations
                .functions
                .iter()
                .rev()
                .find(|(n, _)| n == name.as_str())
                .map(|(_, id)| *id)
        }
        _ => None,
    }
}

pub struct Plan {
    pub back: usize,
    pub head: usize,
    pub id: u32,
    pub nodes: Vec<Node>,
    pub result: usize,
}

pub enum Node {
    Index,
    Accumulator,
    Constant(f64),
    Input(usize),
    Dense(usize, u8),
    Arithmetic(Opcode, usize, usize),
    Leaf(u32, u8, Vec<usize>),
}

// Recognize a single scalar input. The returned length includes every
// definition that must be killed, even when the result reuses a register.
fn load_input(module: &BytecodeModule, code: &[Instruction], index: u16) -> Option<(Input, usize)> {
    use Opcode::*;
    let receiver = code[0].b;
    let dst = code[0].a;
    match code {
        [_, get, invoke, ..]
            if get.op == GetNamedProp
                && get.b == dst
                && invoke.op == CallMethod
                && invoke.c == 0
                && invoke.b == dst
                && dst.checked_add(1) == Some(get.a) =>
        {
            Some((
                Input::Method {
                    receiver,
                    key: get.c,
                },
                3,
            ))
        }
        [_, get, ..] if get.op == GetNamedProp && get.b == dst => Some((
            Input::Field {
                receiver,
                key: get.c,
            },
            2,
        )),
        [_, i, k, op, get, ..]
            if i.op == LdaLocal
                && i.b == index
                && i.a != dst
                && k.op == LdaConst
                && k.a != dst
                && k.a != i.a
                && op.op == BitAnd
                && op.b == i.a
                && op.c == k.a
                && op.a != dst
                && get.op == GetProp
                && get.b == dst
                && get.c == op.a =>
        {
            let ValueData::Integer(mask) = module.constants.get(k.b).data() else {
                return None;
            };
            let mask = u8::try_from(*mask).ok()?;
            (usize::from(mask) < MAX_INPUTS).then_some((Input::Dense { receiver, mask }, 5))
        }
        _ => Some((Input::Local(receiver), 1)),
    }
}

/// Analyze a verified loop, including its final backward jump. The caller
/// must check the live bindings and callable identities before using it.
pub fn analyze(
    module: &BytecodeModule,
    code: &[Instruction],
    head: usize,
    id: u32,
) -> Option<(Plan, Region)> {
    use Opcode::*;
    if !(12..=33).contains(&code.len()) {
        return None;
    }
    let back = head + code.len() - 1;
    if !fusion::local_branch(code)
        || code[3].op != JumpIfFalse
        || code[3].a as usize != back + 1
        || code[code.len() - 1].op != Jump
        || code[code.len() - 1].a as usize != head
        || (code[1].op == LdaLocal && code[0].b == code[1].b)
    {
        return None;
    }
    let update = code.len() - 5;
    let index = code[0].b;
    if code[update].a != code[0].a
        || code[update].b != index
        || !matches!(
            (fusion::local_update(&code[update..]), code[2].op),
            (Some(true), Lt | Le) | (Some(false), Gt | Ge)
        )
    {
        return None;
    }
    let store = code[update - 1];
    let mut nodes = vec![Node::Index, Node::Accumulator];
    let mut inputs = Vec::new();
    let mut call = None;
    let (destination, result) = if store.op == StaLocal {
        let acc = store.a;
        if index == acc || (code[1].op == LdaLocal && code[1].b == acc) {
            return None;
        }
        let result = expression(module, code, head, acc, &mut nodes, &mut inputs, &mut call)?;
        (Destination::Local(acc), result)
    } else {
        // The only heap write is to the exact same own data slot read
        // earlier in this trip. Nothing else in this loop can observe it.
        let [obj, key, base, get, k, op, set] = &code[4..update] else {
            return None;
        };
        if !fusion::field_update(&code[7..])
            || obj.op != LdaLocal
            || obj.b == index
            || key.op != LdaConst
            || base.op != LdaLocal
            || base.b != obj.b
            || obj.a == key.a
            || obj.a == base.a
            || key.a == base.a
            || get.b != base.a
            || key.b != get.c
            || set.a != obj.a
            || set.b != key.a
            || !matches!(set.op, SetProp | SetPropStrict)
        {
            return None;
        }
        nodes.push(Node::Constant(number(module.constants.get(k.b))?));
        nodes.push(Node::Arithmetic(op.op, 1, 2));
        (
            Destination::Field {
                receiver: obj.b,
                key: key.b,
            },
            3,
        )
    };
    Some((
        Plan {
            head,
            back,
            id,
            nodes,
            result,
        },
        Region {
            head,
            back,
            destination,
            inputs: inputs.into_boxed_slice(),
            call,
        },
    ))
}

fn expression(
    module: &BytecodeModule,
    code: &[Instruction],
    head: usize,
    acc: u16,
    nodes: &mut Vec<Node>,
    inputs: &mut Vec<Input>,
    call: &mut Option<(u32, Callee)>,
) -> Option<usize> {
    use Opcode::*;
    let index = code[0].b;
    let update = code.len() - 5;
    let store = code[update - 1];
    // Start with no known registers. Every read must be dominated by a
    // definition in this trip. This also permits arbitrary register reuse.
    let mut values: Vec<(u16, usize)> = Vec::new();
    let mut global: Option<Instruction> = None;
    let mut pc = 4;
    let mut slot = 0;
    while pc < update - 1 {
        let i = code[pc];
        let first = pc;
        let read = |r| values.iter().rev().find(|(reg, _)| *reg == r).map(|p| p.1);
        let mut dst = i.a;
        let node = match i.op {
            LdaLocal if i.b == index => Some(0),
            LdaLocal if i.b == acc => Some(1),
            LdaLocal => {
                let (input, len) = load_input(module, &code[pc..update - 1], index)?;
                pc += len - 1;
                dst = code[pc].a;
                if matches!(input, Input::Method { .. }) {
                    if call.is_some() || global.is_some() {
                        return None;
                    }
                    *call = Some(((head + pc) as u32, Callee::Method));
                }
                if slot + input.width() > MAX_INPUTS {
                    return None;
                }
                let n = match input {
                    Input::Dense { mask, .. } => Node::Dense(slot, mask),
                    _ => Node::Input(slot),
                };
                slot += input.width();
                inputs.push(input);
                nodes.push(n);
                Some(nodes.len() - 1)
            }
            LdaConst => {
                nodes.push(Node::Constant(number(module.constants.get(i.b))?));
                Some(nodes.len() - 1)
            }
            Mov | Pos | ToNumeric => Some(read(i.b)?),
            Add | Sub | Mul | Div => {
                nodes.push(Node::Arithmetic(i.op, read(i.b)?, read(i.c)?));
                Some(nodes.len() - 1)
            }
            GetGlobal if global.is_none() && call.is_none() => {
                global = Some(i);
                None
            }
            Call if call.is_none() && i.c <= 4 => {
                let load = global.take()?;
                if i.b != load.a {
                    return None;
                }
                let target = target_index(module, load)?;
                let leaf = module.functions.get(target.checked_sub(1)? as usize)?;
                let steps = numeric_leaf(module, leaf);
                if steps == 0 || i.c != leaf.param_count {
                    return None;
                }
                let args = (0..i.c)
                    .map(|j| read(i.b.checked_add(1 + j)?))
                    .collect::<Option<Vec<_>>>()?;
                *call = Some((
                    (head + pc) as u32,
                    Callee::Global {
                        key: load.b,
                        index: target,
                        steps,
                    },
                ));
                nodes.push(Node::Leaf(target, steps, args));
                Some(nodes.len() - 1)
            }
            _ => return None,
        };
        if let Some(load) = global {
            // All instructions consumed here write their a register.
            if i.op != GetGlobal && code[first..=pc].iter().any(|ins| ins.a == load.a) {
                return None;
            }
        }
        // Kill all intermediate definitions, including receiver, key and callee.
        values.retain(|(reg, _)| !code[first..=pc].iter().any(|ins| ins.a == *reg));
        if let Some(n) = node {
            values.push((dst, n));
        }
        pc += 1;
    }
    if global.is_some() {
        return None;
    }
    values.iter().find(|(r, _)| *r == store.b).map(|p| p.1)
}

/// Deterministic slot order for both generated code and linked snapshots.
pub fn plans(module: &BytecodeModule, func: &BytecodeFunction) -> Vec<(Plan, Region)> {
    let mut plans = Vec::new();
    let mut candidates = 0;
    for (back, jump) in func.code.iter().enumerate() {
        let head = jump.a as usize;
        if jump.op != Opcode::Jump || head >= back || back - head > 32 {
            continue;
        }
        // Bound compilation work even for unsuccessful global target lookups.
        candidates += 1;
        if candidates > 32 {
            break;
        }
        let body = &func.code[head..=back];
        if fusion::reduction(body, head) {
            continue;
        }
        if let Some((plan, guard)) = analyze(module, body, head, plans.len() as u32) {
            plans.push((plan, guard));
            if plans.len() == 8 {
                break;
            }
        }
    }
    plans
}
