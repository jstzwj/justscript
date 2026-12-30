//! Adapter between a verified native function and the current VM frame.
//! The caller owns code selection, frame setup and return/exception routing.

use super::*;
#[cfg(any(feature = "jit", feature = "aot"))]
use crate::frame::NativeAction;

use js_codegen::abi::{self, Entry, Host, Scratch, Status};

#[cfg(any(feature = "jit", feature = "aot"))]
mod fold_loop;
mod loops;
#[cfg(any(feature = "jit", feature = "aot"))]
mod region;

enum Exit {
    Deopt,
    Resume,
    Return(Value),
    Call(js_bytecode::Instruction),
    Suspend(js_bytecode::Instruction),
}

#[cfg(all(test, feature = "native-tests"))]
mod tests;

struct FrameHost<'a> {
    vm: &'a mut Interpreter,
    modules: &'a BytecodeGraph<'a>,
    error: Option<InterpError>,
    ran_vm: bool,
    #[cfg(feature = "jit")]
    misses: [(u32, u8); 4],
    #[cfg(any(feature = "jit", feature = "aot"))]
    action: Option<&'a NativeAction>,
    #[cfg(all(test, feature = "native-tests"))]
    executed: Vec<Opcode>,
}

impl Host for FrameHost<'_> {
    #[cfg(feature = "jit")]
    fn try_hot_call(&mut self, pc: u32, remaining: &mut u64) -> Status {
        if self.hot_call(pc, remaining).is_none() {
            return Status::Call;
        }
        // The completed call has published its result. Poll here before
        // another call would need a full frame solely for a safe point.
        if self.vm.dispatch_depth == 1 && self.vm.poll_countdown <= 2 {
            Status::Poll
        } else {
            Status::Ok
        }
    }

    #[cfg(any(feature = "jit", feature = "aot"))]
    fn try_receiver(&mut self, kind: u32, dst: usize, slot: usize) -> bool {
        let f = self.vm.top();
        let cell = match kind {
            0 => f.captured_this.as_ref().unwrap_or(&f.this_binding),
            1 => &f.locals[slot],
            _ => &f.upvalues[slot],
        };
        let Ok(value) = cell.get() else { return false };
        f.registers[dst] = value;
        true
    }

    #[cfg(any(feature = "jit", feature = "aot"))]
    fn try_named(&mut self, pc: u32, src: usize, dst: usize) -> bool {
        self.with_properties(|cache, f| cache.named(f, pc, src, dst))
    }

    #[cfg(any(feature = "jit", feature = "aot"))]
    fn try_indexed(&mut self, pc: u32, base: usize, index: usize, reg: usize, store: bool) -> bool {
        self.with_properties(|cache, f| cache.indexed(f, pc, base, index, reg, store))
    }

    #[cfg(feature = "jit")]
    fn prepare_call(&mut self, pc: u32, len: u32) -> bool {
        let Some(NativeAction::ResumeJit(slot, _)) = self.action else {
            return false;
        };
        let frame = self.vm.frames.last_mut().expect("active native frame");
        self.vm
            .persistent
            .borrow_mut()
            .jit
            .prepare_call(*slot, frame, pc, len)
            .is_some()
    }

    #[cfg(any(feature = "jit", feature = "aot"))]
    fn trace(&mut self, pc: u32, remaining: &mut u64) -> Status {
        let frame = self.vm.frames.last_mut().expect("active native frame");
        match self.action {
            #[cfg(feature = "jit")]
            Some(NativeAction::ResumeJit(slot, _)) => self
                .vm
                .persistent
                .borrow_mut()
                .jit
                .trace(*slot, frame, pc, remaining),
            #[cfg(feature = "aot")]
            Some(NativeAction::Linked { slot, .. }) => {
                let linked = self.vm.linked.as_mut().unwrap();
                let Some(site) = linked.traces[*slot].iter().find(|t| t.head == pc) else {
                    return Status::Fault;
                };
                site.run(frame, remaining, &mut linked.optimizations[*slot])
            }
            _ => Status::Ok,
        }
    }

    #[cfg(feature = "jit")]
    fn numeric_miss(&mut self, pc: u32) -> bool {
        let Some(NativeAction::ResumeJit(slot, _)) = self.action else {
            return false;
        };
        // Bounded per-segment type feedback. A collision can only delay
        // a bailout. No borrowed JS values survive a helper call.
        let entry = &mut self.misses[pc as usize % 4];
        if entry.0 != pc {
            *entry = (pc, 0);
        }
        entry.1 += 1;
        if entry.1 < 8 {
            return false;
        }
        self.vm.persistent.borrow_mut().jit.record_deopt(*slot);
        true
    }

    #[cfg(feature = "aot")]
    fn try_import(&mut self, pc: u32, slot: u32) -> bool {
        self.guard_import(pc, slot as usize)
    }

    fn registers(&mut self) -> &mut [Value] {
        &mut self.vm.top().registers
    }

    fn frame_slots(&mut self) -> (&mut [Value], &mut [js_runtime::value::Cell]) {
        let frame = self.vm.top();
        (&mut frame.registers, &mut frame.locals)
    }

    #[inline(always)]
    fn try_load_local(&mut self, dst: usize, slot: usize) -> bool {
        let frame = self.vm.top();
        let Some(value) = frame.locals[slot].get_inline() else {
            return false;
        };
        frame.registers[dst] = value;
        true
    }

    #[inline(always)]
    fn try_update_local(&mut self, dst: usize, slot: usize, increment: bool) -> bool {
        fusion::update_local(self.vm.top(), dst, slot, increment)
    }

    #[cfg(any(feature = "jit", feature = "aot"))]
    fn try_inline(&mut self, pc: u32, index: u32, steps: u32) -> bool {
        self.guard_inline(pc, &[(index, steps)]).is_some()
    }

    #[cfg(any(feature = "jit", feature = "aot"))]
    fn try_inline_pair(&mut self, pc: u32, arms: [(u32, u32); 2]) -> Option<(bool, bool)> {
        let arm = self.guard_inline(pc, &arms)?;
        Some((
            arm == 1,
            self.vm.dispatch_depth == 1 && self.vm.poll_countdown <= 2,
        ))
    }

    #[inline(always)]
    fn try_integer_branch(&mut self, pc: u32) -> Option<bool> {
        let frame = self.vm.top();
        let crate::frame::FrameCodeSource::Stored { module, .. } = &frame.code_source else {
            return None;
        };
        let code = &func_ref(module, frame.func_index).code;
        fusion::integer_branch(
            &mut frame.registers,
            &frame.locals,
            module,
            &code[pc as usize..],
        )
    }

    #[cfg(any(feature = "jit", feature = "aot"))]
    fn loop_step_with_budget(&mut self, pc: u32, head: u32, remaining: &mut u64) -> Option<bool> {
        let jump = self.try_loop_step(pc, head)?;
        // Preserve ordinary call-site warmup and all short-loop statistics.
        if !jump {
            self.fold_header(pc + 4, head, remaining);
        }
        Some(jump)
    }

    #[cfg(any(feature = "jit", feature = "aot"))]
    fn fold_header(&mut self, back: u32, head: u32, remaining: &mut u64) {
        // Retry once after function-level object feedback has warmed.
        if matches!(counted::heat(self.vm.top(), back as usize), 64 | 512) {
            self.fold_loop(back as usize, head as usize, remaining);
        }
    }

    fn try_loop_step(&mut self, pc: u32, head: u32) -> Option<bool> {
        let frame = self.vm.top();
        // The fused update normally jumps directly to the loop body. Only
        // transient misses need another trip through the guarded header.
        #[cfg(any(feature = "jit", feature = "aot"))]
        if frame.retry_header == head {
            frame.retry_header = u32::MAX;
            return None;
        }
        loops::step(frame, pc as usize, head as usize)
    }

    #[cfg(any(feature = "jit", feature = "aot"))]
    fn begin_region(&mut self, id: u32, pc: u32, remaining: &mut u64) -> Option<abi::RegionInputs> {
        let action = self.action?;
        match action {
            #[cfg(feature = "jit")]
            NativeAction::ResumeJit(_, code) => {
                region::prepare(self.vm, action, code.region(id)?, pc, remaining)
            }
            #[cfg(feature = "aot")]
            NativeAction::Linked { slot, .. } => {
                let guard = self.vm.linked.as_ref()?.regions[*slot]
                    .get(id as usize)?
                    .clone();
                region::prepare(self.vm, action, &guard, pc, remaining)
            }
            #[cfg(feature = "jit")]
            NativeAction::SelectJit => None,
        }
    }

    #[cfg(any(feature = "jit", feature = "aot"))]
    fn end_region(&mut self, id: u32, stop: i32, value: f64) -> bool {
        let plan = match self.action {
            #[cfg(feature = "jit")]
            Some(NativeAction::ResumeJit(_, code)) => code.region(id),
            #[cfg(feature = "aot")]
            Some(NativeAction::Linked { slot, .. }) => self
                .vm
                .linked
                .as_ref()
                .and_then(|linked| linked.regions[*slot].get(id as usize))
                .map(Rc::as_ref),
            _ => None,
        };
        plan.is_some_and(|plan| {
            counted::finish(self.vm.frames.last().unwrap(), plan, stop, value).is_some()
        })
    }

    fn loop_inputs(&mut self, pc: u32) -> Option<abi::LoopInputs> {
        loops::prepare(self.vm.top(), pc as usize)
    }

    fn finish_loop(&mut self, pc: u32, stop: i32, value: f64) -> bool {
        loops::finish(self.vm.top(), pc as usize, stop, value)
    }

    #[inline(always)]
    fn try_store_local(&mut self, slot: usize, src: usize) -> bool {
        let frame = self.vm.top();
        frame.locals[slot].set_inline_mutable(frame.registers[src].clone())
    }

    #[cfg(any(feature = "jit", feature = "aot"))]
    fn try_property(&mut self, pc: u32) -> bool {
        self.with_properties(|cache, frame| cache.access(frame, pc))
    }

    #[cfg(any(feature = "jit", feature = "aot"))]
    fn project(&mut self, pc: u32) -> bool {
        let frame = self.vm.top();
        let Some(module) = frame.share_code(frame.code_id()) else {
            return false;
        };
        super::fusion::project(frame, &module, pc as usize).is_some()
    }

    #[cfg(any(feature = "jit", feature = "aot"))]
    fn try_element_add(&mut self, pc: u32) -> bool {
        self.with_properties(|cache, frame| cache.element_add(frame, pc, false).is_some())
    }

    #[cfg(any(feature = "jit", feature = "aot"))]
    fn try_indexed_add(&mut self, pc: u32) -> bool {
        self.with_properties(|cache, frame| cache.element_add(frame, pc, true).is_some())
    }

    #[cfg(any(feature = "jit", feature = "aot"))]
    fn try_update_field(&mut self, pc: u32) -> bool {
        self.with_properties(|cache, frame| cache.update(frame, pc).is_some())
    }

    #[cfg(any(feature = "jit", feature = "aot"))]
    fn poll_after_allocation(&mut self, count: u32) -> bool {
        if self.action.is_none() || self.vm.dispatch_depth != 1 {
            return false;
        }
        // The dispatcher consumes the last tick after NativeScope has ended.
        if self.vm.poll_countdown <= count {
            return true;
        }
        self.vm.poll_countdown -= count;
        false
    }

    fn execute(&mut self, pc: u32, remaining: &mut u64) -> Status {
        let depth = self.vm.frames.len();
        if self.vm.frame_operation(pc as usize, &mut self.ran_vm).is_some() {
            return Status::Ok;
        }
        self.ran_vm = true;
        self.vm.top().pc = pc as usize;
        #[cfg(all(test, feature = "native-tests"))]
        {
            let frame = self.vm.frames.last().unwrap();
            let module = frame
                .stored_module()
                .unwrap_or_else(|| self.modules[frame.graph_slot.unwrap()]);
            self.executed
                .push(func_ref(module, frame.func_index).code[frame.pc].op);
        }
        // The IR has charged this PC. step() will charge it again, so enter
        // with its pre-instruction count. Reentrant calls share this budget.
        self.vm.steps = self.vm.max_steps - *remaining - 1;
        let result = self.vm.step(self.modules);
        *remaining = self.vm.max_steps.saturating_sub(self.vm.steps);
        match result {
            Ok(Step::More) if self.vm.steps > self.vm.max_steps => Status::Budget,
            Ok(Step::More)
                if self.vm.frames.len() == depth && self.vm.top().pc == pc as usize + 1 =>
            {
                Status::Ok
            }
            Ok(_) => Status::Fault,
            Err(e) => {
                let status = match e {
                    InterpError::Throw(_) => Status::Throw,
                    InterpError::Internal(_) => Status::Fault,
                };
                self.error = Some(e);
                status
            }
        }
    }
}

