//! Rust host for a trusted, statically linked JustScript object.
//! The only data passed through the platform ABI are pointers and integers.

use crate::{AotStats, Engine, EngineError, Value};
use js_codegen::{abi::Entry, aot::decode_script};
use std::ffi::c_void;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::rc::Rc;

/// Signature of the exported `justscript_entry` symbol.
pub type LinkedEntry = unsafe extern "C" fn(*mut c_void) -> u32;

struct Invocation {
    vm: Option<js_vm::Interpreter>,
    stats: AotStats,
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
        // SAFETY: both APIs have the same synchronous linked entry contract.
        unsafe { self.run_linked_with_stats(entry) }.0
    }

    /// Run an object and count actual native invocations in bytecode order.
    /// Index zero denotes the script. Resuming a caller does not count twice.
    /// Counts are also available when execution throws or exhausts the budget.
    ///
    /// # Safety
    /// The entry must satisfy the contract of [`Engine::run_linked`].
    pub unsafe fn run_linked_with_stats(
        &mut self,
        entry: LinkedEntry,
    ) -> (Result<Value, EngineError>, Vec<u64>) {
        // SAFETY: both APIs have the same synchronous entry contract.
        let (result, stats) = unsafe { self.run_linked_profiled(entry) };
        (result, stats.entries)
    }

    /// Run a linked script with per-function entry and property cache counts.
    ///
    /// # Safety
    /// The entry must satisfy the contract of [`Engine::run_linked`].
    pub unsafe fn run_linked_profiled(
        &mut self,
        entry: LinkedEntry,
    ) -> (Result<Value, EngineError>, AotStats) {
        let mut call = Invocation {
            vm: Some(self.new_interpreter()),
            stats: AotStats::default(),
            result: None,
        };
        // SAFETY: the entry contract guarantees exclusive access to this live
        // invocation through justscript_runtime_v2 for the duration of the call.
        let status = unsafe { entry((&mut call as *mut Invocation).cast()) };
        let result = match (status, call.result) {
            (0, Some(Ok(value))) => Ok(value),
            (1, Some(Err(error))) => Err(error),
            _ => Err(fault("invalid linked AOT entry result")),
        };
        (result, call.stats)
    }
}

/// Resolved by the linker for the object wrapper. Rust unwinding must stop
/// before it reaches the generated C frame.
///
/// # Safety
/// Only the generated wrapper may call this function. The host pointer must
/// be the exclusive live invocation from Engine::run_linked. The byte slice
/// and matching table of count entries must be valid for the duration of the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn justscript_runtime_v2(
    host: *mut c_void,
    data: *const u8,
    len: usize,
    table: *const Entry,
    count: usize,
) -> u32 {
    // SAFETY: the generated entry forwards the unmodified invocation pointer.
    let call = unsafe { &mut *host.cast::<Invocation>() };
    let result = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: both fields refer to the same read-only object data section.
        let bytes = unsafe { std::slice::from_raw_parts(data, len) };
        let module = decode_script(bytes).map_err(|e| fault(e.to_string()))?;
        let vm = call
            .vm
            .take()
            .ok_or_else(|| fault("repeated AOT invocation"))?;
        // SAFETY: the linker fills the aligned table. Its entries match this
        // module and remain valid until the generated wrapper returns.
        let entries = unsafe { std::slice::from_raw_parts(table, count) };
        unsafe { vm.run_aot_profiled(Rc::new(module), entries, &mut call.stats) }
            .map_err(EngineError::from)
    }))
    .unwrap_or_else(|_| Err(fault("panic in linked AOT runtime")));
    let status = u32::from(result.is_err());
    call.result = Some(result);
    status
}
