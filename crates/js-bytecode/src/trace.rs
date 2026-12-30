//! Verified numeric loops. Bindings and registers are remapped to compact
//! indices, shared by the interpreter and both native backends.
use crate::{fusion, BytecodeModule, Instruction, Opcode};
use js_runtime::value::ValueData;

pub const SLOTS: usize = 32;
pub const TEMPS: usize = 24;
pub const ARRAYS: usize = 4;

// Return the offset of the exit test. The counter update may be in the
// condition (++i < n or --i >= n), or immediately before the back edge.
pub fn exit_test(code: &[Instruction], head: usize) -> Option<usize> {
    use Opcode::*;
    let tail = code.get(head..)?;
    let i = tail.first()?;
    let prefix = fusion::local_update(tail);
    let test = if prefix.is_some() { 6 } else { 3 };
    let bound = tail.get(test - 2)?;
    let cmp = tail.get(test - 1)?;
    let exit = tail.get(test)?;
    let end = exit.a as usize;
    if i.op != LdaLocal
        || !matches!(bound.op, LdaLocal | LdaConst | LdaUpvalue)
        || i.a == bound.a
        || cmp.b != i.a
        || cmp.c != bound.a
        || exit.op != JumpIfFalse
        || exit.b != cmp.a
        || !(head + 11..=head + 144).contains(&end)
    {
        return None;
    }
    let body = code.get(head..end)?;
    let back = body.last()?;
    if back.op != Jump || back.a as usize != head || fusion::reduction(body, head) {
        return None;
    }
    let update = body.len() - if prefix.is_some() { 1 } else { 5 };
    let increment = match prefix {
        Some(up) => up,
        None if body[update].b == i.b => fusion::local_update(&body[update..])?,
        _ => return None,
    };
    if !matches!((increment, cmp.op), (true, Lt | Le) | (false, Gt | Ge)) {
        return None;
    }
    // Both stores must dominate the back edge. The plan checks that
    // subsequent reads cannot observe an uncommitted write.
    let mut stores = 0;
    let mut furthest = 0;
    for (pc, ins) in body.iter().enumerate().take(update).skip(test + 1) {
        match ins.op {
            Jump | JumpIfFalse | JumpIfTrue
                if (head + pc + 1..=head + update).contains(&(ins.a as usize)) =>
            {
                furthest = furthest.max(ins.a as usize);
            }
            GetProp => (),
            // Only take closed reference sequences. The numeric index
            // must be prepared before any branch can skip its conversion.
            PrepareMemberRef if head + pc >= furthest => {
                let get = body[pc + 1];
                if get.op != GetMemberRef || get.c != ins.a || get.b.checked_add(1) != Some(ins.b) {
                    return None;
                }
            }
            GetMemberRef if body[pc - 1].op == PrepareMemberRef => (),
            LdaRefKey => {
                let set = body[pc + 1];
                if !matches!(set.op, SetProp | SetPropStrict) || set.b != ins.a {
                    return None;
                }
            }
            SetProp | SetPropStrict if stores < 2 && head + pc >= furthest => stores += 1,
            StaLocal if ins.a != i.b && !(bound.op == LdaLocal && bound.b == ins.a) => (),
            Mov | LdaConst | LdaLocal | LdaUpvalue | Pos | Neg | Inc | Dec | ToNumeric | Add
            | Sub | Mul | Div | BitAnd | BitOr | BitXor | Shl | Shr | Ushr | BitNot | Lt | Le
            | Gt | Ge | StrictEq | Eq => (),
            _ => return None,
        }
    }
    Some(test)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Local(u16),
    Upvalue(u16),
}

#[derive(Clone, Copy, Debug)]
pub struct Binding {
    pub source: Source,
    pub written: bool,
    /// The first use is a store executed on every completed trip.
    pub overwritten: bool,
    pub array: Option<usize>,
}

pub struct Plan {
    pub bindings: Vec<Binding>,
    pub temps: Vec<u16>,
    /// Register state required on reentry at the loop header.
    restore: u32,
    pub refs: Vec<u16>,
    pub arrays: usize,
    pub test: usize,
    pub written_arrays: [bool; ARRAYS],
    pub stores: u8,
    pub code: Vec<Op>,
}

pub struct Op {
    pub ins: Instruction,
    pub slot: usize,
    pub constant: f64,
}

pub const NUMBER: u32 = 1;
pub const BOOLEAN: u32 = 2;
pub const ARRAY: u32 = 3;
pub const INDEX_KEY: u32 = ARRAY + ARRAYS as u32;
pub const GUARD: u32 = 1;
pub const WIDEN: u32 = 2;

#[derive(Default)]
#[repr(C)]
pub struct State {
    pub remaining: u64,
    pub trips: u64,
    pub locals: [f64; SLOTS],
    pub values: [f64; TEMPS],
    pub kinds: [u32; TEMPS],
}