impl Interpreter {
    // Complete common frame operations without calling step() or refreshing
    // the interpreter's dispatch cache. A rejected binding operation must
    // leave the cell untouched so the VM can raise the original JS error.
    fn frame_operation(&mut self, pc: usize, ran_vm: &mut bool) -> Option<()> {
        use Opcode::*;
        let frame = self.frames.last()?;
        let module = frame.stored_module()?;
        let body = func_ref(module, frame.func_index);
        let ins = body.code[pc];
        let a = ins.a as usize;
        let b = ins.b as usize;
        let value = match ins.op {
            LdaThis => frame
                .captured_this
                .as_ref()
                .unwrap_or(&frame.this_binding)
                .get()
                .ok()?,
            NewObject => {
                // Keep the same post-native GC poll as the step() fallback.
                *ran_vm = true;
                self.object_literal()
            }
            NewArray => {
                *ran_vm = true;
                self.array_literal(&frame.registers[b..b + ins.c as usize])
            }
            DefineDataProperty => return fields::define_data(
                &frame.registers[a],
                &frame.registers[b],
                &frame.registers[ins.c as usize],
            ),
            Mov => frame.registers[b].clone(),
            LdaUndefined => Value::undefined(),
            LdaTrue => Value::boolean(true),
            LdaFalse => Value::boolean(false),
            LdaNull => Value::null(),
            GetNamedProp => {
                let ValueData::String(name) = module.constants.get(ins.c).data() else {
                    return None;
                };
                self.named_data(&frame.registers[b], name.as_str())?
            }
            GetGlobal => {
                let ValueData::String(key) = module.constants.get(ins.b).data() else {
                    return None;
                };
                self.global_data(key.as_str())?
            }
            PrepareNameRef | PrepareNameRefStrict | GetNameRef | PutNameRef => {
                return self.try_global_reference(ins.op, ins.a, ins.b, ins.c);
            }
            PrepareMemberRef => return self.top().prepare_simple_key(a, b),
            LdaRefKey => frame.member_keys.get(b)?.clone(),
            LdaConst => module.constants.get(ins.b).clone(),
            LdaLocal => frame.locals[b].get().ok()?,
            LdaUpvalue => frame.upvalues[b].get().ok()?,
            LdaNewTarget => frame.new_target.clone().unwrap_or_else(Value::undefined),
            RenewLocal => {
                let kind = js_bytecode::local::BindingKind::from_u8(ins.b as u8);
                self.top().locals[a] = fusion::fresh_binding(kind);
                return Some(());
            }
            InitLocal => return frame.locals[a].initialize(frame.registers[b].clone()).ok(),
            StaLocal | StaUpvalue => {
                let cell = if ins.op == StaLocal {
                    &frame.locals[a]
                } else {
                    &frame.upvalues[a]
                };
                return cell
                    .set_mutable_with_strict(
                        frame.registers[b].clone(),
                        body.is_strict || module.is_module,
                    )
                    .ok();
            }
            Instanceof => Value::boolean(self.ordinary_instanceof(
                &frame.registers[b],
                &frame.registers[ins.c as usize],
            )?),
            Eq | StrictEq => short_call::compare(
                ins.op,
                &frame.registers[b],
                &frame.registers[ins.c as usize],
            )?,
            Not => Value::boolean(is_falsy(&frame.registers[b])),
            Void => Value::undefined(),
            LoadCompletionValue => frame
                .statement_completion
                .clone()
                .unwrap_or_else(Value::undefined),
            SetCompletionValue | SetCompletionUndefined => {
                let value = if ins.op == SetCompletionValue {
                    frame.registers[a].clone()
                } else {
                    Value::undefined()
                };
                self.top().statement_completion = Some(value);
                return Some(());
            }
            _ => return None,
        };
        self.top().registers[a] = value;
        Some(())
    }

