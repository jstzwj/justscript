//! Per-CodeId feedback, kept separate from shared first-tier machine code.
//! No JS value, frame address or heap borrow survives this function.
use super::*;
use crate::trace::{execute, snapshot};
use crate::CallFrame;
use js_codegen::abi::Status;
use js_codegen::trace::{Kernel, Plan, WIDEN};

pub(super) struct Site {
    plan: Option<Plan>,
    kernel: Option<Kernel>,
    mask: Option<u32>,
    misses: u8,
    attempts: u8,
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
        if !plan.long_enough(&state, if site.kernel.is_some() { 3. } else { 12. }) {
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
        let Ok(result) = execute(plan, kernel, frame, &mut state, &arrays) else {
            return Status::Fault;
        };
        *remaining = state.remaining;
        f.stats.trace_entries += 1;
        f.stats.trace_iterations += state.trips;
        f.stats.trace_stores += state.trips * u64::from(plan.stores_per_trip());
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
