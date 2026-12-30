//! A wrapper of the form `this.method.apply(this, arguments)` has only one
//! use of its implicit arguments binding. Retain the argument vector until
//! the call, after both observable property lookups. If the resolved callee
//! is not the intrinsic apply, materialize the normal exotic object first.
use super::*;
use js_bytecode::Opcode::*;

#[derive(Clone, Copy)]
pub(crate) struct Forward {
    pub(crate) key: u16,
    pub(crate) return_value: bool,
    pub(crate) steps: u64,
}

impl Forward {
    pub(crate) fn plan(module: &BytecodeModule, body: &BytecodeFunction) -> Option<Self> {
        if body.is_arrow
            || body.is_generator
            || body.is_async
            || body.is_class_constructor
            || !body.is_simple_params
            || !body.handlers.is_empty()
            || !body.eval_environments.is_empty()
        {
            return None;
        }
        let slot = body.arguments_object_slot?;
        let [this, method, apply, receiver, args, call, tail @ ..] = body.code.as_slice() else {
            return None;
        };
        // this.method.apply(this, arguments). The arguments binding has no
        // other use, and no parameter or alias can be changed beforehand.
        if this.op != LdaThis
            || method.op != GetNamedProp
            || method.b != this.a
            || apply.op != GetNamedProp
            || apply.b != method.a
            || !matches!(module.constants.get(apply.c).data(), ValueData::String(s) if s.as_str() == "apply")
            || receiver.op != LdaThis
            || args.op != LdaLocal
            || args.b != slot
            || call.op != CallMethod
            || call.c != 2
            || [method.a, apply.a, receiver.a, args.a]
                != [call.b, call.b + 1, call.b + 2, call.b + 3]
        {
            return None;
        }
        let (return_value, steps) = match tail {
            [ret, ..] if ret.op == Return && ret.a == call.a => (true, 7),
            [undef, ret, ..]
                if undef.op == LdaUndefined && ret.op == Return && ret.a == undef.a =>
            {
                (false, 8)
            }
            _ => return None,
        };
        Some(Self {
            key: method.c,
            return_value,
            steps,
        })
    }
}

impl Interpreter {
    pub(super) fn is_direct_apply(&self, apply: &Value) -> bool {
        apply.as_function().is_some_and(|f| {
            f.native == Some(crate::builtins::id::FUNCTION_APPLY)
                && f.bound_target.is_none()
                && f.bound_this.is_none()
                && f.bound_args.is_empty()
                && f.object.borrow().proxy().is_none()
                && f.object
                    .borrow()
                    .function_realm()
                    .is_none_or(|id| *id == self.realm_id)
        })
    }

    pub(super) fn forward_arguments(
        &mut self,
        modules: &BytecodeGraph<'_>,
        ins: js_bytecode::Instruction,
    ) -> Result<bool, InterpError> {
        let frame = self.frames.last().expect("forwarding caller");
        let Some(owner) = frame.deferred_arguments.clone() else {
            return Ok(false);
        };
        let base = ins.b as usize;
        debug_assert!(ins.op == CallMethod && ins.c == 2 && frame.pc == 6);
        let target = &frame.registers[base];
        let apply = &frame.registers[base + 1];
        let builtin = self.is_direct_apply(apply);
        if builtin
            && self.frames.len() < MAX_FRAMES
            && frame.arguments.len() <= 1_000_000
            && target
                .as_function()
                .is_some_and(|f| ordinary_target(frame, &f, self.realm_id))
        {
            let target = target.clone();
            let receiver = frame.registers[base + 2].clone();
            let depth = self.frames.len();
            let frame = self.top();
            frame.deferred_arguments = None;
            let args = std::mem::take(&mut frame.arguments);
            self.invoke(modules, target, args, receiver, false, None, ins.a)?;
            self.finish_tail_call(modules, depth);
            return Ok(true);
        }

        let module = frame.share_code(frame.code_id()).expect("stored wrapper");
        let body = func_ref(&module, frame.func_index);
        let slot = body
            .arguments_object_slot
            .expect("verified arguments binding") as usize;
        let mut locals = std::mem::take(&mut self.top().locals);
        self.install_arguments_object(
            body,
            &owner,
            &self.frames.last().unwrap().arguments,
            &mut locals,
        );
        let frame = self.top();
        frame.locals = locals;
        frame.deferred_arguments = None;
        frame.registers[base + 3] = frame.locals[slot].get().map_err(binding_error_value)?;
        Ok(false)
    }
}