    /// Run one already-compiled ordinary frame. The caller must route the
    /// result through the usual VM return/throw machinery before a GC poll.
    ///
    /// # Safety
    /// The top frame must be newly initialized in the active realm, with its
    /// arguments and locals installed. The graph and entry must correspond to
    /// that exact verified function. The code must stay live through reentry.
    pub unsafe fn invoke_native_frame(
        &mut self,
        modules: &[&BytecodeModule],
        entry: Entry,
    ) -> Result<Value, InterpError> {
        let mut host = FrameHost::new(self, modules);
        // SAFETY: the caller guarantees code, frame, graph and realm identity.
        unsafe { host.invoke(entry, &mut Scratch::default()) }
    }
}

impl<'a> FrameHost<'a> {
    #[cfg(any(feature = "jit", feature = "aot"))]
    #[inline]
    fn with_properties(
        &mut self,
        run: impl FnOnce(&mut crate::property_ic::PropertyCache, &mut CallFrame) -> bool,
    ) -> bool {
        let frame = self.vm.frames.last_mut().expect("native frame");
        match self.action {
            #[cfg(feature = "jit")]
            Some(NativeAction::ResumeJit(slot, _)) => {
                run(self.vm.persistent.borrow_mut().jit.properties(*slot), frame)
            }
            #[cfg(feature = "aot")]
            Some(NativeAction::Linked { slot, .. }) => run(
                &mut self.vm.linked.as_mut().expect("active object").properties[*slot],
                frame,
            ),
            _ => false,
        }
    }

