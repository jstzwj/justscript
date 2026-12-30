//! 执行状态域：`GeneratorState` / `AsyncGeneratorState` / `GeneratorTryState`、
//! `Completion` / `PendingControl`、显式资源管理（`DisposeKind` / `DisposableScope` /
//! `DisposeContinuation`）与共享 `yield*` 状态机的 `IteratorRecord`。阶段 4 从原
//! value.rs 机械搬出。

use super::*;
/// The suspended state of a generator: the pieces of a call frame that persist
/// between `.next()` calls. Lives in `js-runtime` (no `js-vm` types) so it can
/// be a `Value` variant; the VM converts to/from its `CallFrame` on resume.
#[derive(Debug)]
pub struct GeneratorState {
    /// Realm Record of the generator function. Resumption may happen from a
    /// different realm or a later execution, so the suspended execution
    /// context retains this independently of graph/code identity.
    pub realm_id: crate::code::RealmId,
    /// 阶段 6:生成器的普通对象身份(own properties + [[Prototype]]),
    /// 从 Value 变体的第二句柄移入此处。初始化时写入
    /// (`Value::generator_with_object`),此后冻结 —— `obj_as_object` 经
    /// `as_immutable()` 逃逸读取。
    pub object: JsObject,
    /// The Module Record instance this generator was born in (`None` for a
    /// generator created from Script/eval code, which has no Module Record).
    /// Stable identity for the instance — NOT a graph slot (the graph is gone
    /// by the time a generator is resumed across executions); the VM resolves
    /// it to the current graph slot at checkout. See `crate::code::ModuleInstanceId`.
    pub module_instance: Option<crate::code::ModuleInstanceId>,
    /// Stable, store-scoped identity of the defining bytecode. Identifies
    /// bytecode ONLY, never a module instance / realm / graph slot.
    pub code: crate::code::CodeId,
    /// A live function or suspended generator keeps its defining code registered.
    /// Native functions have no bytecode. The marker has no GC edges.
    pub code_owner: Option<std::rc::Rc<()>>,
    pub func_index: u32,
    pub pc: usize,
    pub locals: Vec<Cell>,
    /// 阶段 10：挂起帧的寄存器文件（整个 mem::take 换手，定长，取代旧
    /// 逐值 pop/push 的 operand-stack 快照）。
    pub registers: Vec<Value>,
    /// Original call arguments, retained so the arguments exotic object can be
    /// rebuilt when a generator frame is checked out (the live object is not
    /// itself serialised across suspension).
    pub arguments: Vec<Value>,
    /// `Rc` 共享(与 CallFrame/JsFunction 同源;checkout/checkin 间指针传递)。
    pub upvalues: std::rc::Rc<Vec<Cell>>,
    /// This invocation's extensible VariableEnvironment plus the captured
    /// outer chain, innermost first. Sloppy direct eval adds bindings here.
    /// 懒分配：普通帧终生 None（见 CallFrame::dynamic_environment）。
    pub dynamic_environment: Option<DynamicEnvironment>,
    pub outer_dynamic_environments: Vec<DynamicEnvironment>,
    /// Object Environment Records captured at generator creation.
    pub with_environments: Vec<Value>,
    /// Prepared identifier References that are live across a suspension in the
    /// RHS of an assignment/update expression.
    pub binding_references: PreparedBindings,
    /// 阶段 10：prepared member refs（PrepareMemberRef/PrepareSuperCall 钉住
    /// 的 base/key 值，id 与 binding_references 同一计数器空间）。`x[yield]`
    /// 的 computed key 在 prepare 与消费之间挂起时随帧整体换手。
    pub member_keys: Vec<Value>,
    /// Most recent non-empty ECMAScript statement completion value. This VM
    /// control state survives suspension independently of the operand stack.
    pub statement_completion: Option<Value>,
    pub private_brands: rustc_hash::FxHashMap<u32, u64>,
    pub private_environment_stack: Vec<rustc_hash::FxHashMap<u32, u64>>,
    pub this: Value,
    pub captured_this: Option<Cell>,
    /// Method [[HomeObject]], retained across generator suspension.
    pub home_object: Option<Value>,
    /// Direct eval in this lexical arrow chain applies the class-field
    /// initializer ContainsArguments restriction.
    pub reject_eval_arguments: bool,
    pub is_async: bool,
    /// Iterator record retained while a `yield*` expression is suspended.
    pub delegate: Option<IteratorRecord>,
    /// Active handlers must survive suspension just like locals and the stack.
    pub try_stack: Vec<GeneratorTryState>,
    /// Pending completion crossing a `finally`: set when an abrupt `return` or
    /// `throw` (including generator `.return()` / `.throw()`) hits an active
    /// finally handler. `FinallyEnd` consumes it.
    pub pending_completion: Option<Completion>,
    /// Disposable-resource scopes, serialized across suspension so a
    /// `using`/`await using` inside a generator disposes at the correct scope
    /// exit even when the body suspends in between.
    pub disposable_scopes: Vec<DisposableScope>,
    /// Pending completion crossing a `DisposeResources` boundary, serialized
    /// like [`Self::pending_completion`].
    pub pending_control: Option<PendingControl>,
    /// Async-generator request/await state. `None` for a synchronous generator
    /// or a started-but-not-yet-resumed async generator.
    pub async_state: Option<AsyncGeneratorState>,
    /// `true` once the body has completed; further `.next()` returns done.
    pub done: bool,
    /// `true` while the generator's saved state is checked out into a live VM
    /// frame. A synchronous generator cannot be resumed while executing.
    pub executing: bool,
    /// `false` until the first `.next()` (pc starts at 0).
    pub started: bool,
    /// Resume an already selected native body when its code is still live.
    /// The generator retains no executable pointers or compiler state.
    pub resume_native: bool,
}

