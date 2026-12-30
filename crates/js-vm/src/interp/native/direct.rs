//! Transfer between compiled bodies without another dispatch or native stack
//! frame. The caller has already paid for this call and saved its continuation.
use super::*;
use crate::interp::counted::unwrapped;
use js_bytecode::fusion::{is_number, LEAF_REGISTERS};

mod method;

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
    fn native_initializer(
        &mut self,
        ins: js_bytecode::Instruction,
        remaining: u64,
        linked_base: Option<usize>,
    ) -> Option<crate::interp::new_call::Done> {
        // Let both native backends enter the actual functions before
        // inlining. Attribute successful inlines to the actual targets.
        #[cfg(feature = "aot")]
        if let Some(base) = linked_base {
            let linked = self.linked.as_ref()?;
            let warm = |i| linked.counts.get(base + i).is_some_and(|&n| n >= 8);
            let done = self.inline_new(ins, remaining, true, |_, index, nested| {
                warm(index) && nested.is_none_or(warm)
            })?;
            let (_, index, nested) = done.targets;
            let linked = self.linked.as_mut()?;
            linked.optimizations[base + index].inlined_calls += 1;
            linked.optimizations[base + index].initializer_inlines += 1;
            if let Some(i) = nested {
                linked.optimizations[base + i].inlined_calls += 1;
                linked.optimizations[base + i].initializer_inlines += 1;
            }
            return Some(done);
        }
        let _ = linked_base;
        #[cfg(feature = "jit")]
        {
            let mut state = self.persistent.borrow_mut();
            let jit = &mut state.jit;
            let done = self.inline_new(ins, remaining, true, |code, index, nested| {
                jit.warmed_constructor(code, index)
                    && nested.is_none_or(|i| jit.warmed_constructor(code, i))
            })?;
            let (code, index, nested) = done.targets;
            jit.inline_constructor(code, index);
            if let Some(i) = nested {
                jit.inline_constructor(code, i);
            }
            Some(done)
        }
        #[cfg(not(feature = "jit"))]
        None
    }

    pub(super) fn direct_call(
        &mut self,
        ins: js_bytecode::Instruction,
    ) -> Result<Option<NativeAction>, InterpError> {
        if ins.op == Opcode::New && self.can_chain() {
            let caller = self.frames.last().expect("native caller");
            let linked_base = match caller.native_action {
                #[cfg(feature = "aot")]
                Some(NativeAction::Linked { slot, .. }) => Some(slot - caller.func_index),
                #[cfg(feature = "jit")]
                Some(NativeAction::ResumeJit(..)) => None,
                _ => return Ok(None),
            };
            let remaining = self.max_steps.saturating_sub(self.steps);
            if let Some(done) = self.native_initializer(ins, remaining, linked_base) {
                self.steps += done.steps;
                if self.dispatch_depth == 1 {
                    self.poll_countdown -= done.cost - 1;
                }
                let caller = self.top();
                caller.registers[ins.a as usize] = done.result;
                return Ok(caller.native_action.take());
            }
            return Ok(None);
        }
        let method = match ins.op {
            Opcode::Call => false,
            Opcode::CallMethod => true,
            _ => return Ok(None),
        };
        if !self.can_chain() || self.frames.len() >= MAX_FRAMES {
            return Ok(None);
        }
        let caller = self.frames.last().expect("native caller");
        if caller.deferred_arguments.is_some() {
            return Ok(None);
        }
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
        if !method && ins.c == 1 && index == caller.func_index {
            if let Some(done) = self.recursive_call(ins) {
                let action = self
                    .top()
                    .native_action
                    .take()
                    .expect("active native caller");
                let calls = done.commit(self, ins.a);
                match &action {
                    #[cfg(feature = "jit")]
                    NativeAction::ResumeJit(slot, _) => {
                        self.persistent
                            .borrow_mut()
                            .jit
                            .inline_recursion(*slot, calls);
                    }
                    #[cfg(feature = "aot")]
                    NativeAction::Linked { slot, .. } => {
                        let stats = &mut self.linked.as_mut().unwrap().optimizations[*slot];
                        stats.inlined_calls += calls;
                        stats.integer_branches += calls;
                    }
                    #[cfg(feature = "jit")]
                    NativeAction::SelectJit => unreachable!(),
                }
                return Ok(Some(action));
            }
        }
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
            NativeAction::ResumeJit(slot, code) => {
                let mut state = self.persistent.borrow_mut();
                let Some((action, target, hot)) = state.jit.call_target(
                    *slot,
                    pc,
                    f.code,
                    index,
                    &module,
                    code.hot_calls() & 1u32.rotate_left(pc) != 0,
                ) else {
                    return Ok(None);
                };
                // A fresh target at a new PC can be hot already. A failed
                // probe on an installed target must not be attempted twice.
                if hot {
                    code.hint_call(pc);
                }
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
                let Some(mut target) = target else {
                    return Ok(None);
                };
                target.compact_method &= linked.counts[target.slot] >= 64;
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
        if method
            && target.compact_method
            && this.is_object()
            && f.this_cell.is_none()
            && f.with_environments.is_empty()
            && f.dynamic_environments.iter().all(|e| e.borrow().is_empty())
            && (self.dispatch_depth != 1 || self.poll_countdown > 2)
        {
            let entry = self.native_entry(index, &mut action)?;
            let mut remaining = self.max_steps.saturating_sub(self.steps);
            let input = &self.frames.last().unwrap().registers[args.clone()];
            if let Some((result, nested)) =
                method::execute(self, &module, &f, &this, input, entry, Some(&action), &mut remaining)
            {
                self.steps = self.max_steps - remaining;
                if self.dispatch_depth == 1 {
                    self.poll_countdown -= if nested.is_some() { 3 } else { 1 };
                }
                if let Some(callee) = nested {
                    match &action {
                        #[cfg(feature = "jit")]
                        NativeAction::ResumeJit(slot, _) => self.persistent.borrow_mut().jit
                            .record_nested_method(*slot, callee),
                        #[cfg(feature = "aot")]
                        NativeAction::Linked { slot, .. } => {
                            let linked = self.linked.as_mut().unwrap();
                            linked.sites[*slot].stats.hits += 1;
                            linked.sites[*slot].stats.compact_methods += 1;
                            linked.counts[callee] += 1;
                        }
                        #[cfg(feature = "jit")]
                        NativeAction::SelectJit => unreachable!(),
                    }
                }
                let caller = self.top();
                caller.registers[ins.a as usize] = result;
                let resume = caller.native_action.take().unwrap();
                match &resume {
                    #[cfg(feature = "jit")]
                    NativeAction::ResumeJit(slot, _) => self
                        .persistent
                        .borrow_mut()
                        .jit
                        .record_compact_method(*slot),
                    #[cfg(feature = "jit")]
                    NativeAction::SelectJit => unreachable!(),
                    #[cfg(feature = "aot")]
                    NativeAction::Linked { slot, .. } => {
                        self.linked.as_mut().unwrap().sites[*slot]
                            .stats
                            .compact_methods += 1
                    }
                }
                return Ok(Some(resume));
            }
        }
        self.push_ordinary_frame(&callee, &f, &module, this, args, target.borrow_args, ins.a)?;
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

impl FrameHost<'_> {
    pub(super) fn guard_inline(&mut self, pc: u32, arms: &[(u32, u32)]) -> Option<usize> {
        let vm = &mut self.vm;
        if vm.frames.len() >= MAX_FRAMES || (vm.dispatch_depth == 1 && vm.poll_countdown <= 2) {
            return None;
        }
        let caller = vm.frames.last().unwrap();
        let Some(module) = caller.stored_module() else {
            return None;
        };
        let ins = func_ref(module, caller.func_index).code[pc as usize];
        let Some(f) = caller.registers[ins.b as usize].as_function() else {
            return None;
        };
        let arm = arms.iter().position(|&(id, _)| id == f.id)?;
        let (index, steps) = arms[arm];
        if !ordinary_target(caller, &f, vm.realm_id) {
            return None;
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
                    return None;
                };
                linked.optimizations[target].inlined_calls += 1;
                true
            }
            _ => false,
        };
        if accepted && vm.dispatch_depth == 1 {
            vm.poll_countdown -= 2; // original call and return
        }
        accepted.then_some(arm)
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

#[cfg(feature = "jit")]
impl FrameHost<'_> {
    pub(super) fn hot_call(&mut self, pc: u32, remaining: &mut u64) -> Option<()> {
        let NativeAction::ResumeJit(slot, _) = self.action? else {
            return None;
        };
        let vm = &mut self.vm;
        if vm.frames.len() >= MAX_FRAMES || (vm.dispatch_depth == 1 && vm.poll_countdown <= 2) {
            return None;
        }
        let caller = vm.frames.last()?;
        if caller.deferred_arguments.is_some() {
            return None;
        }
        let module = caller.stored_module()?;
        let ins = func_ref(module, caller.func_index).code[pc as usize];
        if ins.op == Opcode::New {
            if let Some(done) = vm.native_initializer(ins, *remaining, None) {
                *remaining -= done.steps;
                if vm.dispatch_depth == 1 {
                    vm.poll_countdown -= done.cost;
                }
                vm.top().registers[ins.a as usize] = done.result;
                return Some(());
            }
        }
        let caller = vm.frames.last()?;
        let module = caller.stored_module()?;
        let base = ins.b as usize;
        let method = ins.op == Opcode::CallMethod;
        let target = base + usize::from(method);
        let f = caller.registers[target].as_function()?;
        if !ordinary_target(caller, &f, vm.realm_id)
            || !f.with_environments.is_empty()
            || f.dynamic_environments
                .iter()
                .any(|env| !env.borrow().is_empty())
        {
            return None;
        }
        let index = f.id as usize;
        let body = func_ref(module, index);
        let construct = ins.op == Opcode::New;
        let receiver;
        let this = if construct {
            // An ordinary own data property cannot run JS. Check it on
            // every call, including after replacement of C.prototype.
            if !f.is_constructor
                || f.superclass.is_some()
                || f.this_cell.is_some()
                || body.is_class_constructor
                || body.is_generator
                || body.is_async
            {
                return None;
            }
            let prototype = {
                let object = f.object.borrow();
                let PropertyDescriptor::Data { value, .. } = object.properties.get("prototype")?
                else {
                    return None;
                };
                if !value.is_object() {
                    return None;
                }
                value.clone()
            };
            let object = js_runtime::object::ObjectData::new_handle();
            object.borrow_mut().proto = Some(prototype);
            receiver = Value::object(object);
            &receiver
        } else if method {
            &caller.registers[base]
        } else {
            receiver = Value::undefined();
            &receiver
        };
        if this.is_function()
            || (f.this_cell.is_some() && !body.is_arrow)
            || (!body.is_strict && !body.is_arrow && !this.is_nullish() && !this.is_object())
        {
            return None;
        }
        let start = target + 1;
        let input = crate::jit::function::Inputs {
            vm,
            frame: caller,
            module,
            realm: vm.realm_id,
            this,
            args: &caller.registers[start..start + ins.c as usize],
            upvalues: &f.upvalues,
            direct: true,
            allow_inline: vm.frames.len() + 1 < MAX_FRAMES
                && (vm.dispatch_depth != 1 || vm.poll_countdown > 8),
            remaining: *remaining,
        };
        let (done, ticks) = vm
            .persistent
            .borrow_mut()
            .jit
            .resident_call(*slot, pc, index, input, construct)?;
        let result = if construct && !done.result.is_object() {
            this.clone()
        } else {
            done.result
        };
        drop(f);
        *remaining -= done.steps;
        if vm.dispatch_depth == 1 {
            vm.poll_countdown -= 2 + ticks;
        }
        vm.top().registers[ins.a as usize] = result;
        Some(())
    }
}