    fn new(vm: &'a mut Interpreter, modules: &'a BytecodeGraph<'a>) -> Self {
        Self {
            vm,
            modules,
            error: None,
            ran_vm: false,
            #[cfg(feature = "jit")]
            misses: [(0, 0); 4],
            #[cfg(any(feature = "jit", feature = "aot"))]
            action: None,
            #[cfg(all(test, feature = "native-tests"))]
            executed: Vec::new(),
        }
    }

    unsafe fn invoke(&mut self, entry: Entry, scratch: &mut Scratch) -> Result<Value, InterpError> {
        // Low-level callers own a single prepared frame. Drive child frames
        // through the ordinary synchronous VM API. Engine dispatch uses
        // segment() directly so arbitrary JS recursion stays iterative.
        let depth = self.vm.frames.len();
        loop {
            let result = match unsafe { self.segment(entry, scratch) } {
                Ok(Exit::Resume) => continue,
                Ok(Exit::Return(value)) => return Ok(value),
                Ok(Exit::Suspend(_) | Exit::Deopt) => {
                    return Err(InterpError::Internal(
                        "suspension requires the VM dispatcher".into(),
                    ))
                }
                Ok(Exit::Call(ins)) => self.drive_call(ins, depth),
                Err(error) => Err(error),
            };
            if let Err(error) = result {
                // The low-level caller owns this frame even on an uncaught
                // throw. Only route to a handler within the prepared frame.
                if !matches!(error, InterpError::Throw(_))
                    || !self
                        .vm
                        .top()
                        .try_stack
                        .iter()
                        .any(|h| matches!(h, GeneratorTryState::Handler { .. }))
                {
                    return Err(error);
                }
                self.vm.handle_exception(self.modules, error, depth - 1)?;
            }
        }
    }

    fn drive_call(
        &mut self,
        ins: js_bytecode::Instruction,
        depth: usize,
    ) -> Result<(), InterpError> {
        if let Err(err) = self.vm.dispatch_call(self.modules, ins) {
            self.vm.handle_exception(self.modules, err, depth)?;
        }
        while self.vm.frames.len() > depth {
            if let Err(err) = self.vm.step(self.modules) {
                self.vm.handle_exception(self.modules, err, depth)?;
            }
        }
        Ok(())
    }

