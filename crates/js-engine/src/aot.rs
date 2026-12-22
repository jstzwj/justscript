//! Rust host for a trusted, statically linked JustScript object.
//! The only data passed through the platform ABI are pointers and integers.

use crate::module::{MemoryModuleLoader, ModuleGraph, ModuleIdentity, ModuleLoader, ModuleType};
use crate::{AotStats, Engine, EngineError, Value};
use js_codegen::{abi::Entry, aot::decode_bundle};
use std::ffi::c_void;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::rc::Rc;

/// Signature of the exported `justscript_entry` symbol.
pub type LinkedEntry = unsafe extern "C" fn(*mut c_void) -> u32;

#[derive(Default)]
struct EmbeddedLoader {
    sources: MemoryModuleLoader,
    paths: std::collections::HashMap<String, std::collections::BTreeMap<String, String>>,
}

impl ModuleLoader for EmbeddedLoader {
    fn resolve(&self, referrer: Option<&str>, specifier: &str) -> Result<String, String> {
        if let Some(target) = referrer
            .and_then(|name| self.paths.get(name))
            .and_then(|paths| paths.get(specifier))
        {
            return Ok(target.clone());
        }
        self.sources.resolve(referrer, specifier)
    }
    fn load(&self, key: &str) -> Result<std::sync::Arc<str>, String> {
        self.sources.load(key)
    }
}

struct Invocation<'a> {
    engine: Option<&'a Engine>,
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
            engine: Some(self),
            stats: AotStats::default(),
            result: None,
        };
        // SAFETY: the entry contract guarantees exclusive access to this live
        // invocation through justscript_runtime_v8 for the duration of the call.
        let status = unsafe { entry((&mut call as *mut Invocation).cast()) };
        let result = match (status, call.result) {
            (0, Some(Ok(value))) => Ok(value),
            (1, Some(Err(error))) => Err(error),
            _ => Err(fault("invalid linked AOT entry result")),
        };
        (result, call.stats)
    }
}

/// Compatibility entry for M28 objects. v8 only appends requests to
/// the v7 helper protocol. Both versions share the same image and scratch.
///
/// # Safety
/// The generated wrapper must satisfy the contract of [`justscript_runtime_v8`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn justscript_runtime_v7(
    host: *mut c_void,
    data: *const u8,
    len: usize,
    table: *const Entry,
    count: usize,
) -> u32 {
    // SAFETY: v7 wrappers pass the same arguments and a subset of requests.
    unsafe { justscript_runtime_v8(host, data, len, table, count) }
}

/// Resolved by the linker for the object wrapper. Rust unwinding must stop
/// before it reaches the generated C frame.
///
/// # Safety
/// Only the generated wrapper may call this function. The host pointer must
/// be the exclusive live invocation from Engine::run_linked. The byte slice
/// and matching table of count entries must be valid for the duration of the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn justscript_runtime_v8(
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
        let (modules, paths): (Vec<_>, Vec<_>) = decode_bundle(bytes)
            .map_err(|e| fault(e.to_string()))?
            .into_iter()
            .map(|m| (Rc::new(m.bytecode), m.resolutions))
            .unzip();
        let engine = call
            .engine
            .take()
            .ok_or_else(|| fault("repeated AOT invocation"))?;
        let mut vm = engine.new_interpreter();
        // SAFETY: the generated entry supplies the table in the same order as
        // the object image. The interpreter is consumed before we return.
        let entries = unsafe { std::slice::from_raw_parts(table, count) };
        unsafe { vm.install_aot(&modules, entries) }.map_err(fault)?;
        let entry = &modules[0];
        let result =
            if !entry.is_module && modules.len() == 1 && entry.dynamic_import_requests.is_empty() {
                vm.run_module_report(entry.clone())
                    .map_err(EngineError::from)
            } else {
                let mut graph = ModuleGraph::default();
                let mut loader = EmbeddedLoader::default();
                for (m, resolutions) in modules.iter().zip(paths).filter(|(m, _)| m.is_module) {
                    let source = m
                        .source
                        .as_ref()
                        .ok_or_else(|| fault("AOT module source missing"))?;
                    if graph
                        .precompiled
                        .insert(source.name.clone(), m.clone())
                        .is_some()
                    {
                        return Err(fault("duplicate AOT module"));
                    }
                    loader.paths.insert(source.name.clone(), resolutions);
                    loader
                        .sources
                        .insert(source.name.clone(), source.src.clone());
                }
                let name = entry
                    .source
                    .as_ref()
                    .ok_or_else(|| fault("AOT entry source missing"))?
                    .name
                    .clone();
                if entry.is_module {
                    engine.run_module_graph(
                        ModuleIdentity::new(name, ModuleType::JavaScript),
                        &loader,
                        graph,
                        &mut vm,
                    )
                } else {
                    engine.run_script_graph(name, entry.clone(), &loader, graph, &mut vm)
                }
                .map(|r| r.value)
            };
        call.stats = vm.finish_aot();
        result
    }))
    .unwrap_or_else(|_| Err(fault("panic in linked AOT runtime")));
    let status = u32::from(result.is_err());
    call.result = Some(result);
    status
}
