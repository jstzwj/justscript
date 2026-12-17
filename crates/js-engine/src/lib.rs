//! Embed JustScript in a Rust host.
//!
//! [`Engine`] compiles scripts to register bytecode and executes them with
//! the interpreter or optional Cranelift JIT. Reusing an engine preserves
//! its global environment, compiled functions and execution counters.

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

pub use js_runtime::value::Value;

#[cfg(feature = "jit")]
pub use js_vm::{JitFallback, JitStats};