impl Plan {
    pub fn stores_per_trip(&self) -> u8 {
        self.stores
    }
    pub fn writes_array(&self, slot: usize) -> bool {
        self.written_arrays[slot]
    }
    pub fn bindings(&self) -> &[Binding] {
        &self.bindings
    }
    pub fn temps(&self) -> &[u16] {
        &self.temps
    }
    pub fn restore_mask(&self) -> u32 {
        self.restore & ((1 << self.temps.len()) - 1)
    }
    pub fn restore_slot(&self, i: usize) -> bool {
        i >= self.temps.len() || self.restore & (1 << i) != 0
    }
    /// Reference keys occupy the state slots following the registers.
    pub fn refs(&self) -> &[u16] {
        &self.refs
    }
    pub fn len_in_steps(&self) -> usize {
        self.code.len()
    }
    pub fn new(module: &BytecodeModule, index: usize, head: usize) -> Option<Self> {
        use Opcode::*;
        let func = if index == 0 {
            &module.main
        } else {
            module.functions.get(index - 1)?
        };
        let test = crate::trace::exit_test(&func.code, head)?;
        let body = &func.code[head..func.code[head + test].a as usize];
        let mut skipped_until = 0;

        let mut plan = Plan {
            bindings: vec![],
            temps: vec![],
            restore: u32::MAX,
            refs: vec![],
            arrays: 0,
            test,
            written_arrays: [false; ARRAYS],
            stores: 0,
            code: vec![],
        };
        // Translate bytecode operands to compact SSA indices. Dynamic checks
        // below also verify the actual reaching receiver at control-flow joins.
        for (pc, mut ins) in body.iter().copied().enumerate() {
            let mut slot = 0;
            let mut constant = 0.;
            let temp = |r: &mut u16, temps: &mut Vec<u16>| -> Option<()> {
                let i = temps.iter().position(|v| v == r).unwrap_or_else(|| {
                    temps.push(*r);
                    temps.len() - 1
                });
                *r = i as u16;
                (i < TEMPS).then_some(())
            };
            match ins.op {
                Jump | JumpIfTrue | JumpIfFalse => {
                    ins.a -= head as u16;
                    if pc != test {
                        skipped_until = skipped_until.max(ins.a as usize);
                    }
                    if ins.op != Jump {
                        temp(&mut ins.b, &mut plan.temps)?
                    }
                }
                LdaConst => {
                    constant = match module.constants.get(ins.b).data() {
                        ValueData::Integer(n) => f64::from(*n),
                        ValueData::Number(n) => *n,
                        _ => return None,
                    };
                    temp(&mut ins.a, &mut plan.temps)?;
                }
                LdaLocal | LdaUpvalue | StaLocal => {
                    let src = match ins.op {
                        LdaUpvalue => Source::Upvalue(ins.b),
                        StaLocal => Source::Local(ins.a),
                        _ => Source::Local(ins.b),
                    };
                    slot = plan
                        .bindings
                        .iter()
                        .position(|v| v.source == src)
                        .unwrap_or_else(|| {
                            plan.bindings.push(Binding {
                                source: src,
                                written: false,
                                overwritten: ins.op == StaLocal && pc >= skipped_until,
                                array: None,
                            });
                            plan.bindings.len() - 1
                        });
                    if slot >= SLOTS {
                        return None;
                    }
                    plan.bindings[slot].written |= ins.op == StaLocal;
                    temp(
                        if ins.op == StaLocal {
                            &mut ins.b
                        } else {
                            &mut ins.a
                        },
                        &mut plan.temps,
                    )?;
                }
                PrepareMemberRef => {
                    if plan.refs.contains(&ins.a) {
                        return None;
                    }
                    plan.refs.push(ins.a);
                    ins.a = (plan.refs.len() - 1) as u16;
                    temp(&mut ins.b, &mut plan.temps)?;
                }
                LdaRefKey => {
                    ins.b = plan.refs.iter().position(|r| *r == ins.b)? as u16;
                    temp(&mut ins.a, &mut plan.temps)?;
                }
                _ => {
                    if matches!(ins.op, GetProp | GetMemberRef | SetProp | SetPropStrict) {
                        let read = matches!(ins.op, GetProp | GetMemberRef);
                        let base = if read { ins.b } else { ins.a };
                        let prev = body[..pc]
                            .iter()
                            .rposition(|i| matches!(i.op, LdaLocal | LdaUpvalue) && i.a == base)?;
                        let binding = &mut plan.bindings[plan.code[prev].slot];
                        let array = *binding.array.get_or_insert_with(|| {
                            plan.arrays += 1;
                            plan.arrays - 1
                        });
                        if array >= ARRAYS {
                            return None;
                        }
                        // snapshot() rejects aliases involving writes.
                        // Within one array reject read-after-write, even if
                        // the indices look different at compile time.
                        if read {
                            if plan.written_arrays[array] {
                                return None;
                            }
                        } else {
                            plan.written_arrays[array] = true;
                            plan.stores += 1;
                        }
                        slot = array;
                    }
                    temp(&mut ins.a, &mut plan.temps)?;
                    temp(&mut ins.b, &mut plan.temps)?;
                    if ins.op == GetMemberRef {
                        ins.c = plan.refs.iter().position(|r| *r == ins.c)? as u16;
                    } else if !matches!(ins.op, Pos | Neg | Inc | Dec | ToNumeric | Mov | BitNot) {
                        temp(&mut ins.c, &mut plan.temps)?
                    }
                }
            }
            plan.code.push(Op {
                ins,
                slot,
                constant,
            });
        }
        if plan.temps.len() + plan.refs.len() > TEMPS
            || plan.bindings.iter().any(|v| v.array.is_some() && v.written)
        {
            return None;
        }
        // Native guards always resume at the header. A handler could
        // observe an earlier definition even before a throwing write.
        if func.handlers.is_empty() {
            plan.restore = crate::reg::live_at(&func.code, head, &plan.temps);
        }
        Some(plan)
    }

    pub fn long_enough(&self, state: &State, min: f64) -> bool {
        let bound = &self.code[self.test - 2];
        let limit = if bound.ins.op == Opcode::LdaConst {
            bound.constant
        } else {
            state.locals[bound.slot]
        };
        let delta = limit - state.locals[0];
        let forward = matches!(self.code[self.test - 1].ins.op, Opcode::Lt | Opcode::Le);
        delta.is_finite() && (if forward { delta } else { -delta }) >= min
    }
}
