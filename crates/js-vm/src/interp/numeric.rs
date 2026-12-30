//! Interpret counted loops as a compact sequence of numeric
//! operations. There is no executable memory, machine code or VM reentry.
//! Each operation has a distinct destination. Loads, moves and assignments
//! become references to their reaching definitions.
use super::*;
use crate::trace::{commit, snapshot, Arrays};
use js_bytecode::trace::{Plan, State, ARRAY, BOOLEAN, INDEX_KEY, NUMBER, SLOTS, TEMPS};
use smallvec::SmallVec;
mod flow;
mod strips;
use strips::Strips;

// A loop has at most 144 instructions plus its live bindings. A byte names
// a slot, so all accesses to the work array are in range by construction.
type Values = [f64; 256];

#[derive(Clone, Copy, Default)]
struct Input {
    slot: u8,
    kind: u32,
}

impl Input {
    fn number(slot: u8) -> Self {
        Input { slot, kind: NUMBER }
    }
    fn expect(self, kind: u32) -> Option<u8> {
        (self.kind == kind).then_some(self.slot)
    }
}

#[derive(Clone, Copy)]
struct Op {
    op: Opcode,
    a: u8,
    b: u8,
    c: u8,
}

struct Recipe {
    ops: Vec<Op>,
    constants: Vec<(u8, f64)>,
    outputs: Vec<(u8, u8)>,
    writes: SmallVec<[(u8, u8, u8); 2]>,
    restore: SmallVec<[(usize, Input); 2]>,
    strips: Option<Strips>,
    branched: bool,
}

impl Recipe {
    fn new(plan: &Plan) -> Option<Self> {
        use Opcode::*;
        let mut locals: [u8; SLOTS] = std::array::from_fn(|i| i as u8);
        let mut flow = flow::Flow::new(plan);
        let mut result = Self {
            ops: Vec::with_capacity(plan.code.len()),
            constants: vec![],
            outputs: vec![],
            writes: SmallVec::new(),
            restore: SmallVec::new(),
            strips: None,
            branched: flow.is_some(),
        };
        let regs = &mut [Input::default(); TEMPS];
        let refs = plan.temps.len();
        for (pc, step) in plan.code.iter().enumerate() {
            if let Some(flow) = &mut flow {
                if !flow.enter(pc, result.ops.len(), &mut locals, regs)? {
                    continue;
                }
            }
            let i = step.ins;
            let dst = u8::try_from(SLOTS + pc).ok()?;
            let slot = step.slot;
            let num = |r: u16| regs[r as usize].expect(NUMBER);
            let push = |op, b, c| Op { op, a: dst, b, c };
            let value = match i.op {
                Jump if pc + 1 == plan.code.len() => break,
                JumpIfFalse if pc == plan.test => {
                    regs[i.b as usize].expect(BOOLEAN)?;
                    continue;
                }
                Lt | Le | Gt | Ge if pc + 1 == plan.test => {
                    // The trip count is checked against live integer bounds.
                    num(i.b)?;
                    num(i.c)?;
                    result.constants.push((dst, 1.));
                    Input {
                        slot: dst,
                        kind: BOOLEAN,
                    }
                }
                Jump | JumpIfFalse | JumpIfTrue => {
                    let cond = if i.op == Jump {
                        Input::default()
                    } else {
                        regs[i.b as usize]
                    };
                    result.ops.push(flow.as_mut()?.edge(
                        pc,
                        i.op,
                        i.a as usize,
                        cond,
                        locals,
                        regs,
                    )?);
                    continue;
                }
                Lt | Le | Gt | Ge | StrictEq | Eq if flow.is_some() => {
                    result.ops.push(push(i.op, num(i.b)?, num(i.c)?));
                    Input {
                        slot: dst,
                        kind: BOOLEAN,
                    }
                }
                LdaLocal | LdaUpvalue => Input {
                    slot: locals[slot],
                    kind: plan.bindings[slot]
                        .array
                        .map_or(NUMBER, |k| ARRAY + k as u32),
                },
                StaLocal => {
                    locals[slot] = num(i.b)?;
                    continue;
                }
                LdaConst => {
                    result.constants.push((dst, step.constant));
                    Input::number(dst)
                }
                PrepareMemberRef => {
                    regs[refs + i.a as usize] = Input {
                        slot: num(i.b)?,
                        kind: INDEX_KEY,
                    };
                    continue;
                }
                LdaRefKey => {
                    let key = regs[refs + i.b as usize];
                    key.expect(INDEX_KEY)?;
                    key
                }
                GetProp | GetMemberRef => {
                    regs[i.b as usize].expect(ARRAY + slot as u32)?;
                    let key = if i.op == GetProp {
                        num(i.c)?
                    } else {
                        regs[refs + i.c as usize].expect(INDEX_KEY)?
                    };
                    result.ops.push(push(GetProp, slot as u8, key));
                    Input::number(dst)
                }
                SetProp | SetPropStrict => {
                    regs[i.a as usize].expect(ARRAY + slot as u32)?;
                    let kind = if plan.code[pc - 1].ins.op == LdaRefKey {
                        INDEX_KEY
                    } else {
                        NUMBER
                    };
                    let key = regs[i.b as usize].expect(kind)?;
                    result.writes.push((slot as u8, key, num(i.c)?));
                    continue;
                }
                Mov | Pos | ToNumeric => Input::number(num(i.b)?),
                Neg | Inc | Dec | BitNot => {
                    result.ops.push(push(i.op, num(i.b)?, 0));
                    Input::number(dst)
                }
                Add | Sub | Mul | Div | BitAnd | BitOr | BitXor | Shl | Shr | Ushr => {
                    result.ops.push(push(i.op, num(i.b)?, num(i.c)?));
                    Input::number(dst)
                }
                _ => return None,
            };
            regs[i.a as usize] = value;
        }
        for (i, binding) in plan.bindings.iter().enumerate() {
            if binding.written {
                result.outputs.push((i as u8, locals[i]));
            }
        }
        for (i, input) in regs.iter_mut().enumerate().take(refs + plan.refs.len()) {
            if plan.restore_slot(i) {
                result.restore.push((i, *input));
            } else {
                // Unobservable conflicts at a join do not require a copy.
                *input = Input::default();
            }
        }
        if let Some(flow) = flow {
            flow.finish(regs, &mut result.ops)?;
        } else {
            result.strips = Strips::new(&result, plan);
        }
        Some(result)
    }