/// The per-generator async state machine (ECMA-262 §27.6). `active_request`
/// is the request currently being executed; its promise is owned EXCLUSIVELY
/// by the active request and never leaves the generator before the request
/// settles (AsyncGeneratorResumeNext — a queued request is NOT dequeued while
/// the generator is executing). `await_site` records where the generator body
/// is suspended awaiting a promise (AsyncGeneratorYield step 8 / yield*), so a
/// promise reaction can resume exactly there.
#[derive(Clone, Debug)]
pub struct AsyncGeneratorState {
    /// The request currently being executed (or whose promise is pending
    /// await). `None` while the queue is drained between requests.
    pub active_request: Option<AsyncGeneratorRequest>,
    /// Requests waiting behind the active one (AsyncGeneratorQueue).
    pub queue: VecDeque<AsyncGeneratorRequest>,
    /// Where the body is suspended awaiting a promise. `None` when the
    /// generator is running (or between requests).
    pub await_site: Option<AsyncGeneratorAwaitSite>,
}

/// Where an async generator is suspended waiting on a promise. Determines how
/// a reaction (`fulfilled`/`rejected` with the settled value/reason) resumes
/// the body:
///
/// - `YieldValue`: plain `yield v` awaited `v` (AsyncGeneratorYield step 8). A
///   FULFILLED value ONLY completes the active request's IteratorResult
///   (`{value, done}`) — the body stays suspended at the `yield`. A REJECTION
///   is injected into the body as a throw at the `yield` expression (the
///   consumer's request promise rejects if the throw is uncaught). The body
///   resumes only on the next consumer request.
/// - `DelegateResult`: `yield*` awaited the delegate's `next()` result. The
///   settled value is the iterator result object; resume re-processes it
///   without re-calling `next()`.
/// - `DelegateValue`: `yield*` over an async-from-sync iterator awaited the
///   `.value` of an already-done result. The settled value is the final value;
///   complete the yield*.
/// - `ReturnExpression`: an explicit `return expr` awaited its expression;
///   resume at the following bytecode `Return` so enclosing `finally` blocks
///   still participate in completion routing.
/// - `ResumeReturn`: a consumer `.return(value)` awaited `value` before its
///   Return completion is delivered to the suspended generator body.
/// - `ReturnValue` / `CloseResult`: `yield*` awaited the value/close result
///   during `.return()` / `.throw()`; resume continues the close path.
#[derive(Clone, Debug)]
pub enum AsyncGeneratorAwaitSite {
    YieldValue,
    ReturnExpression,
    ResumeReturn,
    DelegateResult {
        resume_kind: GeneratorResumeKind,
    },
    DelegateValue {
        done: bool,
        resume_kind: GeneratorResumeKind,
    },
    ReturnValue,
    CloseResult {
        resume_kind: GeneratorResumeKind,
    },
}

#[derive(Clone, Debug)]
pub struct AsyncGeneratorRequest {
    pub kind: GeneratorResumeKind,
    pub value: Value,
    pub promise: JsObject,
}

/// The completion used to resume a suspended generator.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum GeneratorResumeKind {
    Next,
    Throw,
    Return,
}

/// A completion record carried across `finally` blocks. The plain `Return` and
/// `Throw` opcodes, plus generator `.return()` / `.throw()`, install a pending
/// completion when they cross an active `finally`; `FinallyEnd` consumes it to
/// either re-raise (Throw), finish the return (Return), or fall through
/// (Normal). `Normal` is represented by `None` at the frame level, so this enum
/// only carries the two abrupt variants.
#[derive(Clone, Debug)]
pub enum Completion {
    /// A `return value;` (or generator `.return(v)`) crossing a `finally`.
    Return(Value),
    /// A `throw value;` (or uncaught exception) crossing a `finally`.
    Throw(Value),
    /// A `break`/`continue` crossing a source-level `finally`.
    Jump {
        target_pc: usize,
        remaining_handlers: u16,
    },
}

/// Whether a [`DisposableResourceRecord`] releases synchronously or via the
/// async disposal protocol (ECMA-262 9.1.4.3 AddDisposableResource).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisposeKind {
    Sync,
    Async,
}

