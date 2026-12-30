//! Guard and commit one callback-free native trace. A numeric store only
//! replaces a number in a dense array, so no GC write barrier is needed.
use crate::CallFrame;
use js_bytecode::trace::{Plan, Source, State, ARRAY, ARRAYS, BOOLEAN, INDEX_KEY, NUMBER};
#[cfg(any(feature = "jit", feature = "aot"))]
use js_codegen::{abi::Status, trace::Kernel};
use js_runtime::object::JsObject;
use js_runtime::value::{Value, ValueData};
use smallvec::SmallVec;

pub(crate) fn boxed(x: f64) -> Value {
    let i = x as i32;
    if (i as f64).to_bits() == x.to_bits() {
        Value::integer(i)
    } else {
        Value::number(x)
    }
}

#[derive(Default)]
pub(crate) struct Arrays {
    pub(crate) objects: SmallVec<[JsObject; ARRAYS]>,
    pub(crate) slots: [usize; ARRAYS],
    writable: [bool; ARRAYS],
}

impl Arrays {
    fn bind(&mut self, slot: usize, handle: &JsObject, write: bool) -> Option<()> {
        let index = self
            .objects
            .iter()
            .position(|o| JsObject::ptr_eq(handle, o));
        let index = match index {
            Some(i) if write || self.writable[i] => return None,
            Some(i) => i,
            None => {
                let data = handle.borrow();
                if !data.dense_for_ic() || data.elements.is_none() {
                    return None;
                }
                let i = self.objects.len();
                self.writable[i] = write;
                self.objects.push(handle.clone());
                i
            }
        };
        self.slots[slot] = index;
        Some(())
    }
}

pub(crate) fn snapshot(plan: &Plan, frame: &CallFrame) -> Option<(State, Arrays, u32)> {
    let mut state = State::default();
    let mut mask = 0u32;
    let mut arrays = Arrays::default();
    for (i, b) in plan.bindings().iter().enumerate() {
        let v = match b.source {
            Source::Local(s) if b.written => frame.locals[s as usize].get_inline_mutable()?,
            Source::Local(s) => frame.locals[s as usize].get().ok()?,
            Source::Upvalue(s) => frame.upvalues[s as usize].get().ok()?,
        };
        // Already checked mutability and initialization. An unconditional
        // first write makes the previous value (often undefined) irrelevant.
        if b.overwritten {
            continue;
        }
        if let Some(slot) = b.array {
            let ValueData::Object(handle) = v.data() else {
                return None;
            };
            arrays.bind(slot, handle, plan.writes_array(slot))?;
        } else {
            state.locals[i] = match v.data() {
                ValueData::Integer(n) => {
                    mask |= 1 << i;
                    f64::from(*n)
                }
                ValueData::Number(n) => *n,
                _ => return None,
            };
        }
    }
    Some((state, arrays, mask))
}

#[cfg(any(feature = "jit", feature = "aot"))]
pub(crate) fn execute(
    plan: &Plan,
    kernel: &Kernel,
    frame: &mut CallFrame,
    state: &mut State,
    arrays: &Arrays,
) -> Result<u32, Status> {
    // One exclusive borrow per distinct backing store. Never hold a
    // borrow across GC, ordinary lowering, or interpreter reentry.
    let result = {
        let mut guards: SmallVec<[_; ARRAYS]> =
            arrays.objects.iter().map(|o| o.borrow_mut()).collect();
        let mut slices: SmallVec<[_; ARRAYS]> = guards
            .iter_mut()
            .map(|o| o.elements.as_deref_mut().unwrap())
            .collect();
        kernel.run_mapped(state, &mut slices, &arrays.slots)
    };
    commit(plan, frame, state, arrays).ok_or(Status::Fault)?;
    Ok(result)
}

pub(crate) fn commit(
    plan: &Plan,
    frame: &mut CallFrame,
    state: &State,
    arrays: &Arrays,
) -> Option<()> {
    if state.trips > 0 {
        for (i, b) in plan.bindings().iter().enumerate() {
            if b.written {
                let Source::Local(slot) = b.source else {
                    unreachable!()
                };
                if !frame.locals[slot as usize].set_inline_mutable(boxed(state.locals[i])) {
                    return None;
                }
            }
        }
        let mut restore = plan.restore_mask();
        while restore != 0 {
            let i = restore.trailing_zeros() as usize;
            restore &= restore - 1;
            let r = plan.temps()[i];
            frame.registers[r as usize] = match state.kinds[i] {
                0 => continue,
                NUMBER => boxed(state.values[i]),
                BOOLEAN => Value::boolean(state.values[i] != 0.),
                INDEX_KEY => Value::integer(state.values[i] as i32),
                k => Value::object(arrays.objects[arrays.slots[(k - ARRAY) as usize]].clone()),
            }
        }
        // Keys are canonical dense indices. Restore the last completed
        // trip's member references, even if a later trip failed.
        for (i, &id) in plan.refs().iter().enumerate() {
            let id = id as usize;
            if frame.member_keys.len() <= id {
                frame.member_keys.resize(id + 1, Value::undefined());
            }
            frame.member_keys[id] = Value::integer(state.values[plan.temps().len() + i] as i32);
        }
    }
    Some(())
}

#[cfg(feature = "aot")]
pub(crate) struct LinkedLoop {
    pub head: u32,
    pub plan: js_codegen::trace::Plan,
    pub kernel: Kernel,
}

#[cfg(feature = "aot")]
impl LinkedLoop {
    pub fn run(
        &self,
        frame: &mut CallFrame,
        remaining: &mut u64,
        stats: &mut crate::OptimizationStats,
    ) -> Status {
        if *remaining < self.plan.len_in_steps() as u64 * 4 {
            return Status::Ok;
        }
        let Some((mut state, arrays, mask)) = snapshot(&self.plan, frame) else {
            return Status::Ok;
        };
        if mask & 1 == 0 || !self.plan.long_enough(&state, 12.) {
            return Status::Ok;
        }
        state.remaining = *remaining;
        let Ok(reason) = execute(&self.plan, &self.kernel, frame, &mut state, &arrays) else {
            return Status::Fault;
        };
        *remaining = state.remaining;
        stats.trace_entries += 1;
        stats.trace_iterations += state.trips;
        stats.trace_stores += state.trips * u64::from(self.plan.stores_per_trip());
        stats.trace_exits += u64::from(reason != 0);
        // The normal linked body continues at the already charged header.
        // The snapshot contains only completed trips, including on a miss.
        Status::Ok
    }
}
