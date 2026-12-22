//! Prove a complete counted loop before moving checks out of the back edge.
//! Emit one ordered floating-point dataflow graph, with no VM calls inside.
use super::*;
use crate::region::{Callee, Destination, Input, Region, MAX_INPUTS};
use js_bytecode::fusion::{self, numeric_leaf};
use js_runtime::value::ValueData;

pub(super) struct Plan {
    back: usize,
    pub head: usize,
    id: u32,
    nodes: Vec<Node>,
    result: usize,
}

enum Node {
    Index,
    Accumulator,
    Constant(f64),
    Input(usize),
    Dense(usize, u8),
    Arithmetic(Opcode, usize, usize),
    Leaf(u32, u8, Vec<usize>),
}

pub(super) fn plans(
    module: &BytecodeModule,
    func: &BytecodeFunction,
    regions: Option<&mut Vec<Region>>,
) -> Vec<Plan> {
    let mut plans = Vec::new();
    let Some(regions) = regions else { return plans };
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
        if let Some((plan, guard)) =
            analyze(module, &func.code[head..=back], head, regions.len() as u32)
        {
            regions.push(guard);
            plans.push(plan);
            if plans.len() == 8 {
                break;
            }
        }
    }
    plans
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

fn analyze(
    module: &BytecodeModule,
    code: &[Instruction],
    head: usize,
    id: u32,
) -> Option<(Plan, Region)> {
    use Opcode::*;
    let back = head + code.len() - 1;
    if code.len() < 12
        || !fusion::local_branch(code)
        || code[3].op != JumpIfFalse
        || code[3].a as usize != back + 1
        || fusion::reduction(code, head)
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
                let target = inline::target_index(module, load)?;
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

impl Emitter<'_> {
    pub(super) fn emit_region(&mut self, module: &BytecodeModule, plan: &Plan) {
        let zero = self.constant(0);
        let status = self.call_packed(Request::BeginRegion, plan.id, zero);
        let slow = self.guard(status);
        let data = offset_of!(Scratch, inputs) as i32;
        let slots = offset_of!(Scratch, region_values) as i32;
        let mut load = |ty, off| self.b.ins().load(ty, MemFlags::new(), self.scratch, off);
        let first = load(I32, data + offset_of!(crate::abi::LoopInputs, start) as i32);
        let stop = load(I32, data + offset_of!(crate::abi::LoopInputs, stop) as i32);
        let initial = load(
            F64,
            data + offset_of!(crate::abi::LoopInputs, accumulator) as i32,
        );
        let mut values = vec![initial; plan.nodes.len()];
        for (n, node) in plan.nodes.iter().enumerate() {
            if let Node::Input(slot) = node {
                values[n] = load(F64, slots + (*slot as i32) * 8);
            }
        }
        let body = self.b.create_block();
        let done = self.b.create_block();
        let index = self.b.append_block_param(body, I32);
        let acc = self.b.append_block_param(body, F64);
        self.b.ins().jump(body, &[first, initial]);
        self.b.switch_to_block(body);
        for (n, node) in plan.nodes.iter().enumerate() {
            values[n] = match *node {
                Node::Index => self.b.ins().fcvt_from_sint(F64, index),
                Node::Accumulator => acc,
                Node::Constant(value) => self.b.ins().f64const(Ieee64::with_bits(value.to_bits())),
                Node::Input(_) => continue,
                Node::Arithmetic(op, x, y) => self.arithmetic(op, values[x], values[y]),
                Node::Leaf(target, steps, ref args) => {
                    let args: Vec<_> = args.iter().map(|&i| values[i]).collect();
                    self.numeric_leaf(module, target, steps, &args)
                }
                Node::Dense(base, mask) => {
                    // The constant mask bounds the load within the scalar
                    // snapshot. Machine code never receives an array pointer.
                    let key = self.b.ins().band_imm(index, i64::from(mask));
                    let ptr = self.b.func.dfg.value_type(self.scratch);
                    let wide = if ptr == I32 {
                        key
                    } else {
                        self.b.ins().uextend(ptr, key)
                    };
                    let off = self.b.ins().ishl_imm(wide, 3);
                    let addr = self.b.ins().iadd(self.scratch, off);
                    self.b
                        .ins()
                        .load(F64, MemFlags::new(), addr, slots + base as i32 * 8)
                }
            }
        }
        let result = values[plan.result];
        let delta = if self.code[plan.back - 2].op == Opcode::Inc {
            1
        } else {
            -1
        };
        let next = self.b.ins().iadd_imm(index, delta);
        let more = self.b.ins().icmp(IntCC::NotEqual, next, stop);
        self.b.ins().brif(more, body, &[next, result], done, &[]);
        self.b.switch_to_block(done);
        self.b.ins().store(
            MemFlags::new(),
            result,
            self.scratch,
            data + offset_of!(crate::abi::LoopInputs, accumulator) as i32,
        );
        let zero = self.constant(0);
        let status = self.call_packed(Request::EndRegion, plan.id, zero);
        let header = self.block(plan.head);
        self.check(status, header);
        self.b.switch_to_block(slow);
    }
}
