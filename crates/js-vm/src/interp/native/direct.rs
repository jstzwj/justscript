//! Transfer between compiled bodies without another dispatch or native stack
//! frame. The caller has already paid for this call and saved its continuation.
use super::*;
use js_bytecode::fusion::{is_number, LEAF_REGISTERS};

struct NumericFrame<'a> {
    args: &'a [Value],
    registers: [Value; LEAF_REGISTERS],
}

impl Host for NumericFrame<'_> {
    fn registers(&mut self) -> &mut [Value] {
        &mut self.registers
    }

    fn try_load_local(&mut self, dst: usize, slot: usize) -> bool {
        self.registers[dst] = self.args[slot].clone();
        true
    }

    fn execute(&mut self, _: u32, _: &mut u64) -> Status {
        // No fallback inside a compact frame. An unexpected helper request
        // must leave the caller untouched for a retry with a full frame.
        Status::Fault
    }
}

impl Interpreter {
    pub(super) fn direct_call(
        &mut self,
        ins: js_bytecode::Instruction,
    ) -> Result<Option<NativeAction>, InterpError> {
        let method = match ins.op {
            Opcode::Call => false,
            Opcode::CallMethod => true,
            _ => return Ok(None),
        };
        if !self.can_chain() || self.frames.len() >= MAX_FRAMES {
            return Ok(None);
        }
        let caller = self.frames.last().expect("native caller");
        let pc = (caller.pc - 1) as u32;
        let base = ins.b as usize;
        let callee_reg = base + usize::from(method);
        let callee = caller.registers[callee_reg].clone();
        let Some(f) = callee.as_function() else {
            return Ok(None);
        };
        // Static initializers on function receivers may change home objects.
        if !ordinary_target(caller, &f, self.realm_id)
            || (method && caller.registers[base].is_function())
        {
            return Ok(None);
        }
        let index = f.id as usize;
        let Some(module) = caller.share_code(f.code) else {
            return Ok(None);
        };
        let func = func_ref(&module, index);
        if func.is_async || func.is_generator || func.is_class_constructor {
            return Ok(None);
        }
        let this = if method {
            caller.registers[base].clone()
        } else {
            Value::undefined()
        };
        // Sloppy receiver boxing can allocate or fail. Do it only through
        // the generic path, before any cache counters or other effects.
        if !func.is_strict && !func.is_arrow && !this.is_nullish() && !this.is_object() {
            return Ok(None);
        }

        let (mut action, target) = match caller.native_action.as_ref().unwrap() {
            #[cfg(feature = "jit")]
            NativeAction::ResumeJit(slot, _) => {
                let mut state = self.persistent.borrow_mut();
                let Some((action, target, hot)) =
                    state.jit.call_target(*slot, pc, f.code, index, &module)
                else {
                    return Ok(None);
                };
                // Successful ordinary transfers need neither a callee frame
                // nor an entry/return round trip through the dispatcher.
                if hot
                    && (self.dispatch_depth != 1 || self.poll_countdown > 2)
                    && (f.this_cell.is_none() || func.is_arrow)
                    && f.dynamic_environments
                        .iter()
                        .all(|env| env.borrow().is_empty())
                    && f.with_environments.is_empty()
                {
                    let start = callee_reg + 1;
                    let input = crate::jit::function::Inputs {
                        vm: self,
                        frame: caller,
                        module: &module,
                        realm: self.realm_id,
                        this: &this,
                        args: &caller.registers[start..start + ins.c as usize],
                        upvalues: &f.upvalues,
                        direct: true,
                        allow_inline: self.frames.len() + 1 < MAX_FRAMES
                            && (self.dispatch_depth != 1 || self.poll_countdown > 8),
                        remaining: self.max_steps.saturating_sub(self.steps),
                    };
                    if let Some((done, ticks)) = state.jit.optimized_call(target.slot, input) {
                        drop(state);
                        self.steps += done.steps;
                        if self.dispatch_depth == 1 {
                            self.poll_countdown -= 1 + ticks
                        }
                        let caller = self.top();
                        caller.registers[ins.a as usize] = done.result;
                        return Ok(caller.native_action.take());
                    }
                }
                (action, target)
            }
            #[cfg(feature = "jit")]
            NativeAction::SelectJit => unreachable!(),
            #[cfg(feature = "aot")]
            NativeAction::Linked { slot, .. } => {
                let linked = self.linked.as_mut().expect("linked caller");
                let sites = &mut linked.sites[*slot];
                let target = sites.probe(pc, f.code, index).or_else(|| {
                    // Same registered module and immutable linked entry range.
                    let callee_slot = *slot - caller.func_index + index;
                    sites.fill(pc, f.code, index, callee_slot, &module)
                });
                let Some(target) = target else {
                    return Ok(None);
                };
                (
                    NativeAction::Linked {
                        slot: target.slot,
                        fresh: true,
                    },
                    target,
                )
            }
        };
        let start = callee_reg + 1;
        let args = start..start + ins.c as usize;
        if target.leaf_steps != 0 && ins.c == func.param_count {
            if let Some(result) =
                self.numeric_call(index, &mut action, args.clone(), target.leaf_steps)?
            {
                let caller = self.top();
                caller.registers[ins.a as usize] = result;
                let resume = caller.native_action.take().unwrap();
                match &resume {
                    #[cfg(feature = "jit")]
                    NativeAction::ResumeJit(slot, _) => {
                        self.persistent.borrow_mut().jit.record_leaf(*slot)
                    }
                    #[cfg(feature = "jit")]
                    NativeAction::SelectJit => unreachable!(),
                    #[cfg(feature = "aot")]
                    NativeAction::Linked { slot, .. } => {
                        self.linked.as_mut().unwrap().sites[*slot].stats.leaf_calls += 1
                    }
                }
                return Ok(Some(resume));
            }
        }
        let caller = self.frames.last().unwrap();
        // Read the actual closure, lexical cells and receiver on every hit.
        let module_index = f.module_instance.and_then(|id| self.slot_for(id));
        let mut frame =
            CallFrame::with_upvalues(module_index, index, func.span, f.upvalues.clone());
        frame.module_instance = f.module_instance;
        frame.realm_id = Some(self.realm_id);
        frame.set_stored_code(f.code, module.clone());
        frame.ret_dst = ins.a;
        let staged = if target.borrow_args {
            Some(args)
        } else {
            frame.arguments = std::mem::take(&mut self.spare_arguments);
            frame.arguments.extend_from_slice(&caller.registers[args]);
            None
        };
        let receiver = if !func.is_strict && !func.is_arrow {
            self.ordinary_call_bind_this(this)?
        } else {
            this
        };
        self.initialize_call_frame(&mut frame, func, &callee, &f, receiver, staged)?;
        self.push_frame(frame);
        Ok(Some(action))
    }

