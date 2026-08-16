//! The JustScript engine: the single top-level API users call.
//!
//! [`Engine`] ties the pipeline together:
//! ```text
//!   source --js_parser--> Program
//!          --js_bytecode--> BytecodeModule
//!          --[Interp]: js_vm::Interpreter
//!           [Jit]:    js_codegen::jit
//!           [Aot]:    js_codegen::aot
//! ```
//!
//! The execution mode is chosen per [`Engine`] via [`EngineConfig`], so the
//! same source can be run interpreted, JIT-compiled or AOT-compiled with no
//! code changes at the call site.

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