    unsafe fn segment(&mut self, entry: Entry, scratch: &mut Scratch) -> Result<Exit, InterpError> {
        let depth = self.vm.frames.len();
        scratch.pc = self.vm.top().pc as u32;
        let _scope = js_runtime::gc::heap::NativeScope::enter();
        scratch.remaining = self.vm.max_steps.saturating_sub(self.vm.steps);
        // SAFETY: invoke_native_frame requires a live entry for this frame.
        let status = unsafe { abi::invoke(entry, self, scratch) };
        self.vm.steps = self.vm.steps.max(self.vm.max_steps - scratch.remaining);
        // Interpreter diagnostics look up pc - 1. Reacquire the frame after
        // reentry, which may have moved the frames vector.
        if self.vm.frames.len() == depth {
            self.vm.top().pc = scratch.pc as usize + 1;
        }
        // A pure native return can use the regular countdown. Preserve
        // prompt polls after VM work, suspension, unwinding and allocations.
        if status != Status::Call && (status != Status::Ok || self.ran_vm) {
            self.vm.poll_countdown = 1;
        }
        match status {
            Status::Ok => {
                let value = if scratch.result == abi::UNDEFINED {
                    Value::undefined()
                } else {
                    self.registers()[scratch.result as usize].clone()
                };
                Ok(self
                    .vm
                    .route_return(value)
                    .map_or(Exit::Resume, Exit::Return))
            }
            Status::Control => {
                let frame = self.vm.frames.last().expect("native control transfer");
                let function = Interpreter::frame_module_ref(self.modules, frame)
                    .map(|m| func_ref(m, frame.func_index))
                    .ok_or_else(|| InterpError::Internal("missing native module".into()))?;
                let ins = function.code[scratch.pc as usize];
                match ins.op {
                    Opcode::FinallyEnd => {
                        let result = self.vm.finish_finally();
                        // Rethrows use the original throw site for both the
                        // VM's post-instruction PC and low-level ABI clients.
                        if matches!(result, Err(InterpError::Throw(_))) {
                            scratch.pc = self.vm.top().pc.saturating_sub(1) as u32;
                        }
                        Ok(result?.map_or(Exit::Resume, Exit::Return))
                    }
                    Opcode::AbruptJump => {
                        let jump = function.abrupt_jumps[ins.a as usize];
                        self.vm
                            .continue_abrupt_jump(jump.target_pc as usize, jump.handler_count)?;
                        Ok(Exit::Resume)
                    }
                    _ => Err(InterpError::Internal("invalid native control PC".into())),
                }
            }
            Status::Deopt => {
                self.vm.top().pc = scratch.pc as usize;
                Ok(Exit::Deopt)
            }
            Status::Poll => Ok(Exit::Resume),
            Status::Suspend => {
                let frame = self.vm.frames.last().expect("active resumable frame");
                Interpreter::frame_module_ref(self.modules, frame)
                    .and_then(|m| func_ref(m, frame.func_index).code.get(scratch.pc as usize))
                    .copied()
                    .map(Exit::Suspend)
                    .ok_or_else(|| InterpError::Internal("invalid native suspension PC".into()))
            }
            Status::Call => {
                let frame = self.vm.frames.last().expect("active native caller");
                Interpreter::frame_module_ref(self.modules, frame)
                    .and_then(|m| func_ref(m, frame.func_index).code.get(scratch.pc as usize))
                    .copied()
                    .map(Exit::Call)
                    .ok_or_else(|| InterpError::Internal("invalid native call PC".into()))
            }
            Status::Budget => Err(InterpError::Internal(
                "step budget exceeded (possible infinite loop)".into(),
            )),
            _ => Err(self
                .error
                .take()
                .unwrap_or_else(|| InterpError::Internal("native helper failed".into()))),
        }
    }
}

#[cfg(feature = "jit")]
impl Interpreter {
    /// Enable function selection on this interpreter. Cached code and counters
    /// belong to the engine's shared bytecode store.
    pub fn enable_jit(&mut self, threshold: u64) {
        self.jit_threshold = Some(threshold.max(1));
    }

    /// Called after ordinary allocation and newTarget.prototype lookup.
    /// A failed guard leaves that exact receiver available to the VM.
    pub(super) fn optimized_constructor(
        &mut self,
        callee: &Value,
        this: &Value,
        args: &[Value],
    ) -> Option<Value> {
        let frame = self.frames.last()?;
        if !matches!(frame.native_action, Some(NativeAction::ResumeJit(..)))
            || self.frames.len() >= MAX_FRAMES
            || (self.dispatch_depth == 1 && self.poll_countdown <= 2)
        {
            return None;
        }
        let f = callee.as_function()?;
        if !ordinary_target(frame, &f, self.realm_id)
            || !f.is_constructor
            || f.superclass.is_some()
            || f.this_cell.is_some()
            || !f.with_environments.is_empty()
            || f.dynamic_environments
                .iter()
                .any(|env| !env.borrow().is_empty())
        {
            return None;
        }
        let module = frame.stored_module()?;
        let input = crate::jit::function::Inputs {
            vm: self,
            frame,
            module,
            realm: self.realm_id,
            this,
            args,
            upvalues: &f.upvalues,
            direct: true,
            allow_inline: self.frames.len() + 1 < MAX_FRAMES
                && (self.dispatch_depth != 1 || self.poll_countdown > 8),
            remaining: self.max_steps.saturating_sub(self.steps),
        };
        let (result, ticks) =
            self.persistent
                .borrow_mut()
                .jit
                .prepared_constructor(f.code, f.id as usize, input)?;
        if let Some(NativeAction::ResumeJit(_, code)) = &frame.native_action {
            code.hint_call(frame.pc.saturating_sub(1) as u32);
        }
        self.steps += result.steps;
        if self.dispatch_depth == 1 {
            self.poll_countdown -= 1 + ticks
        }
        Some(if result.result.is_object() {
            result.result
        } else {
            this.clone()
        })
    }