    // Only a fully guarded numeric leaf can finish without a general frame.
    // Keep the regular path for budget failures so diagnostics see the
    // callee's exact PC and for calls that would cross a GC polling point.
    fn numeric_call(
        &mut self,
        index: usize,
        action: &mut NativeAction,
        args: std::ops::Range<usize>,
        steps: u8,
    ) -> Result<Option<Value>, InterpError> {
        let remaining = self.max_steps.saturating_sub(self.steps);
        if remaining < u64::from(steps)
            || (self.dispatch_depth == 1 && self.poll_countdown <= 2)
            || !self.frames.last().unwrap().registers[args.clone()]
                .iter()
                .all(is_number)
        {
            return Ok(None);
        }
        let entry = self.native_entry(index, action)?;
        let mut host = NumericFrame {
            args: &self.frames.last().unwrap().registers[args],
            registers: std::array::from_fn(|_| Value::undefined()),
        };
        let mut scratch = Scratch::default();
        scratch.remaining = remaining;
        let _scope = js_runtime::gc::heap::NativeScope::enter();
        // SAFETY: action retains this verified entry. The compact frame
        // owns initialized registers and borrows only rooted numbers;
        // its callbacks cannot reenter JS, move frames or collect.
        if unsafe { abi::invoke(entry, &mut host, &mut scratch) } == Status::Ok {
            debug_assert_eq!(remaining - scratch.remaining, u64::from(steps));
            let result = host.registers[scratch.result as usize].clone();
            self.steps = self.max_steps - scratch.remaining;
            if self.dispatch_depth == 1 {
                self.poll_countdown -= 1; // return; native_step counts the call
            }
            return Ok(Some(result));
        }
        Ok(None)
    }
}

