//! Adapter between a verified native function and the current VM frame.
//! The caller owns code selection, frame setup and return/exception routing.

use super::*;
use js_codegen::abi::{self, Entry, Host, Scratch, Status};

#[cfg(all(test, feature = "native-tests"))]
mod tests;

struct FrameHost<'a> {
    vm: &'a mut Interpreter,
    modules: &'a BytecodeGraph<'a>,
    error: Option<InterpError>,
    #[cfg(all(test, feature = "native-tests"))]
    executed: Vec<Opcode>,
}

impl Host for FrameHost<'_> {
    fn registers(&mut self) -> &mut [Value] {
        &mut self.vm.top().registers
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
            #[cfg(all(test, feature = "native-tests"))]
            executed: Vec::new(),
        }
    }

    unsafe fn invoke(&mut self, entry: Entry, scratch: &mut Scratch) -> Result<Value, InterpError> {
        let depth = self.vm.frames.len();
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
        self.vm.poll_countdown = 1;
        match status {
            Status::Ok if scratch.result == abi::UNDEFINED => Ok(Value::undefined()),
            Status::Ok => Ok(self.registers()[scratch.result as usize].clone()),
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
    pub(super) fn try_jit_frame(
        &mut self,
        modules: &BytecodeGraph<'_>,
    ) -> Result<Option<Value>, InterpError> {
        use crate::JitFallback;
        let frame = self.frames.last().expect("pending JIT frame");
        let Some(module) = frame.stored_module() else {
            return Ok(None);
        };
        let index = frame.func_index;
        let realm = frame
            .realm_id
            .ok_or_else(|| InterpError::Internal("JIT frame lacks realm".into()))?;
        let special = if module.is_module {
            Some(JitFallback::Module)
        } else if frame.is_construct {
            Some(JitFallback::Constructor)
        } else if frame.async_promise.is_some() {
            Some(JitFallback::Async)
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
        self.activate_realm(realm)?;
        let entry = executable
            .entry(index)
            .map_err(|e| InterpError::Internal(e.to_string()))?;
        let mut scratch = Scratch::default();
        self.persistent.borrow_mut().jit.entered(slot);
        // SAFETY: the cache key is the top frame's immutable CodeId and index.
        // The local Rc keeps the finalized code alive. No cache, frame or
        // function borrow crosses into code that can reenter the interpreter.
        let result = unsafe { FrameHost::new(self, modules).invoke(entry, &mut scratch) };
        if scratch.numeric_slow_paths != 0 {
            self.persistent
                .borrow_mut()
                .jit
                .record_slow_paths(slot, scratch.numeric_slow_paths);
        }
        result.map(Some)
    }
}

#[cfg(feature = "aot")]
impl Interpreter {
    /// Enter a linked script after restoring its verified runtime tables.
    ///
    /// # Safety
    /// The caller must supply a trusted host-ABI entry and the exact module
    /// packaged with it. The linked code must remain live for this call.
    pub unsafe fn run_aot_report(
        &mut self,
        module: Rc<BytecodeModule>,
        entry: Entry,
    ) -> Result<Value, RuntimeError> {
        let _roots = GcRoots::install(self);
        let code_id = self.register_script(&module)?;
        let modules = [&*module];
        let locals = build_locals(&module.main, &[]);
        self.prepare_module_frame(&modules, 0, locals, code_id)
            .map_err(|e| self.runtime_error(&modules, 0, e))?;
        #[cfg(feature = "jit")]
        {
            // VM helpers step this frame recursively. Its entry is already selected.
            self.top().jit_pending = false;
        }
        // SAFETY: the caller paired the entry and module. The VM has just
        // installed their fresh script frame, global bindings and GC roots.
        let outcome = unsafe { self.invoke_native_frame(&modules, entry) }
            .and_then(|value| self.complete_return(&modules, value));
        match outcome {
            Ok(Step::Done(value)) => Ok(value),
            Err(error) => {
                // Record source locations through the ordinary VM unwinder.
                let error = self
                    .handle_exception(&modules, error, 0)
                    .err()
                    .unwrap_or_else(|| {
                        InterpError::Internal("unexpected AOT exception handler".into())
                    });
                Err(self.runtime_error(&modules, 0, error))
            }
            _ => Err(self.runtime_error(
                &modules,
                0,
                InterpError::Internal("unexpected AOT control transfer".into()),
            )),
        }
    }
}