    #[inline(always)]
    fn trip<const BRANCH: bool>(
        &self,
        values: &mut Values,
        slices: &mut [&mut [Value]],
        arrays: &Arrays,
    ) -> Option<u64> {
        use Opcode::*;
        let mut pc = 0;
        let mut skipped = 0;
        while let Some(&Op { op, a, b, c }) = self.ops.get(pc) {
            pc += 1;
            let x = values[b as usize];
            let y = values[c as usize];
            values[a as usize] = match op {
                Jump | JumpIfTrue | JumpIfFalse if BRANCH => {
                    let truthy = x != 0. && !x.is_nan();
                    if op == Jump || (op == JumpIfTrue) == truthy {
                        pc = a as usize;
                        skipped += u64::from(c);
                    }
                    continue;
                }
                Mov if BRANCH => x,
                Lt if BRANCH => (x < y) as u8 as f64,
                Le if BRANCH => (x <= y) as u8 as f64,
                Gt if BRANCH => (x > y) as u8 as f64,
                Ge if BRANCH => (x >= y) as u8 as f64,
                Eq | StrictEq if BRANCH => (x == y) as u8 as f64,
                Add => x + y,
                Sub => x - y,
                Mul => x * y,
                Div => x / y,
                Neg => -x,
                Inc => x + 1.,
                Dec => x - 1.,
                GetProp => {
                    let index = index(y)?;
                    let v = slices[arrays.slots[b as usize]].get(index)?;
                    match v.data() {
                        ValueData::Integer(n) => f64::from(*n),
                        ValueData::Number(n) => *n,
                        _ => return None,
                    }
                }
                BitAnd => f64::from(word(x) & word(y)),
                BitOr => f64::from(word(x) | word(y)),
                BitXor => f64::from(word(x) ^ word(y)),
                BitNot => f64::from(!word(x)),
                Shl => f64::from(word(x).wrapping_shl(word(y) as u32)),
                Shr => f64::from(word(x).wrapping_shr(word(y) as u32)),
                Ushr => f64::from((word(x) as u32).wrapping_shr(word(y) as u32)),
                _ => unreachable!(),
            };
        }
        // Resolve both destinations before touching either. Aliases with a
        // writer and reads after a write were rejected by snapshot and Plan.
        let mut destinations = [(0, 0, 0.); 2];
        for (&(array, key, value), dst) in self.writes.iter().zip(&mut destinations) {
            let slot = arrays.slots[array as usize];
            let k = index(values[key as usize])?;
            if !slices[slot]
                .get(k)
                .is_some_and(js_bytecode::fusion::is_number)
            {
                return None;
            }
            *dst = (slot, k, values[value as usize]);
        }
        for &(array, key, value) in &destinations[..self.writes.len()] {
            slices[array][key] = crate::trace::boxed(value);
        }
        Some(skipped)
    }