// Bound functions and proxies may share their target's code identity.
pub(crate) fn ordinary_target(
    caller: &CallFrame,
    f: &JsFunction,
    realm: js_runtime::code::RealmId,
) -> bool {
    f.code == caller.code_id() && f.module_instance == caller.module_instance && unwrapped(f, realm)
}

fn unwrapped(f: &JsFunction, realm: js_runtime::code::RealmId) -> bool {
    if f.native.is_some()
        || f.bound_target.is_some()
        || f.bound_this.is_some()
        || !f.bound_args.is_empty()
    {
        return false;
    }
    let obj = f.object.borrow();
    obj.proxy().is_none() && obj.function_realm().is_none_or(|id| *id == realm)
}

impl FrameHost<'_> {
    pub(super) fn guard_inline(&mut self, pc: u32, index: u32, steps: u32) -> bool {
        let vm = &mut self.vm;
        if vm.frames.len() >= MAX_FRAMES || (vm.dispatch_depth == 1 && vm.poll_countdown <= 2) {
            return false;
        }
        let caller = vm.frames.last().unwrap();
        let Some(module) = caller.stored_module() else {
            return false;
        };
        let ins = func_ref(module, caller.func_index).code[pc as usize];
        let Some(f) = caller.registers[ins.b as usize].as_function() else {
            return false;
        };
        if f.id != index || !ordinary_target(caller, &f, vm.realm_id) {
            return false;
        }
        let code = f.code;
        let index = index as usize;
        let accepted = match self.action {
            #[cfg(feature = "jit")]
            Some(NativeAction::ResumeJit(slot, _)) => vm
                .persistent
                .borrow_mut()
                .jit
                .try_inline(*slot, pc, code, index, steps),
            #[cfg(feature = "aot")]
            Some(NativeAction::Linked { slot, .. }) => {
                let linked = vm.linked.as_mut().unwrap();
                let Some(target) = linked.sites[*slot].inline_slot(pc, code, index, steps) else {
                    return false;
                };
                linked.optimizations[target].inlined_calls += 1;
                true
            }
            _ => false,
        };
        if accepted && vm.dispatch_depth == 1 {
            vm.poll_countdown -= 2; // original call and return
        }
        accepted
    }
}

#[cfg(feature = "aot")]
impl FrameHost<'_> {
    /// The table slot identifies one verified pure body. Dynamic import,
    /// rebinding or a wrapper can supply a different callable at any time.
    pub(super) fn guard_import(&mut self, pc: u32, slot: usize) -> bool {
        let vm = &mut self.vm;
        if !matches!(self.action, Some(NativeAction::Linked { .. }))
            || vm.frames.len() >= MAX_FRAMES
            || (vm.dispatch_depth == 1 && vm.poll_countdown <= 2)
        {
            return false;
        }
        let frame = vm.frames.last().unwrap();
        let Some(module) = frame.stored_module() else {
            return false;
        };
        let call = func_ref(module, frame.func_index).code[pc as usize];
        let Some(f) = frame.registers[call.b as usize].as_function() else {
            return false;
        };
        if f.id == 0 || !unwrapped(&f, vm.realm_id) {
            return false;
        }
        let Some(code) = vm.persistent.borrow().resolve_code(f.code) else {
            return false;
        };
        let linked = vm.linked.as_mut().unwrap();
        if !linked
            .modules
            .iter()
            .any(|(m, base)| *base + f.id as usize == slot && Rc::ptr_eq(m, &code))
        {
            return false;
        }
        linked.optimizations[slot].inlined_calls += 1;
        if vm.dispatch_depth == 1 {
            vm.poll_countdown -= 2;
        }
        true
    }
}