/// One resource captured by a `using`/`await using` declaration
/// (ECMA-262 9.1.4.1 DisposableResourceRecord).
#[derive(Clone, Debug)]
pub struct DisposableResourceRecord {
    /// The resource value. For an async `await using x = null` / `undefined`
    /// the record keeps `resource: undefined` and `method: None` so that scope
    /// exit still performs `Await(undefined)` (the spec records the resource
    /// even though there is no method to call).
    pub resource: Value,
    /// The dispose method, `None` when the resource has none (async
    /// null/undefined only). A sync `using` with null/undefined records NO
    /// resource at all — the declaration is a no-op binding.
    pub method: Option<Value>,
    pub kind: DisposeKind,
}

/// A single scope's disposable resources, released LIFO on scope exit
/// (ECMA-262 9.1.4.2 DisposableResourceStack). One entry per active
/// `using`/`await using` scope in a frame.
#[derive(Clone, Debug, Default)]
pub struct DisposableScope {
    pub resources: Vec<DisposableResourceRecord>,
}

/// A pending completion that crosses a `DisposeResources` boundary. When a
/// `return`/`throw`/`break`/`continue` leaves a scope holding disposable
/// resources, the VM records the pending control flow, runs the disposers, and
/// resumes the pending action afterwards. `Normal` is represented by `None` on
/// the frame, so this enum only carries the three abrupt variants.
#[derive(Clone, Debug)]
pub enum PendingControl {
    /// A `return value;` pending completion.
    Return(Value),
    /// A `throw value;` (or uncaught exception) pending completion.
    Throw(Value),
    /// A `break`/`continue` to `target_pc` pending completion.
    Jump { target_pc: usize },
}

/// The in-flight state of a `DisposeResources` sequence that was suspended
/// awaiting an async disposer. Carried inside [`AsyncContinuation`] so that
/// disposal survives multiple suspensions: the *remaining* records (still LIFO
/// pop-from-end order), the aggregation chain accumulated so far, the pending
/// completion to apply once disposal finishes, and whether a normal fall-through
/// was pending at suspension time (a disposer error must still turn it into a
/// thrown `%SuppressedError%`).
///
/// FROZEN (Round 7B.1): the interpreter may suspend and resume this structure
/// across any number of async disposers without losing resources or reordering
/// disposal; `remaining` is always the as-yet-unreleased tail of the original
/// declaration-order list, popped from the end.
#[derive(Clone, Debug)]
pub struct DisposeContinuation {
    /// Records not yet released (declaration order; LIFO pop-from-end).
    pub remaining: Vec<DisposableResourceRecord>,
    /// The error chain so far. `None` = no disposer error yet. When a new
    /// disposer throws, ECMA-262 DisposeResources wraps the *current* error as
    /// the new error's `suppressed` (the newest error becomes `error`), so this
    /// is `%SuppressedError% { error: new, suppressed: current }` once any
    /// disposer has failed.
    pub accumulated: Option<Value>,
    /// The pending completion to apply once all disposers run. `None` when the
    /// scope exited normally (no abrupt completion crossed the boundary).
    pub pending: Option<PendingControl>,
    /// True when disposal was triggered by a plain fall-through (no pending
    /// abrupt completion). A disposer error in this case is still thrown; a
    /// pending `throw` from the finally mechanism (`frame.completion`) may also
    /// be aggregated beneath it. `awaiting` is set once the sequence suspends on
    /// an async disposer, so a re-entrant `DisposeResources` from a nested
    /// scope does not clobber the in-flight aggregation.
    pub fallthrough: bool,
    /// True once the sequence has suspended on an async disposer and the rest
    /// must be resumed by the continuation (not re-entered via a fresh
    /// `DisposeResources` opcode).
    pub awaiting: bool,
}

/// Persistent iterator record for the shared sync/async `yield*` state machine.
#[derive(Clone, Debug)]
pub struct IteratorRecord {
    pub iterator: Value,
    pub next_method: Value,
    pub done: bool,
    pub async_from_sync: bool,
}

/// Runtime-neutral representation of a VM exception handler.
#[derive(Clone, Debug)]
pub enum GeneratorTryState {
    Handler {
        catch_pc: Option<u16>,
        finally_pc: Option<u16>,
        catch_reg: u16,
    },
    /// An abrupt exit discards this record. Normal exit restores it.
    Finalizer(Option<Box<SavedCompletion>>),
}

impl GeneratorTryState {
    pub fn finally_pc(&self) -> Option<u16> {
        match self {
            Self::Handler { finally_pc, .. } => *finally_pc,
            Self::Finalizer(_) => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct SavedCompletion {
    pub completion: Completion,
    pub throw_pc: Option<usize>,
    pub trace: Vec<RuntimeFrame>,
}

/// One JavaScript stack frame, also retained across a suspended finally.
#[derive(Clone, Debug)]
pub struct RuntimeFrame {
    pub function: String,
    pub span: js_syntax::Span,
    pub source: Option<std::sync::Arc<js_syntax::SourceFile>>,
}
