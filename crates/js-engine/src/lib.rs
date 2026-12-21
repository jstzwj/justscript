//! Embed JustScript in a Rust host.
//!
//! [`Engine`] compiles scripts to register bytecode and executes them with
//! the interpreter or optional Cranelift JIT. Reusing an engine preserves
//! its global environment, compiled functions and execution counters.
//! With the `aot` feature, use `Engine::compile_aot` to emit a relocatable
//! object and `Engine::run_linked` to call a trusted linked entry.

#[cfg(feature = "aot")]
pub mod aot;
pub mod config;
pub mod module;
pub mod engine;
mod module_eval;
mod module_link;

pub use config::{EngineConfig, ExecutionMode};
pub use module::{
    CompiledModule, FileModuleLoader, MemoryModuleLoader, ModuleError, ModuleLoader, ModuleStatus,
};
pub use engine::{Engine, EngineError, ExecOutcome, ExecutionOutcome, RunResult};

pub use js_runtime::gc::root::RootedValue;
pub use js_runtime::value::Value;
pub use js_vm::persistent::MemoryStats;

#[cfg(feature = "jit")]
pub use js_vm::{JitFallback, JitStats};

#[cfg(any(feature = "jit", feature = "aot"))]
pub use js_vm::{CallIcStats, OptimizationStats, PropertyIcStats};
#[cfg(feature = "aot")]
pub use js_vm::AotStats;
