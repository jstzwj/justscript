//! A successful LoopStep has already charged its update and the following
//! test. Run only full body-to-body trips, preserving the final ordinary one.
use super::*;

impl FrameHost<'_> {
    pub(super) fn fold_loop(
        &mut self,
        back: usize,
        head: usize,
        remaining: &mut u64,
    ) -> Option<()> {
        let action = self.action?;
        let vm = &mut *self.vm;
        let frame = vm.frames.last()?;
        let module = frame.share_code(frame.code_id())?;
        let code = &func_ref(&module, frame.func_index).code[head..=back];
        let plan = fold::Plan::new(code, head)?;
        if vm.dispatch_depth == 1 && js_runtime::gc::heap::poll_pending() {
            return None;
        }
        let done = plan.run(vm, *remaining)?;
        match action {
            #[cfg(feature = "jit")]
            NativeAction::ResumeJit(slot, _) => {
                vm.persistent.borrow_mut().jit.enter_fold(
                    *slot,
                    &done.calls,
                    done.trips,
                    done.branches,
                )?;
            }
            #[cfg(feature = "jit")]
            NativeAction::SelectJit => return None,
            #[cfg(feature = "aot")]
            NativeAction::Linked { slot, .. } => {
                let base = slot.checked_sub(frame.func_index)?;
                let linked = vm.linked.as_mut()?;
                for (call, _) in &done.calls {
                    if call.construct {
                        linked.optimizations.get(base + call.callee)?;
                        continue;
                    }
                    let installed = linked.sites[base + call.caller].installed(
                        call.pc,
                        frame.code_id(),
                        call.callee,
                    )?;
                    if base + call.callee != installed {
                        return None;
                    }
                }
                for (call, count) in &done.calls {
                    if call.construct {
                        linked.optimizations[base + call.caller].elided_allocations += count;
                    } else {
                        linked.sites[base + call.caller].stats.hits += count;
                    }
                    linked.optimizations[base + call.callee].inlined_calls += count;
                }
                linked.optimizations[*slot].fold_iterations += done.trips;
                linked.optimizations[*slot].integer_branches += done.branches;
            }
        }
        // No failures or GC between reading the inputs and publishing all
        // local effects. The following body sees its own header registers.
        done.commit(vm);
        *remaining -= done.steps;
        let jumped = fusion::commit_branch(&mut vm.top().registers, code, done.stop, done.limit);
        debug_assert!(!jumped);
        if vm.dispatch_depth == 1 && !done.calls.is_empty() {
            vm.poll_countdown = 1;
        }
        Some(())
    }
}