    /// Constructors and VM-initiated calls already have a fully initialized
    /// frame. Keep that frame for the normal return/constructor protocol.
    fn optimized_entry(&mut self, slot: usize) -> Option<Value> {
        let frame = self.frames.last()?;
        if frame.pc != 0
            || frame.func_index == 0
            || !frame.try_stack.is_empty()
            || frame.captured_this.is_some()
            || frame.dynamic_environment.is_some()
            || frame
                .outer_dynamic_environments
                .iter()
                .any(|env| !env.borrow().is_empty())
            || !frame.with_environments.is_empty()
        {
            return None;
        }
        let mut state = self.persistent.borrow_mut();
        if !state.jit.hot(slot) {
            return None;
        }
        let module = frame.stored_module()?;
        let body = func_ref(module, frame.func_index);
        if body.param_count > 6 || frame.realm_id != Some(self.realm_id) {
            return None;
        }
        let this = frame.this_binding.get().ok()?;
        let mut args: [Value; 6] = std::array::from_fn(|_| Value::undefined());
        for (i, arg) in args.iter_mut().enumerate().take(body.param_count as usize) {
            *arg = frame.locals.get(i)?.get_inline()?;
        }
        let input = crate::jit::function::Inputs {
            vm: self,
            frame,
            module,
            realm: self.realm_id,
            this: &this,
            args: &args,
            upvalues: &frame.upvalues,
            direct: false,
            allow_inline: self.frames.len() < MAX_FRAMES
                && (self.dispatch_depth != 1 || self.poll_countdown > 6),
            remaining: self.max_steps.saturating_sub(self.steps),
        };
        let (done, ticks) = state.jit.optimized_call(slot, input)?;
        drop(state);
        self.steps += done.steps;
        if self.dispatch_depth == 1 {
            self.poll_countdown -= ticks
        }
        self.top().pc = done.pc + 1;
        Some(done.result)
    }

    /// Called exactly once before fetching the first bytecode of a fresh frame.
    /// None means the interpreter may execute that frame from its current PC.
    fn select_jit_frame(&mut self) -> Result<Option<NativeAction>, InterpError> {
        let frame = self.frames.last().expect("pending JIT frame");
        let Some(module) = frame.share_code(frame.code_id()) else {
            return Ok(None);
        };
        let index = frame.func_index;
        let threshold = self.jit_threshold.expect("JIT enabled");
        let body = func_ref(&module, index);
        let osr = frame.osr_budget == 1;
        // Large functions are expensive to compile. Skip OSR for suspendable
        // frames and very large bodies. Respect explicit high thresholds.
        let cost = body.code.len();
        let sample = !osr
            && threshold <= 4096
            && cost <= 2048
            && !body.is_generator
            && !body.is_async
            && index != 0;
        let selected = self.persistent.borrow_mut().jit.select(
            &module,
            frame.code_id(),
            index,
            threshold,
            osr,
        )?;
        self.top().osr_budget = 0;
        let Some((slot, executable)) = selected else {
            if sample {
                let trips = (threshold as u32 * 128).max(1024) + (cost as u32 / 32) * 256;
                if self.max_steps.saturating_sub(self.steps) > u64::from(trips) {
                    self.top().osr_budget = trips + 1;
                }
            }
            return Ok(None);
        };
        Ok(Some(NativeAction::ResumeJit(slot, executable)))
    }
}

#[cfg(any(feature = "jit", feature = "aot"))]
impl Interpreter {
    pub(super) fn native_budget(&self) -> bool {
        #[cfg(feature = "jit")]
        if self.jit_threshold.is_some() {
            return true;
        }
        #[cfg(feature = "aot")]
        if self.linked.is_some() {
            return true;
        }
        false
    }

    pub(super) fn native_action(&self, frame: &CallFrame) -> Option<NativeAction> {
        if frame.code_id().is_null() {
            return None;
        }
        #[cfg(feature = "aot")]
        if let Some(slot) = self.linked.as_ref().and_then(|code| code.slot(frame)) {
            return Some(NativeAction::Linked { slot, fresh: true });
        }
        #[cfg(feature = "jit")]
        if self.jit_threshold.is_some() {
            return Some(NativeAction::SelectJit);
        }
        None
    }

    /// Resolve the saved tier against live code only. A generator may escape
    /// its linked invocation. Never store entry points in a JS heap object.
    pub(super) fn resume_native_action(&self, frame: &CallFrame) -> Option<NativeAction> {
        match self.native_action(frame)? {
            #[cfg(feature = "aot")]
            NativeAction::Linked { slot, .. } => Some(NativeAction::Linked { slot, fresh: false }),
            #[cfg(feature = "jit")]
            NativeAction::SelectJit => self
                .persistent
                .borrow()
                .jit
                .resume(frame.code_id(), frame.func_index)
                .map(|(slot, code)| NativeAction::ResumeJit(slot, code)),
            #[cfg(feature = "jit")]
            NativeAction::ResumeJit(..) => unreachable!(),
        }
    }