    fn run<const BRANCH: bool>(&self, state: &mut State, arrays: &Arrays, trips: u32) -> u64 {
        let mut guards: SmallVec<[_; 4]> = arrays.objects.iter().map(|o| o.borrow_mut()).collect();
        let mut slices: SmallVec<[_; 4]> = guards
            .iter_mut()
            .map(|o| o.elements.as_deref_mut().unwrap())
            .collect();
        if let Some(strips) = &self.strips {
            strips.run(self, state, arrays, &mut slices, trips);
        }
        let before = state.trips;
        let trips = trips - before as u32;
        if trips == 0 {
            return 0;
        }
        let mut values = [0.; 256];
        values[..SLOTS].copy_from_slice(&state.locals);
        for &(i, x) in &self.constants {
            values[i as usize] = x;
        }
        // The previous successful trip stays live if a later guard fails.
        let mut previous = values;
        let (mut current, mut last) = (&mut values, &mut previous);
        let mut skipped = 0;
        for _ in 0..trips {
            let Some(saved) = self.trip::<BRANCH>(current, &mut slices, arrays) else {
                break;
            };
            skipped += saved;
            state.trips += 1;
            for &(dst, src) in &self.outputs {
                last[dst as usize] = current[src as usize];
            }
            std::mem::swap(&mut current, &mut last);
        }
        if state.trips > before {
            for &(dst, src) in &self.outputs {
                state.locals[dst as usize] = last[src as usize];
            }
            for &(i, reg) in &self.restore {
                state.kinds[i] = reg.kind;
                state.values[i] = last[reg.slot as usize];
            }
        }
        skipped
    }
}

#[inline(always)]
fn word(x: f64) -> i32 {
    number_word(x) as i32
}

#[inline(always)]
fn index(x: f64) -> Option<usize> {
    let i = x as i32;
    (i >= 0 && x == f64::from(i)).then_some(i as usize)
}

fn trips(plan: &Plan, state: &State) -> Option<u32> {
    let bound = &plan.code[plan.test - 2];
    let limit = if bound.ins.op == Opcode::LdaConst {
        bound.constant
    } else {
        if bound.slot == 0 {
            return None;
        }
        state.locals[bound.slot]
    };
    let integer = |n: f64| (f64::from(n as i32) == n).then_some(n as i32);
    let start = integer(state.locals[0])?;
    let limit = integer(limit)?;
    let (end, forward) = match plan.code[plan.test - 1].ins.op {
        Opcode::Lt => (limit, true),
        Opcode::Le => (limit.checked_add(1)?, true),
        Opcode::Gt => (limit, false),
        Opcode::Ge => (limit.checked_sub(1)?, false),
        _ => return None,
    };
    let distance = start.abs_diff(end);
    if (start < end) != forward || distance < 6 {
        return None;
    }
    // A prefix update runs once more on exit. Retain the final successful
    // iteration and the entire failing test in the ordinary interpreter.
    Some(distance - 1 - u32::from(plan.test == 6))
}

pub(super) struct Loop {
    plan: Plan,
    recipe: Recipe,
}

impl Loop {
    pub fn new(frame: &CallFrame, back: usize) -> Option<Self> {
        let plan = Plan::new(frame.stored_module()?, frame.func_index, frame.pc)?;
        if frame.pc + plan.len_in_steps() != back + 1 {
            return None;
        }
        let recipe = Recipe::new(&plan)?;
        Some(Self { plan, recipe })
    }

    pub fn run(&self, frame: &mut CallFrame, budget: u64) -> Option<u64> {
        let plan = &self.plan;
        let cost = plan.len_in_steps() as u64;
        if cost * 4 > budget {
            return None;
        }
        let (mut state, arrays, _) = snapshot(plan, frame)?;
        let count = trips(plan, &state)?;
        if cost * u64::from(count) > budget {
            return None;
        }
        let skipped = if self.recipe.branched {
            self.recipe.run::<true>(&mut state, &arrays, count)
        } else {
            self.recipe.run::<false>(&mut state, &arrays, count)
        };
        if state.trips == 0 {
            return None;
        }
        // Guarded mutable cells stay live until this point with no reentry.
        commit(plan, frame, &state, &arrays).expect("numeric batch destinations");
        Some(cost * state.trips - skipped)
    }
}
