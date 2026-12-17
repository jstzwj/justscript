//! Rust host for a trusted, statically linked JustScript object.
//! The only data passed through the platform ABI are pointers and integers.

use crate::{Engine, EngineError, Value};
use js_codegen::{abi::Entry, aot::decode_script};
use std::ffi::c_void;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::rc::Rc;

/// Signature of the exported `justscript_entry` symbol.
pub type LinkedEntry = unsafe extern "C" fn(*mut c_void) -> u32;

struct Invocation {
    vm: js_vm::Interpreter,
    result: Option<Result<Value, EngineError>>,
}

fn fault(message: impl Into<String>) -> EngineError {
    EngineError::Fault(js_vm::EngineFault::new(message, None, Vec::new()))
}

impl Engine {
    /// Invoke a linked script in this engine's realm with its instruction budget.
    ///
    /// # Safety
    /// The entry must come from a trusted JustScript object for the host target
    /// and this version of the runtime. It must call the runtime synchronously
    /// exactly once and must not retain any pointer beyond the call.
    pub unsafe fn run_linked(&mut self, entry: LinkedEntry) -> Result<Value, EngineError> {
        let mut call = Invocation {
            vm: self.new_interpreter(),
            result: None,
        };
        // SAFETY: the entry contract guarantees exclusive access to this live
        // invocation through justscript_runtime_v1 for the duration of the call.
        let status = unsafe { entry((&mut call as *mut Invocation).cast()) };
        match (status, call.result) {
            (0, Some(Ok(value))) => Ok(value),
            (1, Some(Err(error))) => Err(error),
            _ => Err(fault("invalid linked AOT entry result")),
        }
    }
}

/// Resolved by the linker for the object wrapper. Rust unwinding must stop
/// before it reaches the generated C frame.
///
/// # Safety
/// Only the generated wrapper may call this function. The host pointer must
/// be the exclusive live invocation from Engine::run_linked. The byte slice
/// and matching body must be valid for the duration of the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn justscript_runtime_v1(
    host: *mut c_void,
    data: *const u8,
    len: usize,
    body: Entry,
) -> u32 {
    // SAFETY: the generated entry forwards the unmodified invocation pointer.
    let call = unsafe { &mut *host.cast::<Invocation>() };
    let result = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: both fields refer to the same read-only object data section.
        let bytes = unsafe { std::slice::from_raw_parts(data, len) };
        let module = decode_script(bytes).map_err(|e| fault(e.to_string()))?;
        // SAFETY: the wrapper supplies its own verified data and native body.
        unsafe { call.vm.run_aot_report(Rc::new(module), body) }.map_err(EngineError::from)
    }))
    .unwrap_or_else(|_| Err(fault("panic in linked AOT runtime")));
    let status = u32::from(result.is_err());
    call.result = Some(result);
    status
}