    /// Run compiled segments iteratively. Only direct ordinary calls push
    /// above the starting depth. Any other transfer returns to VM dispatch.
    /// This bounds Rust stack use even for deep recursive JS calls.
    pub(super) fn native_step(
        &mut self,
        modules: &BytecodeGraph<'_>,
        action: NativeAction,
    ) -> Result<Option<Step>, InterpError> {
        #[cfg(feature = "jit")]
        let action = match action {
            NativeAction::SelectJit => match self.select_jit_frame()? {
                Some(action) => {
                    if let NativeAction::ResumeJit(slot, _) = &action {
                        if let Some(value) = self.optimized_entry(*slot) {
                            return self.complete_return(modules, value).map(Some);
                        }
                    }
                    action
                }
                None => return Ok(None),
            },
            resume => resume,
        };
        let floor = self.frames.len();
        let mut action = action;
        loop {
            let result = self.run_segment(modules, &mut action);
            match result {
                Err(error) => {
                    if matches!(error, InterpError::Throw(_)) {
                        self.top().native_action = Some(action);
                    }
                    return Err(error);
                }
                // Keep the suspended caller, live locals, handlers and roots.
                // This frame will finish in the interpreter without OSR churn.
                Ok(Exit::Deopt) => return Ok(Some(Step::More)),
                Ok(Exit::Resume) => {
                    self.top().native_action = Some(action);
                    return Ok(Some(Step::More));
                }
                Ok(Exit::Suspend(ins)) => {
                    self.top().native_action = Some(action);
                    return self.suspend_instruction(modules, ins).map(Some);
                }
                Ok(Exit::Return(value)) => {
                    // Never resume below the frame that entered this step.
                    // A native builtin can be driving only its own callback.
                    if self.frames.len() == floor {
                        return self.complete_return(modules, value).map(Some);
                    }
                    let dst = self.top().ret_dst;
                    self.discard_frame();
                    self.deliver_caller_value(dst, value);
                    if !self.can_chain() {
                        return Ok(Some(Step::More));
                    }
                    action = self.top().native_action.take().expect("compiled caller");
                }
                Ok(Exit::Call(ins)) => {
                    self.top().native_action = Some(action);
                    let depth = self.frames.len();
                    if let Some(next) = self.direct_call(ins)? {
                        self.finish_tail_call(modules, depth);
                        action = next;
                    } else {
                        self.dispatch_call(modules, ins)?;
                        return Ok(Some(Step::More));
                    }
                }
            }
            // Each internal transfer replaces one Step::More. At the last
            // tick the outer dispatcher must get a real GC safe point.
            if self.dispatch_depth == 1 {
                self.poll_countdown -= 1;
            }
        }
    }

    fn can_chain(&self) -> bool {
        self.dispatch_depth != 1 || self.poll_countdown > 1
    }

    fn native_entry(
        &mut self,
        _index: usize,
        action: &mut NativeAction,
    ) -> Result<Entry, InterpError> {
        Ok(match action {
            #[cfg(feature = "jit")]
            NativeAction::SelectJit => unreachable!(),
            #[cfg(feature = "jit")]
            NativeAction::ResumeJit(_, code) => code
                .entry(_index)
                .map_err(|e| InterpError::Internal(e.to_string()))?,
            #[cfg(feature = "aot")]
            NativeAction::Linked { slot, fresh } => {
                let code = self
                    .linked
                    .as_mut()
                    .ok_or_else(|| InterpError::Internal("wrong AOT module".into()))?;
                let entry = *code
                    .entries
                    .get(*slot)
                    .ok_or_else(|| InterpError::Internal("missing AOT function".into()))?;
                // A continue through a finally can resume at PC zero.
                if std::mem::take(fresh) {
                    code.counts[*slot] += 1;
                }
                entry
            }
        })
    }

    fn run_segment(
        &mut self,
        modules: &BytecodeGraph<'_>,
        action: &mut NativeAction,
    ) -> Result<Exit, InterpError> {
        let frame = self.frames.last().expect("active native frame");
        let index = frame.func_index;
        let realm = frame
            .realm_id
            .ok_or_else(|| InterpError::Internal("native frame lacks realm".into()))?;
        let entry = self.native_entry(index, action)?;
        self.activate_realm(realm)?;
        let mut scratch = Scratch::default();
        let mut host = FrameHost::new(self, modules);
        #[cfg(feature = "jit")]
        if let NativeAction::ResumeJit(_, code) = action {
            scratch.hot_calls = code.hot_calls();
        }
        host.action = Some(action);
        // SAFETY: the selected Rc owns the JIT entry, or the synchronous
        // linked invocation owns the matching table. Both use the verified
        // module of this frame. All cache and frame borrows end before entry.
        let result = unsafe { host.segment(entry, &mut scratch) };
        if scratch.numeric_slow_paths
            | scratch.method_calls
            | scratch.loop_iterations
            | scratch.integer_branches
            | scratch.field_updates
            | scratch.element_adds
            | scratch.field_adds
            | scratch.elided_allocations
            != 0
        {
            match action {
                #[cfg(feature = "jit")]
                NativeAction::ResumeJit(slot, _) => self
                    .persistent
                    .borrow_mut()
                    .jit
                    .record_segment(*slot, &scratch),
                #[cfg(feature = "jit")]
                NativeAction::SelectJit => unreachable!(),
                #[cfg(feature = "aot")]
                NativeAction::Linked { slot, .. } => {
                    self.linked.as_mut().unwrap().optimizations[*slot].record(&scratch)
                }
            }
        }
        result
    }
}

#[cfg(any(feature = "jit", feature = "aot"))]
mod direct;

#[cfg(feature = "aot")]
pub(super) struct LinkedCode {
    // Keep all decoded bodies alive. A retained function from a prior
    // invocation may have the same filename and local index, but can never
    // share the identity of one of these live allocations.
    modules: Vec<(Rc<BytecodeModule>, usize)>,
    entries: Vec<Entry>,
    traces: Vec<Vec<crate::trace::LinkedLoop>>,
    regions: Vec<Vec<Rc<js_bytecode::region::Region>>>,
    counts: Vec<u64>,
    properties: Vec<crate::property_ic::PropertyCache>,
    sites: Vec<crate::call_ic::CallCache>,
    optimizations: Vec<crate::OptimizationStats>,
}

#[cfg(feature = "aot")]
impl LinkedCode {
    fn slot(&self, frame: &CallFrame) -> Option<usize> {
        let module = frame.stored_module()?;
        self.modules.iter().find_map(|(m, base)| {
            std::ptr::eq(m.as_ref(), module).then_some(*base + frame.func_index)
        })
    }
}

