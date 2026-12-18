//! Adapter between a verified native function and the current VM frame.
//! The caller owns code selection, frame setup and return/exception routing.

use super::*;
#[cfg(any(feature = "jit", feature = "aot"))]
use crate::frame::NativeAction;

use js_codegen::abi::{self, Entry, Host, Scratch, Status};

enum Exit {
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
    #[cfg(any(feature = "jit", feature = "aot"))]
    action: Option<&'a NativeAction>,
    #[cfg(all(test, feature = "native-tests"))]
    executed: Vec<Opcode>,
}

impl Host for FrameHost<'_> {
    fn registers(&mut self) -> &mut [Value] {
        &mut self.vm.top().registers
    }

    #[cfg(any(feature = "jit", feature = "aot"))]
    fn try_property(&mut self, pc: u32) -> bool {
        let frame = self.vm.frames.last_mut().expect("native frame");
        match self.action {
            #[cfg(feature = "jit")]
            Some(NativeAction::ResumeJit(slot, _)) => self
                .vm
                .persistent
                .borrow_mut()
                .jit
                .properties(*slot)
                .access(frame, pc),
            #[cfg(feature = "aot")]
            Some(NativeAction::Linked { .. }) => {
                self.vm.linked.as_mut().expect("active object").properties[frame.func_index]
                    .access(frame, pc)
            }
            _ => false,
        }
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
    fn new(vm: &'a mut Interpreter, modules: &'a BytecodeGraph<'a>) -> Self {
        Self {
            vm,
            modules,
            error: None,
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
                Ok(Exit::Suspend(_)) => {
                    return Err(InterpError::Internal(
                        "suspension requires the VM dispatcher".into(),
                    ))
                }
                Ok(Exit::Call(ins)) => {
                    let (callee, args, this) = self.vm.ordinary_operands(ins);
                    self.vm
                        .call_value(self.modules, callee, args, this)
                        .map(|v| {
                            self.vm.top().registers[ins.a as usize] = v;
                        })
                }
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
        if status != Status::Call {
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
                    .filter(|ins| matches!(ins.op, Opcode::Call | Opcode::CallMethod))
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

    /// Called exactly once before fetching the first bytecode of a fresh frame.
    /// None means the interpreter may execute that frame from its current PC.
    fn select_jit_frame(&mut self) -> Result<Option<NativeAction>, InterpError> {
        use crate::JitFallback;
        let frame = self.frames.last().expect("pending JIT frame");
        let Some(module) = frame.stored_module() else {
            return Ok(None);
        };
        let index = frame.func_index;
        let special = if module.is_module {
            Some(JitFallback::Module)
        } else if frame.is_construct {
            Some(JitFallback::Constructor)
        } else {
            None
        };
        let selected = self.persistent.borrow_mut().jit.select(
            module,
            frame.code_id(),
            index,
            self.jit_threshold.expect("JIT enabled"),
            special,
        )?;
        let Some((slot, executable)) = selected else {
            return Ok(None);
        };
        self.persistent.borrow_mut().jit.entered(slot);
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
        if self
            .linked
            .as_ref()
            .is_some_and(|code| code.id == frame.code_id())
            && !frame.is_construct
        {
            return Some(NativeAction::Linked { fresh: true });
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
            NativeAction::Linked { .. } => Some(NativeAction::Linked { fresh: false }),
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

    /// Dispatch one native segment. No Rust or machine stack frame stays
    /// live across an ordinary JS call. The existing VM return path fills
    /// ret_dst before dispatch resumes the caller at its saved PC.
    pub(super) fn native_step(
        &mut self,
        modules: &BytecodeGraph<'_>,
        action: NativeAction,
    ) -> Result<Option<Step>, InterpError> {
        #[cfg(feature = "jit")]
        let action = match action {
            NativeAction::SelectJit => match self.select_jit_frame()? {
                Some(action) => action,
                None => return Ok(None),
            },
            resume => resume,
        };
        let frame = self.frames.last().expect("active native frame");
        let index = frame.func_index;
        let realm = frame
            .realm_id
            .ok_or_else(|| InterpError::Internal("native frame lacks realm".into()))?;
        let mut action = action;
        let entry = match &mut action {
            #[cfg(feature = "jit")]
            NativeAction::SelectJit => unreachable!(),
            #[cfg(feature = "jit")]
            NativeAction::ResumeJit(_, code) => code
                .entry(index)
                .map_err(|e| InterpError::Internal(e.to_string()))?,
            #[cfg(feature = "aot")]
            NativeAction::Linked { fresh } => {
                let code = self
                    .linked
                    .as_mut()
                    .filter(|c| c.id == frame.code_id())
                    .ok_or_else(|| InterpError::Internal("wrong AOT module".into()))?;
                let entry = *code
                    .entries
                    .get(index)
                    .ok_or_else(|| InterpError::Internal("missing AOT function".into()))?;
                // A continue through a finally can resume at PC zero.
                if std::mem::take(fresh) {
                    code.counts[index] += 1;
                }
                entry
            }
        };
        self.activate_realm(realm)?;
        let mut scratch = Scratch::default();
        let mut host = FrameHost::new(self, modules);
        host.action = Some(&action);
        // SAFETY: the selected Rc owns the JIT entry, or the synchronous
        // linked invocation owns the matching table. Both use the verified
        // module of this frame. All cache and frame borrows end before entry.
        let result = unsafe { host.segment(entry, &mut scratch) };
        #[cfg(feature = "jit")]
        if let NativeAction::ResumeJit(slot, _) = &action {
            if scratch.numeric_slow_paths != 0 {
                self.persistent
                    .borrow_mut()
                    .jit
                    .record_slow_paths(*slot, scratch.numeric_slow_paths);
            }
        }
        // A throwing helper leaves this frame installed. The dispatcher
        // either pops it, or selects its catch/finally PC before reentry.
        match result {
            Err(error) => {
                if matches!(error, InterpError::Throw(_)) {
                    self.top().native_action = Some(action);
                }
                Err(error)
            }
            Ok(Exit::Resume) => {
                self.top().native_action = Some(action);
                Ok(Some(Step::More))
            }
            Ok(Exit::Suspend(ins)) => {
                // NativeScope has ended. Save the tier before a generator
                // check-in or an await reaction takes ownership of this frame.
                self.top().native_action = Some(action);
                self.suspend_instruction(modules, ins).map(Some)
            }
            Ok(Exit::Return(value)) => self.complete_return(modules, value).map(Some),
            Ok(Exit::Call(ins)) => {
                self.top().native_action = Some(action);
                self.call_ordinary(modules, ins)?;
                Ok(Some(Step::More))
            }
        }
    }
}

#[cfg(feature = "aot")]
pub(super) struct LinkedCode {
    id: js_runtime::code::CodeId,
    entries: Vec<Entry>,
    counts: Vec<u64>,
    properties: Vec<crate::property_ic::PropertyCache>,
}

#[cfg(feature = "aot")]
impl Interpreter {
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
        let _roots = GcRoots::install(&mut self);
        let modules = [&*module];
        if entries.len() != module.functions.len() + 1 {
            return Err(self.runtime_error(
                &modules,
                0,
                InterpError::Internal("AOT function count mismatch".into()),
            ));
        }
        let id = self.register_script(&module)?;
        self.linked = Some(LinkedCode {
            id,
            entries: entries.to_vec(),
            counts: vec![0; entries.len()],
            properties: entries.iter().map(|_| Default::default()).collect(),
        });
        let locals = build_locals(&module.main, &[]);
        let result = self.run_module_in_graph_report(&modules, 0, locals, id);
        let linked = self.linked.take().unwrap();
        stats.entries = linked.counts;
        stats.property_ic = linked
            .properties
            .into_iter()
            .map(|cache| cache.stats)
            .collect();
        result
    }
}
