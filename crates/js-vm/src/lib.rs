//! The JustScript register bytecode interpreter.
//!
//! The VM runs verified modules in a JavaScript realm. It implements call
//! frames, built-ins, generators and Promise jobs. It is the current execution
//! backend and the semantic reference for future native compilation.

pub mod agent;
pub mod builtins;
pub mod dispose;
pub mod error;
pub mod frame;
pub mod interp;
#[cfg(feature = "jit")]
mod jit;
#[cfg(feature = "jit")]
pub use jit::{JitFallback, JitStats};
#[cfg(any(feature = "jit", feature = "aot"))]
mod call_ic;
#[cfg(any(feature = "jit", feature = "aot"))]
mod sites;
#[cfg(any(feature = "jit", feature = "aot"))]
pub use call_ic::{CallIcStats, OptimizationStats};
#[cfg(any(feature = "jit", feature = "aot"))]
mod property_ic;
mod prototype;
mod trace;
#[cfg(any(feature = "jit", feature = "aot"))]
pub use property_ic::PropertyIcStats;
#[cfg(feature = "aot")]
pub use property_ic::AotStats;
pub mod persistent;
pub mod regex;

pub use error::{EngineFault, JsException, RuntimeError, RuntimeFrame};
pub use frame::CallFrame;
pub use interp::{
    DynamicImportError, DynamicImportRequest, InterpError, Interpreter, ModuleExecution,
};

/// The evaluation status of a Module Record (ECMA-262 cyclic-module status
/// slot). Lives in the VM layer so the interpreter (`ReadyForSyncExecution`,
/// deferred-namespace evaluation) and the engine (the module evaluation driver)
/// share ONE source of truth — keyed by graph slot, held in an
/// `Rc<RefCell<Vec<ModuleEvaluationState>>>` on the `ModuleGraph` and mirrored
/// into every `Interpreter`, so a deferred namespace `[[Get]]` reads the LIVE
/// status while a module is mid-(async-)evaluation (no competing boolean table).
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

/// The per-Module-Record evaluation state: status PLUS the cached evaluation
/// error (the original thrown `Value`, present only when `status == Errored`).
///
/// This pairs the two so the engine (the module-evaluation driver, via
/// `fail_module`) and the interpreter (synchronous deferred-namespace
/// evaluation, via `evaluate_deferred_sync`) share ONE source of truth for both
/// the status transition AND the cached error — a deferred module that threw
/// during synchronous evaluation is read back by a later namespace `[[Get]]` or
/// a `dynamic import(...)` as the SAME error object (not a fresh `TypeError`),
/// and its body is never re-run. Holds `Option<Value>` (not `Copy`); access
/// clones the error `Value`.
#[derive(Clone, Debug)]
pub struct ModuleEvaluationState {
    /// The cyclic-module status slot.
    pub status: ModuleStatus,
    /// The original thrown value when `status == Errored`; `None` otherwise.
    pub error: Option<js_runtime::value::Value>,
}

impl ModuleEvaluationState {
    /// Fresh `Unlinked` state with no cached error (the entry appended next to
    /// each `modules.push` in `load_module_graph`).
    pub fn unlinked() -> Self {
        Self {
            status: ModuleStatus::Unlinked,
            error: None,
        }
    }
}
