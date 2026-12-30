//! Elide the arguments object and the builtin call for a forwarding method.
//! Only a terminal, already optimized target can consume the borrowed slice.
use super::*;
pub(super) use crate::interp::Forward;

impl Forward {
    fn method(self, input: &Inputs<'_>) -> Option<Value> {
        let ValueData::Object(handle) = input.this.data() else {
            return None;
        };
        let name = string(input.module.constants.get(self.key))?;
        let obj = handle.borrow();
        if !obj.plain_for_ic() {
            return None;
        }
        if let Some(desc) = obj.properties.get(name) {
            return data(desc);
        }
        let ValueData::Object(parent) = obj.proto.as_ref()?.data() else {
            return None;
        };
        let proto = parent.borrow();
        if !proto.plain_for_ic() {
            return None;
        }
        data(proto.properties.get(name)?)
    }

    pub(super) fn run(
        self,
        jit: &mut JitCache,
        wrapper: usize,
        input: Inputs<'_>,
    ) -> Option<(Completed, u32)> {
        if !input.direct || !input.allow_inline || input.args.len() > 1_000_000 {
            return None;
        }
        let method = self.method(&input)?;
        let target = method.as_function()?;
        if !ordinary_target(input.frame, &target, input.realm)
            || target.this_cell.is_some()
            || !target.with_environments.is_empty()
            || target
                .dynamic_environments
                .iter()
                .any(|env| !env.borrow().is_empty())
        {
            return None;
        }
        let apply = {
            // Require an unshadowed data method on the live intrinsic
            // prototype. Property lookup here must never invoke user code.
            let object = target.object.borrow();
            let proto = input.vm.function_prototype()?;
            if object.properties.get("apply").is_some()
                || !eq_strict(object.proto.clone()?, proto.clone())
            {
                return None;
            }
            let function = proto.as_function()?;
            let parent = function.object.borrow();
            data(parent.properties.get("apply")?)?
        };
        let builtin = apply.as_function()?;
        if builtin.native != Some(crate::builtins::id::FUNCTION_APPLY)
            || builtin.bound_target.is_some()
            || builtin.bound_this.is_some()
            || !builtin.bound_args.is_empty()
            || builtin.object.borrow().proxy().is_some()
            || builtin
                .object
                .borrow()
                .function_realm()
                .is_some_and(|realm| *realm != input.realm)
        {
            return None;
        }
        let slot = *jit.indices.get(&(target.code, target.id as usize))?;
        // Do not recursively forward, compile on a probe, or enter JS.
        if !matches!(jit.functions[slot].tier, Tier::Ready(_)) {
            return None;
        }
        let child = Inputs {
            remaining: input.remaining.checked_sub(self.steps)?,
            upvalues: &target.upvalues,
            allow_inline: false,
            ..input
        };
        let (mut done, ticks) = jit.optimized_call(slot, child)?;
        // No guard or fallible operation after the child commits.
        debug_assert_eq!(ticks, 0);
        let inner = &mut jit.functions[slot].stats;
        inner.native_entries += 1;
        inner.calls += 1;
        inner.heat += 1;
        let stats = &mut jit.functions[wrapper].stats;
        stats.forwarded_calls += 1;
        stats.frame_elisions += 1;
        if !self.return_value {
            done.result = Value::undefined();
        }
        done.steps += self.steps;
        done.pc = self.steps as usize - 1;
        // One builtin call and the forwarded call/return pair.
        Some((done, 3))
    }
}
