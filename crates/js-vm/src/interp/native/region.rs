//! Resolve a native region's dynamic guards once per run. The region may only
//! read numeric snapshots. No VM calls, heap pointers or GC polls inside.
use super::*;
use js_codegen::abi::RegionInputs;
use js_codegen::region::{Destination, Region};

pub(super) fn prepare(
    vm: &mut Interpreter,
    action: &NativeAction,
    plan: &Region,
    pc: u32,
    remaining: &mut u64,
) -> Option<RegionInputs> {
    if pc as usize != plan.head {
        return None;
    }
    let counted::Bounds { start, end, cost } = counted::bounds(vm, plan)?;
    let mut trips = start.abs_diff(end) - 1;
    // Checking the thread-local heap is cheaper than many round trips for
    // long, pure loops. Pending work still forces the ordinary poll path.
    let skip_empty_polls = plan.call.is_some()
        && vm.dispatch_depth == 1
        && trips > 4 * POLL_INTERVAL
        && !js_runtime::gc::heap::poll_pending();
    if plan.call.is_some() && !skip_empty_polls {
        // A call and its return normally consume two GC ticks. Let the
        // next ordinary call reach the safe point with all registers live.
        if vm.dispatch_depth == 1 {
            trips = trips.min(vm.poll_countdown.saturating_sub(1) / 2);
            if trips < 2 {
                vm.top().retry_header = pc;
                return None;
            }
        }
    }
    // Reserve the final ordinary trip and four header PCs, less the
    // load already charged. A shorter budget retains the exact failure PC.
    if *remaining < cost * (u64::from(trips) + 1) + 3 {
        return None;
    }
    let stop = if start < end {
        start.checked_add_unsigned(trips)?
    } else {
        start.checked_sub_unsigned(trips)?
    };
    let (input, target) = counted::snapshot(vm, plan, start, stop)?;
    // The last fallible check requires an installed call target. Compilation
    // heat, activation counts and caller hits are committed together.
    let field_update = matches!(plan.destination, Destination::Field { .. });
    let installed = match action {
        #[cfg(feature = "jit")]
        NativeAction::ResumeJit(slot, _) => vm.persistent.borrow_mut().jit.enter_region(
            *slot,
            target,
            u64::from(trips),
            field_update,
        ),
        #[cfg(feature = "jit")]
        NativeAction::SelectJit => None,
        #[cfg(feature = "aot")]
        NativeAction::Linked { slot, .. } => {
            let linked = vm.linked.as_mut()?;
            if let Some((site, index)) = target {
                let code = vm.frames.last()?.code_id();
                let Some(callee) = linked.sites[*slot].installed(site, code, index) else {
                    vm.top().retry_header = pc;
                    return None;
                };
                linked.sites[*slot].stats.hits += 1;
                linked.optimizations[callee].inlined_calls += u64::from(trips);
            }
            let stats = &mut linked.optimizations[*slot];
            if field_update {
                stats.field_updates += u64::from(trips);
            }
            stats.loop_iterations += u64::from(trips);
            Some(())
        }
    };
    if installed.is_none() {
        vm.top().retry_header = pc;
        return None;
    }
    if skip_empty_polls {
        vm.poll_countdown = 1;
    } else if target.is_some() && vm.dispatch_depth == 1 {
        vm.poll_countdown -= 2 * trips;
    }
    // The header's first instruction has already been charged.
    *remaining -= cost * u64::from(trips) - 1;
    Some(input)
}
