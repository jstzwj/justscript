//! The JustScript bytecode interpreter.
//!
//! Executes a [`js_bytecode::BytecodeModule`] against a [`js_runtime`] realm.
//! This is the *baseline* execution backend; the JIT and AOT backends in
//! [`js_codegen`] are faster paths for hot code.
//!
//! **Skeleton state:** the dispatch loop and frame/stack types are in place;
//! opcode semantics land incrementally.

pub mod builtins;
pub mod dispose;
pub mod error;
pub mod frame;
pub mod interp;
pub mod persistent;
pub mod regex;
pub mod stack;

pub use error::{EngineFault, JsException, RuntimeError, RuntimeFrame};
pub use frame::CallFrame;
pub use interp::{DynamicImportRequest, InterpError, Interpreter, ModuleExecution};
pub use stack::OperandStack;

/// The evaluation status of a Module Record (ECMA-262 cyclic-module status
/// slot). Lives in the VM layer so the interpreter (`ReadyForSyncExecution`,
/// deferred-namespace evaluation) and the engine (the module evaluation driver)
/// share ONE source of truth — keyed by graph slot, held in an
/// `Rc<RefCell<Vec<ModuleStatus>>>` on the `ModuleGraph` and mirrored into every
/// `Interpreter`, so a deferred namespace `[[Get]]` reads the LIVE status while
/// a module is mid-(async-)evaluation (no competing boolean table).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ModuleStatus {
    /// Not yet loaded/linked (initial state on graph build).
    Unlinked,
    /// Linking is in progress.
    Linking,
    /// Linked and ready to evaluate.
    Linked,
    /// Synchronous evaluation is in progress.
    Evaluating,
    /// Evaluation crossed a top-level `await` and is running PromiseJobs.
    EvaluatingAsync,
    /// Evaluation completed (the body ran to the end, including any TLA).
    Evaluated,
    /// Evaluation (or linking) threw; the cached error propagates to importers.
    Errored,
}
