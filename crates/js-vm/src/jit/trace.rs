//! Per-CodeId feedback, kept separate from shared first-tier machine code.
//! No JS value, frame address or heap borrow survives this function.
use super::*;
use crate::CallFrame;
use js_codegen::abi::Status;
use js_codegen::jit::trace::{Kernel, Plan, Source, State, ARRAY, BOOLEAN, NUMBER, WIDEN};
use js_runtime::object::JsObject;
use js_runtime::value::{Value, ValueData};

pub(super) struct Site {
    plan: Option<Plan>,
    kernel: Option<Kernel>,
    mask: Option<u16>,
    misses: u8,
    attempts: u8,
}

fn boxed(x: f64) -> Value {
    let i = x as i32;
    if (i as f64).to_bits() == x.to_bits() {
        Value::integer(i)
    } else {
        Value::number(x)
    }
}

impl JitCache {
    pub(crate) fn trace(
        &mut self,
        slot: usize,
        frame: &mut CallFrame,
        pc: u32,
        remaining: &mut u64,
    ) -> Status {
        let f = &mut self.functions[slot];
        let Some(module) = frame.stored_module() else {
            return Status::Ok;
        };
        let site = match f.traces.iter().position(|(key, _)| *key == pc) {
            Some(i) => &mut f.traces[i].1,
            None if f.traces.len() >= 8 => return Status::Ok,
            None => {
                let plan = Plan::new(module, frame.func_index, pc as usize);
                f.traces.push((
                    pc,
                    Site {
                        plan,
                        kernel: None,
                        mask: None,
                        misses: 0,
                        attempts: 0,
                    },
                ));
                &mut f.traces.last_mut().unwrap().1
            }
        };
        if site.misses >= 2 {
            return Status::Ok;
        }
        let Some(plan) = &site.plan else {
            return Status::Ok;
        };
        if *remaining < plan.len_in_steps() as u64 * 4 {
            return Status::Ok;
        }
        let Some((mut state, arrays, observed)) = snapshot(plan, frame) else {
            if site.kernel.is_some() {
                site.misses += 1;
                return bailout(&mut f.stats);
            }
            return Status::Ok;
        };
        let code = if frame.func_index == 0 {
            &module.main.code
        } else {
            &module.functions[frame.func_index - 1].code
        };
        let bound = code[pc as usize + 1];
        let limit = if bound.op == Opcode::LdaConst {
            match module.constants.get(bound.b).data() {
                ValueData::Integer(i) => *i as f64,
                ValueData::Number(n) => *n,
                _ => return Status::Ok,
            }
        } else {
            state.locals[1]
        };
        let delta = limit - state.locals[0];
        let forward = matches!(code[pc as usize + 2].op, Opcode::Lt | Opcode::Le);
        if !delta.is_finite() || (if forward { delta } else { -delta }) < 12. {
            return Status::Ok;
        }
        f.stats.type_samples += 1;
        let Some(previous) = site.mask else {
            site.mask = Some(observed);
            frame.retry_header = pc;
            return Status::Ok;
        };
        // A numeric slot only widens. The first change drops all integer
        // assumptions so a polymorphic site cannot churn through versions.
        let mask = if previous & !observed != 0 {
            0
        } else {
            previous
        };
        if mask != previous {
            site.mask = Some(mask);
            if site.kernel.take().is_some() {
                f.stats.trace_widenings += 1;
                return bailout(&mut f.stats);
            }
        }
        if site.kernel.is_none() {
            if site.attempts >= 2 {
                return Status::Ok;
            }
            site.attempts += 1;
            let start = std::time::Instant::now();
            let compiled = plan.compile(mask);
            f.stats.compilation_time += start.elapsed();
            let Ok(kernel) = compiled else {
                f.stats.trace_compile_failures += 1;
                site.misses = 2;
                return Status::Ok;
            };
            f.stats.trace_compilations += 1;
            site.kernel = Some(kernel);
        }
        let kernel = site.kernel.as_ref().unwrap();
        state.remaining = *remaining;
        // One exclusive borrow per distinct backing store. Never hold a
        // borrow across GC, ordinary lowering, or interpreter reentry.
        let result = {
            let mut guards: Vec<_> = arrays.iter().map(|o| o.borrow_mut()).collect();
            let mut slices: Vec<_> = guards
                .iter_mut()
                .map(|o| o.elements.as_deref_mut().unwrap())
                .collect();
            kernel.run(&mut state, &mut slices)
        };
        *remaining = state.remaining;
        f.stats.trace_entries += 1;
        f.stats.trace_iterations += state.trips;
        if state.trips > 0 {
            for (i, b) in plan.bindings().iter().enumerate() {
                if b.written {
                    let Source::Local(slot) = b.source else {
                        unreachable!()
                    };
                    if !frame.locals[slot as usize].set_inline_mutable(boxed(state.locals[i])) {
                        return Status::Fault;
                    }
                }
            }
            for (i, &r) in plan.temps().iter().enumerate() {
                frame.registers[r as usize] = match state.kinds[i] {
                    0 => continue,
                    NUMBER => boxed(state.values[i]),
                    BOOLEAN => Value::boolean(state.values[i] != 0.),
                    k => Value::object(arrays[(k - ARRAY) as usize].clone()),
                }
            }
        }
        match result {
            0 => Status::Ok,
            WIDEN => {
                site.mask = Some(0);
                site.kernel = None;
                f.stats.trace_widenings += 1;
                bailout(&mut f.stats)
            }
            _ => {
                site.misses += 1;
                bailout(&mut f.stats)
            }
        }
    }
}

fn bailout(stats: &mut JitStats) -> Status {
    stats.deoptimizations += 1;
    stats.trace_deopts += 1;
    Status::Deopt
}

fn snapshot(plan: &Plan, frame: &CallFrame) -> Option<(State, Vec<JsObject>, u16)> {
    let mut state = State::default();
    let mut mask = 0u16;
    let mut objects: Vec<(usize, JsObject)> = vec![];
    for (i, b) in plan.bindings().iter().enumerate() {
        let v = match b.source {
            Source::Local(s) if b.written => frame.locals[s as usize].get_inline_mutable()?,
            Source::Local(s) => frame.locals[s as usize].get().ok()?,
            Source::Upvalue(s) => frame.upvalues[s as usize].get().ok()?,
        };
        if let Some(slot) = b.array {
            let ValueData::Object(handle) = v.data() else {
                return None;
            };
            let data = handle.borrow();
            if !data.dense_for_ic()
                || data.elements.is_none()
                || objects.iter().any(|(_, o)| JsObject::ptr_eq(handle, o))
            {
                return None;
            }
            objects.push((slot, handle.clone()));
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
    objects.sort_unstable_by_key(|(slot, _)| *slot);
    Some((state, objects.into_iter().map(|(_, o)| o).collect(), mask))
}