#[cfg(feature = "aot")]
impl Interpreter {
    /// Install trusted native bodies for the lifetime of this interpreter.
    ///
    /// # Safety
    /// All pointers must match the verified bytecode in module order and
    /// remain executable until the interpreter is consumed or dropped.
    pub unsafe fn install_aot(
        &mut self,
        modules: &[Rc<BytecodeModule>],
        entries: &[Entry],
    ) -> Result<(), &'static str> {
        // SAFETY: the legacy table carries no separate numeric loops.
        unsafe { self.install_aot_traces(modules, entries, &[]) }
    }

    /// Install an AOT v9 table and its separately compiled numeric loops.
    ///
    /// # Safety
    /// The entry contract of [Self::install_aot] applies to both tables.
    /// Each loop pointer must be the kernel for its given slot and PC.
    pub unsafe fn install_aot_traces(
        &mut self,
        modules: &[Rc<BytecodeModule>],
        entries: &[Entry],
        kernels: &[js_codegen::trace::LinkedTrace],
    ) -> Result<(), &'static str> {
        let mut offset = 0;
        let mut records = Vec::with_capacity(modules.len());
        for module in modules {
            records.push((module.clone(), offset));
            offset += module.functions.len() + 1;
        }
        if offset != entries.len() || records.is_empty() || self.linked.is_some() {
            return Err("invalid AOT entry table");
        }
        let mut traces = (0..offset).map(|_| Vec::new()).collect::<Vec<_>>();
        for k in kernels {
            let slot = k.slot as usize;
            let sites = traces.get_mut(slot).ok_or("invalid AOT loop slot")?;
            let (module, base) = &records[records.partition_point(|(_, base)| *base <= slot) - 1];
            let plan = js_codegen::trace::Plan::new(module, slot - base, k.head as usize)
                .ok_or("invalid AOT loop header")?;
            // SAFETY: the trusted same-version object was generated from
            // these exact instructions and stays linked until VM teardown.
            let kernel = unsafe { k.bind(&plan) };
            sites.push(crate::trace::LinkedLoop {
                head: k.head,
                plan,
                kernel,
            });
        }
        self.linked = Some(LinkedCode {
            traces,
            modules: records,
            entries: entries.to_vec(),
            regions: modules
                .iter()
                .flat_map(|module| {
                    std::iter::once(&module.main)
                        .chain(&module.functions)
                        .map(|func| {
                            js_bytecode::region::plans(module, func)
                                .into_iter()
                                .map(|(_, guard)| Rc::new(guard))
                                .collect()
                        })
                })
                .collect(),
            counts: vec![0; offset],
            properties: entries.iter().map(|_| Default::default()).collect(),
            sites: entries.iter().map(|_| Default::default()).collect(),
            optimizations: vec![Default::default(); entries.len()],
        });
        Ok(())
    }

    /// Consume the VM before returning to the linked caller.
    pub fn finish_aot(mut self) -> crate::AotStats {
        let Some(linked) = self.linked.take() else {
            return Default::default();
        };
        crate::AotStats {
            entries: linked.counts,
            optimizations: linked.optimizations,
            call_ic: linked.sites.into_iter().map(|cache| cache.stats).collect(),
            property_ic: linked
                .properties
                .into_iter()
                .map(|cache| cache.stats)
                .collect(),
        }
    }

    /// Run a linked script through normal dispatch. Consume this interpreter
    /// so no entry pointer can outlive the synchronous invocation.
    ///
    /// # Safety
    /// Entries must be trusted live host code in module order, starting with
    /// the script, compiled for this exact module and the current ABI.
    pub unsafe fn run_aot_report(
        self,
        module: Rc<BytecodeModule>,
        entries: &[Entry],
        counts: &mut Vec<u64>,
    ) -> Result<Value, RuntimeError> {
        let mut stats = crate::AotStats::default();
        // SAFETY: both APIs require live code for the exact verified module.
        let result = unsafe { self.run_aot_profiled(module, entries, &mut stats) };
        *counts = stats.entries;
        result
    }

    /// Execute a linked script and record per-body property IC activity.
    ///
    /// # Safety
    /// The contract of [`Interpreter::run_aot_report`] applies.
    pub unsafe fn run_aot_profiled(
        mut self,
        module: Rc<BytecodeModule>,
        entries: &[Entry],
        stats: &mut crate::AotStats,
    ) -> Result<Value, RuntimeError> {
        if module.is_module {
            return Err(self.runtime_error(
                &[&module],
                0,
                InterpError::Internal("linked ES modules require the engine module loader".into()),
            ));
        }
        // SAFETY: the caller supplies matching trusted code for this module.
        if let Err(msg) = unsafe { self.install_aot(std::slice::from_ref(&module), entries) } {
            return Err(self.runtime_error(&[&module], 0, InterpError::Internal(msg.into())));
        }
        let result = self.run_module_report(module);
        *stats = self.finish_aot();
        result
    }
}

#[cfg(any(feature = "jit", feature = "aot"))]
impl crate::OptimizationStats {
    pub(crate) fn record(&mut self, s: &Scratch) {
        self.loop_iterations += s.loop_iterations;
        self.integer_branches += s.integer_branches;
        self.field_updates += s.field_updates;
        self.element_adds += s.element_adds;
        self.field_adds += s.field_adds;
        self.elided_allocations += s.elided_allocations;
    }
}
