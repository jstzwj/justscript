//! The dispatch loop executes instructions in the current call frame.
//! Bytecode calls push new frames. A return writes its value to the caller's
//! destination register and resumes execution in that frame.

use crate::frame::{CallFrame, ReturnAction};
use crate::ModuleStatus;
use crate::{EngineFault, JsException, RuntimeError, RuntimeFrame};
use js_bytecode::local::BindingKind;
use js_bytecode::{BytecodeFunction, BytecodeModule, Opcode};
use js_diagnostics::DiagResult;
use js_runtime::gc::Gc;
use js_runtime::context::RealmContext;
use js_runtime::object::PropertyDescriptor;
use js_runtime::value::{
    BindingReference, Completion, DisposeContinuation, GeneratorResumeKind, GeneratorState,
    GeneratorTryState, IteratorRecord, JsBigInt, JsFunction, JsString, Value, ValueData,
};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::rc::Rc;

pub(crate) type BytecodeGraph<'a> = [&'a BytecodeModule];

/// Native (Rust-implemented) function ids registered in the VM.
pub(crate) mod native_id {
    pub const GEN_NEXT: u16 = 0;
    pub const GEN_RETURN: u16 = 1;
    pub const GEN_THROW: u16 = 2;
    // AsyncGenerator.prototype methods: shared bodies with the sync trio, but
    // a failed brand check REJECTS the returned promise instead of throwing.
    // They occupy the slots IMMEDIATELY AFTER the builtin id range — the
    // `natives[id]` slot table requires every id to sit at its own index
    // (inserting between 2 and ARR_PUSH would shift every builtin by 3).
    pub const ASYNC_GEN_NEXT: u16 = crate::builtins::id::COUNT;
    pub const ASYNC_GEN_RETURN: u16 = crate::builtins::id::COUNT + 1;
    pub const ASYNC_GEN_THROW: u16 = crate::builtins::id::COUNT + 2;
}

/// Hidden property keys on array-iterator objects (source + cursor index).

/// The result of a native call: either a plain value, or a request to resume a
/// paused generator with a normal, throw, or return completion.
pub enum NativeResult {
    Value(Value),
    ResumeGenerator(Gc<GeneratorState>, GeneratorResumeKind, Value),
    ResumeAsyncGenerator(
        Gc<GeneratorState>,
        GeneratorResumeKind,
        Value,
        js_runtime::object::JsObject,
    ),
}

/// Outcome of one [`Interpreter::step`]: keep going, or the running frame
/// returned (the top-level script in `dispatch`).
pub(crate) enum Step {
    More,
    Done(Value),
    /// A top-level module await suspended. Carries the await metadata so the
    /// module resume path (`resume_module_in_graph`) routes the settled Promise
    /// through the SAME completion-precedence logic as an in-frame async
    /// continuation (`resume_async_continuation`) — a top-level `for await`
    /// close obeys "original Throw wins" identically to an async-function one.
    Suspend(AwaitSuspend),
}

/// Metadata for a top-level module suspension (the only producer of
/// [`Step::Suspend`]). Mirrors the fields of an in-frame [`AsyncContinuation`]:
/// the awaited value, whether the fulfilled value is pushed back onto the
/// stack, and the await-site that determines how a rejection / non-object
/// close result is routed. Carrying this explicitly on the suspension (rather
/// than dropping it and distinguishing only `disposing` on resume) is what lets
/// a top-level `for await` AsyncIterClose reuse the shared completion router.
pub(crate) struct AwaitSuspend {
    awaited: Value,
    push_result: bool,
    site: AsyncAwaitSite,
}

#[derive(Debug)]
pub enum ModuleExecution {
    Completed(Value),
    Suspended,
}

pub struct DynamicImportRequest {
    /// Explicit destination for ShadowRealm.importValue. Ordinary dynamic
    /// imports inherit the referrer's realm.
    pub target_realm: Option<js_runtime::code::RealmId>,
    /// `None` asks the host to resolve the runtime specifier. `Some` is a
    /// pre-resolved literal request (success or cached host failure).
    pub resolution: Option<Result<usize, DynamicImportError>>,
    pub specifier: String,
    pub phase: js_syntax::ImportPhase,
    pub attributes: Vec<(String, String)>,
    /// Active module graph slot, or `None` for a classic Script. The host uses
    /// this to resolve runtime specifiers relative to the actual referrer.
    pub referrer: Option<usize>,
    pub promise: js_runtime::object::JsObject,
}

#[derive(Clone, Debug)]
pub enum DynamicImportError {
    Type(String),
    Syntax(String),
}

impl DynamicImportError {
    pub fn into_parts(self) -> (&'static str, String) {
        match self {
            DynamicImportError::Type(message) => ("TypeError", message),
            DynamicImportError::Syntax(message) => ("SyntaxError", message),
        }
    }
}

struct SuspendedModule {
    frames: Vec<CallFrame>,
    awaited: Value,
    /// Whether the fulfilled value is pushed back onto the module frame's stack
    /// on resume (ordinary top-level `await`). A disposer / `for await` close
    /// carries `false`.
    push_result: bool,
    /// The await-site, so the module resume path routes the settled result
    /// through `route_await_completion` identically to an in-frame
    /// continuation (an AsyncIterClose enforces "original Throw wins").
    site: AsyncAwaitSite,
}

struct AsyncContinuation {
    frame: CallFrame,
    #[cfg(any(feature = "jit", feature = "aot"))]
    resume_native: bool,
    /// Whether the settled await value is pushed onto the frame's stack on
    /// resume. `true` for `Opcode::Await` (which pops it), `false` for an
    /// async disposer (`DisposeResources` does not consume a result — it just
    /// continues from the resumption point) and for the for-await close.
    push_result: bool,
    /// In-flight disposal state, present when the continuation resumed a
    /// suspended `DisposeResources` sequence. The frame's pc replays the
    /// `DisposeResources` instruction; on resume the interpreter checks this
    /// field FIRST, continues disposing `dispose.remaining` (never re-entering
    /// the opcode's own entry, which would clobber the aggregation), and only
    /// falls through to normal re-entry when the sequence is drained.
    dispose: Option<DisposeContinuation>,
    /// What this continuation is resuming from. Carries the metadata the resume
    /// path needs to route the settled value/rejection correctly — most
    /// importantly the for-await close's ORIGINAL completion, so a rejected
    /// `return()` never overrides an in-flight body `throw` (ECMA-262
    /// AsyncIteratorClose: a throw completion always wins).
    site: AsyncAwaitSite,
}

/// The kind of await a suspended [`AsyncContinuation`] is resuming from. This
/// replaces ad-hoc frame flags (`async_close_resuming`) and pc-rewind replay
/// with explicit metadata on the continuation itself.
#[derive(Clone)]
enum AsyncAwaitSite {
    /// An ordinary `await` (or async-disposer await): the settled value is
    /// pushed on fulfil; a rejection is injected as a throw at the await site
    /// (catchable by an enclosing `try/catch`).
    Plain,
    /// A `for await` AsyncIteratorClose awaiting `return()`'s result.
    /// `completion` is the ORIGINAL completion crossing the close (`None` for a
    /// `break`/normal, `Some(Return)` for a `return`, `Some(Throw)` for a body
    /// throw). On resume the close's post-await validation runs HERE (not via
    /// opcode replay): a fulfilled non-object result throws UNLESS the original
    /// was a Throw; a rejected `return()` is SUPPRESSED when the original was a
    /// Throw (the body throw wins, re-raised by the surrounding finally) and
    /// otherwise propagates as the close error.
    AsyncIterClose { completion: Option<Completion> },
}

/// A reaction owns the frame until settlement. Cloning a reaction shares its
/// single-use payload. No execution-local id can collide with a later script.
enum AwaitTask {
    Frame(Box<AsyncContinuation>),
    Generator(Gc<GeneratorState>),
}

struct AwaitReaction(RefCell<Option<AwaitTask>>);

impl fmt::Debug for AwaitReaction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AwaitReaction")
    }
}

impl js_runtime::object::AwaitContinuation for AwaitReaction {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

impl js_runtime::gc::Trace for AwaitReaction {
    fn trace(&self, v: &mut dyn js_runtime::gc::Visitor) {
        match self.0.borrow().as_ref() {
            Some(AwaitTask::Frame(ac)) => {
                trace_frame_roots(&ac.frame, v);
                if let Some(d) = &ac.dispose {
                    trace_dispose_continuation(d, v);
                }
                if let AsyncAwaitSite::AsyncIterClose { completion: Some(c) } = &ac.site {
                    c.trace(v);
                }
            }
            Some(AwaitTask::Generator(generator)) => v.visit_gc(generator.header_ptr()),
            None => {}
        }
    }
}

impl AwaitTask {
    fn reaction(self) -> Rc<dyn js_runtime::object::AwaitContinuation> {
        Rc::new(AwaitReaction(RefCell::new(Some(self))))
    }

    fn frame(
        mut frame: CallFrame,
        push_result: bool,
        dispose: Option<DisposeContinuation>,
        site: AsyncAwaitSite,
    ) -> Self {
        // The original caller already received the async result promise.
        frame.ret_dst = u16::MAX;
        Self::Frame(Box::new(AsyncContinuation {
            #[cfg(any(feature = "jit", feature = "aot"))]
            resume_native: frame.native_action.take().is_some(),
            frame,
            push_result,
            dispose,
            site,
        }))
    }
}

/// What a `yield`/`yield*` suspension must do with the yielded value.
enum SuspendYield {
    /// Sync generator: push `{value, done:false}` onto the caller's stack.
    Sync,
    /// Sync `yield*`: forward the delegate's IteratorResult object unchanged.
    /// In particular, do not read `.value` while `done` is false.
    SyncDelegate,
    /// Async generator forwarding a value VERBATIM (yield* innerResult value):
    /// resolve the active request with `{value, done:false}` and suspend — the
    /// value is never awaited (`yield-star-promise-not-unwrapped`).
    AsyncForward,
    /// Async generator awaiting the value (AsyncGeneratorYield): register a
    /// reaction on the awaited promise and suspend, leaving the active request
    /// pending until the reaction completes it.
    AsyncAwait(js_runtime::value::AsyncGeneratorAwaitSite),
}

pub(crate) enum PromiseJob {
    Reaction {
        reaction: js_runtime::object::PromiseReaction,
        argument: Value,
        rejected: bool,
    },
    ResolveThenable {
        promise: js_runtime::object::JsObject,
        thenable: Value,
        then: Value,
    },
    AsyncGeneratorRequest {
        generator: Gc<GeneratorState>,
        request: js_runtime::value::AsyncGeneratorRequest,
    },
}

struct DeferredModuleGraph {
    /// Synthetic records whose environment is already populated by the host.
    preinitialized: std::collections::HashSet<usize>,
    locals: Vec<Vec<js_runtime::value::Cell>>,
    /// Per-module top-level-await flag (`metadata.has_top_level_await`), used by
    /// `ReadyForSyncExecution`: a deferred module with TLA can NEVER be
    /// synchronously evaluated from a namespace `[[Get]]`.
    has_tla: Vec<bool>,
    /// ALL-phase requested-module adjacency (Eval AND Defer), used ONLY by
    /// `ReadyForSyncExecution`: a deferred module is sync-ready only if it AND
    /// every requested dependency (including defer-imported ones) is Linked with
    /// no TLA. This is the full cone scan that proves evaluation will not
    /// suspend.
    requested_deps: Vec<Vec<usize>>,
    /// The ordinary (Eval-phase) dependency adjacency used by the ACTUAL
    /// synchronous deferred evaluation (`evaluate_deferred_sync`). It deliberately
    /// EXCLUDES `import defer` children: touching a parent's namespace evaluates
    /// the parent and its regular imports, but does NOT evaluate its defer
    /// children (defer delays their evaluation until their own namespace is
    /// accessed). For a sync-ready cone this also covers the
    /// GatherAsynchronousTransitiveDependencies contribution, which is empty
    /// here because ReadyForSyncExecution excluded every TLA module.
    evaluation_deps: Vec<Vec<usize>>,
}

/// Per-execution mapping between `ModuleInstanceId` (stable identity) and the
/// current graph's slot index (transient addressing). Installed once per
/// `run_module` via [`Interpreter::configure_module_instances`]; absent for
/// Script/eval runs. Identity lives on escape-capable structs (`JsFunction`,
/// etc.); this map is the VM-internal bridge from identity to the active graph.
struct ModuleInstanceMap {
    forward: Vec<js_runtime::code::ModuleInstanceId>,
    reverse: HashMap<js_runtime::code::ModuleInstanceId, usize>,
}

/// A Rust-implemented builtin function. `this` is the call receiver (e.g. the
/// array for `arr.push`); `f` is the callee value (so generator methods can
/// read their bound generator).
pub trait NativeFn {
    fn call(
        &self,
        _interp: &mut Interpreter,
        modules: &BytecodeGraph<'_>,
        this: Value,
        f: &JsFunction,
        args: Vec<Value>,
        is_construct: bool,
        new_target: Option<Value>,
    ) -> Result<NativeResult, InterpError>;
}

/// A runtime error surfaced from the interpreter.
#[derive(Debug)]
pub enum InterpError {
    /// A user-visible JavaScript throw.
    Throw(Value),
    /// A VM bug / unimplemented opcode.
    Internal(String),
}

impl fmt::Display for InterpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            InterpError::Throw(v) => write!(f, "Uncaught {}", to_string(v)),
            InterpError::Internal(msg) => write!(f, "internal interpreter error: {msg}"),
        }
    }
}

impl std::error::Error for InterpError {}

/// The bytecode interpreter.
pub struct Interpreter {
    regexp_literals: crate::builtins::RegExpLiteralCache,
    ctx: RealmContext,
    /// The stable realm identity this interpreter executes under, cached from
    /// `ctx.realm` at construction (it is immutable for the realm's lifetime).
    /// The per-realm tagged-template cache keys on it — reading the cached copy
    /// avoids a `RefCell` borrow of the realm on every `GetTemplateObject`.
    realm_id: js_runtime::code::RealmId,
    frames: Vec<CallFrame>,
    // Empty buffers only. No cells, GC handles or native continuations are
    // retained after a call returns. Suspended frames keep their own vectors.
    frame_buffers: buffers::FrameBuffers,
    /// 阶段7(step 热缓存):当前帧指针 + 帧结构键 `(frames.len(),
    /// frames 基址)` + 帧级常量(模块指针、code 基址/长度)。键是**自验证**
    /// 的:任何 push/pop/take 都改变 len 或基址(push 的 realloc 改基址,
    /// 容量内 push 改 len),不匹配即重新解析 —— 无需散布失效点,安全性
    /// 由构造保证。缓存命中时 step 的序言(realm/steps/resume/PC fetch)
    /// 全部经裸指针直访,免掉每步 4 次 `frames.last*` 的 len 读 + Option
    /// 包装 + `stored_module`/`func_ref` 两级查表。裸指针解引用不受
    /// borrow checker 约束,序言内的 `activate_realm` 等 `&self` 调用
    /// 不再有借用冲突。
    step_frame: *mut CallFrame,
    #[cfg(feature = "jit")]
    jit_threshold: Option<u64>,
    #[cfg(feature = "aot")]
    linked: Option<native::LinkedCode>,
    step_frame_key: (usize, usize),
    step_epoch: u64,
    /// 阶段 10：native 调用（GenNext 等驱动生成器/续体的入口）的 ret_dst
    /// 栈——invoke_native 压入、返回弹出；生成器完成/挂起交付与续体
    /// checkout 帧从中继承返回落点（native 无帧，callee 侧无从读取）。
    pub(crate) native_ret_dst: Vec<u16>,
    /// `ret_dst == u16::MAX`（call_value 的内部调用：native 回调/迭代器协议，
    /// 无真实寄存器落点）时的结果暂存栈——call_value/eval_value 入口 push、
    /// 尾部 pop。**栈式**：驱动循环中被调帧可嵌套再入 call_value（await 的
    /// species getter / Promise 构造器 / Proxy trap），单槽会被嵌套层的
    /// `take` 抽空（yield* 委托 next 的 request promise 丢失根因）。
    pub(crate) scratch_stack: Vec<Value>,
    /// 缓存建立时看到的 epoch(见 `push_frame` 的注释)。
    step_cached_epoch: u64,
    step_module: *const BytecodeModule,
    step_code: *const js_bytecode::Instruction,
    step_code_len: usize,
    loop_cache: counted::Cache,
    field_cache: fields::Cache,
    short_calls: RefCell<short_call::Cache>,
    initializers: RefCell<new_call::Cache>,
    /// 缓存建立时解析的当前帧严格性（`func.is_strict || module.is_module`）。
    /// `StaLocal`/`StaUpvalue`/`SetProp` 慢路径用它替代每次
    /// `func_ref(module, func_index).is_strict` 的函数表查找。帧级常量,
    /// 随 step 缓存一起在 `refresh_step_cache` 建立/失效。
    step_strict: bool,
    /// Registered native (Rust) builtins, indexed by `JsFunction.native`.
    natives: Vec<Box<dyn NativeFn>>,
    /// Instructions executed so far. Bounded by `max_steps` so a runaway loop
    /// (a VM bug or an infinite-loop test) terminates as `Internal` instead of
    /// hanging the conformance runner.
    steps: u64,
    max_steps: u64,
    /// Countdown to the next GC / deferred-request / finalization poll in the
    /// outermost dispatch loop (`POLL_INTERVAL` instructions between polls).
    poll_countdown: u32,
    agent_stop: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// (realm, interned-name-pointer) → binding-cell cache for the
    /// GlobalEnvironmentRecord's Declarative sub-record. A global lexical
    /// binding is stable per (realm, name) once created — redeclaration
    /// throws SyntaxError and the record has no delete — so the cache never
    /// needs invalidation. Keys use the interned constant-pool string's
    /// pointer (stable identity); misses fall through to the record itself.
    global_cell_cache: rustc_hash::FxHashMap<
        (js_runtime::code::RealmId, usize),
        js_runtime::value::Cell,
    >,
    /// Frames already crossed by the currently propagating error. This is
    /// needed for native callbacks, whose bytecode frames unwind before the
    /// error returns to the outer dispatch loop.
    error_trace: Vec<RuntimeFrame>,
    /// PromiseJobs run FIFO at explicit microtask checkpoints.
    jobs: VecDeque<PromiseJob>,
    suspended_modules: HashMap<js_runtime::code::ModuleInstanceId, SuspendedModule>,
    dynamic_imports: Option<Vec<Vec<Result<usize, DynamicImportError>>>>,
    /// Host resolutions for a classic Script's dynamic-import request table.
    /// Script/eval frames have no graph slot, so they cannot address the
    /// per-module rows in `dynamic_imports`; a host-backed Script installs this
    /// one execution-wide row instead.
    script_dynamic_imports: Option<Vec<Result<usize, DynamicImportError>>>,
    dynamic_import_requests: VecDeque<DynamicImportRequest>,
    deferred_modules: Option<DeferredModuleGraph>,
    /// Per-execution `ModuleInstanceId` ↔ graph-slot mapping (transient:
    /// rebuilt every `run_module`). `None` for Script/eval runs.
    module_instances: Option<ModuleInstanceMap>,
    module_realms: Vec<Option<js_runtime::code::RealmId>>,
    /// 嵌套 dispatch 深度:自动 GC 只在最外层(depth == 1)的 opcode 边界触发。
    dispatch_depth: u32,
    /// Engine-owned, execution-spanning state (the code store, plus identity-
    /// bearing caches that migrate here in later steps). Shared via
    /// `Rc<RefCell<...>>` with the engine so bytecode registered in one
    /// execution stays resolvable in the next — the foundation of `CodeId`.
    persistent: Rc<RefCell<crate::persistent::PersistentVmState>>,
    /// The SINGLE source of truth for module evaluation state (status PLUS
    /// cached error), shared (by `Rc`) with the engine's
    /// `ModuleGraph.evaluation_status`. Lets a deferred namespace `[[Get]]` read
    /// the LIVE status of a module while it is mid-(async-)evaluation
    /// (ReadyForSyncExecution + the TypeError guard) and re-throw the SAME
    /// cached error if it previously threw. `None` for Script/eval runs (no
    /// module graph).
    evaluation_status: Option<Rc<RefCell<Vec<crate::ModuleEvaluationState>>>>,
    /// Host-side (js-engine `ModuleGraph`) GC values. The graph is plain Rust
    /// state OUTSIDE the interpreter, so its namespaces / environment cells /
    /// evaluation values / waiter promises are invisible to the precise roots
    /// — and to the (retired) conservative stack scan, which only ever saw the
    /// Rust stack. A minor GC that fires while such a value is reachable only
    /// through the graph collects a LIVE object: the Gc box is tombstoned but
    /// `drop_in_place` has already freed the payload's inner allocations
    /// (HashMap tables, …), which malloc then reuses — reads through the stale
    /// handle return subtly corrupted data. The engine refreshes this snapshot
    /// ([`Interpreter::install_host_roots`]) before every round of bytecode
    /// execution so the values are traced as precise roots instead.
    host_roots: Vec<Value>,
    /// Cell-valued host roots (module environments, namespace/source identity
    /// cells). Cells are shared handles: tracing them keeps the Values inside
    /// alive even when no frame holds the cell.
    host_cell_roots: Vec<js_runtime::value::Cell>,
}

const DEFAULT_MAX_STEPS: u64 = 10_000_000;

/// Instructions between GC / deferred-request / finalization polls in the
/// outermost dispatch loop. 64 keeps worst-case nursery overshoot tiny while
/// removing four TLS-touching checks from every instruction.
const POLL_INTERVAL: u32 = 64;
/// Maximum nested call depth. JS recursion drives Rust recursion through
/// `step → invoke → call_value → step`, so this bounds the native stack and
/// prevents a stack-overflow abort on deep (or runaway) recursion.
pub(crate) const MAX_FRAMES: usize = 2000;

#[cfg(feature = "native")]
mod native;
mod counted;
mod numeric;
mod fields;
mod short_call;
mod new_call;
mod forward;
pub(crate) use forward::Forward;
#[cfg(any(feature = "jit", feature = "aot"))]
pub(crate) use short_call::compact_method;
mod fold;
mod recursion;
#[cfg(feature="jit")]
pub(crate) use fold::Call as LoopCall;
pub(crate) use counted::ordinary_target;
mod operators;
mod dispatch;
mod fusion;
pub use dispatch::*;
mod class_ops;
pub use class_ops::*;
mod eval_realm;
pub use eval_realm::*;
mod module_eval;
pub use module_eval::*;
mod generator;
pub use generator::*;
mod async_iter;
pub use async_iter::*;
mod buffers;
mod call;
pub use call::*;
mod object_ops;
pub use object_ops::*;
pub use operators::*;

impl Interpreter {
    pub(crate) fn request_gc(&mut self) {
        js_runtime::gc::heap::request_gc();
        // Flush deferred requests and cleanup callbacks at the next safe point.
        self.poll_countdown = 1;
    }

    pub fn new(
        ctx: RealmContext,
        persistent: Rc<RefCell<crate::persistent::PersistentVmState>>,
    ) -> Interpreter {
        // Cache the realm id once: it is immutable for the realm's lifetime, so
        // the per-realm template-cache key can read `self.realm_id` without
        // borrowing the (shared, sometimes mutably borrowed) realm.
        let realm_id = ctx.realm.borrow().realm_id;
        persistent.borrow_mut().register_realm(ctx.clone());
        let agent_stop = persistent.borrow().agent.as_ref().map(|agent| agent.borrow().stop_flag());
        let interp = Interpreter {
            agent_stop,
            regexp_literals: Default::default(),
            ctx,
            realm_id,
            frames: Vec::new(),
            frame_buffers: buffers::FrameBuffers::default(),
            step_frame: std::ptr::null_mut(),
            #[cfg(feature = "jit")]
            jit_threshold: None,
            #[cfg(feature = "aot")]
            linked: None,
            // 空帧的 as_ptr 是对齐 dangling(非 MAX),len 0 —— (MAX,MAX)
            // 不与任何真实键撞车,保证首步必重建。
            step_frame_key: (usize::MAX, usize::MAX),
            step_epoch: 0,
            native_ret_dst: Vec::new(),
            scratch_stack: Vec::new(),
            step_cached_epoch: 1,
            step_module: std::ptr::null(),
            step_code: std::ptr::null(),
            step_code_len: 0,
            loop_cache: Default::default(),
            field_cache: Default::default(),
            short_calls: Default::default(),
            initializers: Default::default(),
            step_strict: false,
            natives: default_natives(),
            steps: 0,
            max_steps: DEFAULT_MAX_STEPS,
            poll_countdown: POLL_INTERVAL,
            global_cell_cache: rustc_hash::FxHashMap::default(),
            error_trace: Vec::new(),
            jobs: VecDeque::new(),
            suspended_modules: HashMap::new(),
            dynamic_imports: None,
            script_dynamic_imports: None,
            dynamic_import_requests: VecDeque::new(),
            deferred_modules: None,
            module_instances: None,
            module_realms: Vec::new(),
            dispatch_depth: 0,
            persistent,
            evaluation_status: None,
            host_roots: Vec::new(),
            host_cell_roots: Vec::new(),
        };
        // Seed the thread-local %ObjectPrototype% for free-function minters
        // (`iter_result`); `activate_realm` keeps it in sync afterwards.
        set_current_object_proto(
            interp
                .ctx
                .realm
                .borrow()
                .object_proto
                .as_ref()
                .map(|proto| Value::object(proto.clone())),
        );
        // Install the VM intrinsics (global builtins, `globalThis`, the
        // per-realm intrinsic prototypes, and the `Array.prototype` wiring)
        // ONCE per realm. A realm is long-lived and is shared across every
        // interpreter this engine creates (`Engine::run` / `run_module` make a
        // fresh interpreter per call), so re-installing per interpreter would
        // (a) mint a fresh `%ObjectPrototype%` / `%ArrayPrototype%` on every
        // execute — breaking `getPrototypeOf(objFromExecute1) ===
        // Array.prototype` in execute 2 — and (b) overwrite user modifications
        // to built-ins between executes.
        {
            let mut realm = interp.ctx.realm.borrow_mut();
            if !realm.intrinsics_initialized {
                crate::builtins::install_globals(&mut realm.globals);
                realm.intrinsic_eval = realm.globals.get("eval").cloned();
                // `%ThrowTypeError%` is minted once per realm BEFORE the
                // function-prototype wiring (which shares it with
                // Function.prototype's `caller`/`arguments` accessors); its
                // [[Prototype]]/freeze invariants are applied inside the
                // wiring, once %FunctionPrototype% exists.
                realm.throw_type_error = Some(crate::builtins::make_throw_type_error());
                // `%ThrowTypeError%` is minted exactly once per realm and shared
                // by every unmapped arguments object's `callee` accessor
                // (§10.4.4.6). `interp.ctx.realm` is the same Rc shared by all
                // interpreters on this realm, so the singleton survives across
                // executes.

                // Respect embedders that installed just the host hooks before
                // the first script. Reinstalling the native assertion library
                // here would expose $DONE to synchronous tests and overwrite
                // the caller's $262 object.
                if !realm.globals.contains_key("$262") {
                    crate::builtins::install_test262_harness(&mut realm);
                }
                let global_this = Value::object(realm.global_object.clone());
                realm.globals.insert("globalThis".into(), global_this);
                // ECMA-262 18.1.1: NaN/Infinity/undefined are own properties of
                // the global object with {writable:false, enumerable:false,
                // configurable:false} — read-only, non-enumerable, non-
                // configurable. They live in `realm.globals` for fast GetGlobal
                // but MUST also be real global_object properties so
                // CanDeclareGlobalFunction sees a non-configurable, non-writable,
                // non-enumerable data descriptor (rejecting `function NaN(){}`)
                // and so sloppy `NaN = 1` silently no-ops while strict assignment
                // throws TypeError (PutValue on a non-writable data property).
                let global_obj = realm.global_object.clone();
                for (name, value) in [
                    ("NaN", Value::number(f64::NAN)),
                    ("Infinity", Value::number(f64::INFINITY)),
                    ("undefined", Value::undefined()),
                ] {
                    define_own_property(
                        &global_obj,
                        &Value::string(name),
                        PropertyDescriptor::Data {
                            value,
                            attr: js_runtime::object::Attribute {
                                writable: false,
                                enumerable: false,
                                configurable: false,
                            },
                        },
                    );
                }
                // `%ObjectPrototype%` is the property the installer left on the
                // Object constructor namespace.
                let object_proto_value = realm
                    .globals
                    .get("Object")
                    .map(|ctor| get_property(ctor, &Value::string("prototype")));
                realm.object_proto = object_proto_value.as_ref().and_then(obj_as_object).cloned();
                // %ObjectPrototype% now exists — publish it to the
                // thread-local before any later bootstrap step mints an
                // iterator-result object (CreateIterResultObject).
                set_current_object_proto(
                    realm
                        .object_proto
                        .as_ref()
                        .map(|proto| Value::object(proto.clone())),
                );
                crate::builtins::wire_intrinsic_namespace_prototypes(&mut realm);
                crate::builtins::wire_regexp_constructor(&mut realm);
                crate::builtins::wire_date_constructor(&mut realm);
                crate::builtins::wire_weak_ref_constructor(&mut realm);
                crate::builtins::wire_finalization_registry_constructor(&mut realm);
                // Wire Function last among constructor families created so
                // far: its graph walk assigns `%FunctionPrototype%` to every
                // native method installed by those family-specific steps.
                crate::builtins::wire_function_constructor(&mut realm);
                if interp.persistent.borrow().agent.is_some() {
                    crate::builtins::install_agent(&realm);
                }
                crate::builtins::wire_error_constructor_inheritance(&mut realm);
                // `%ArrayPrototype%` is a fresh ordinary object whose
                // `[[Prototype]]` is `%ObjectPrototype%`
                // (sec-properties-of-the-array-prototype-object), so
                // `Object.getPrototypeOf(Array.prototype) === Object.prototype`.
                let object_proto = realm.object_proto.clone();
                let array_proto = js_runtime::object::ObjectData::new_handle();
                {
                    let mut prototype = array_proto.borrow_mut();
                    prototype.class = "Array";
                    prototype.set_is_exotic_array(true);
                    prototype.proto = object_proto.clone().map(Value::object);
                    prototype.insert_string_property(
                        "length".into(),
                        PropertyDescriptor::data_with(
                            Value::integer(0),
                            js_runtime::object::Attribute {
                                writable: true,
                                enumerable: false,
                                configurable: false,
                            },
                        ),
                    );
                }
                realm.array_proto = Some(array_proto.clone());
                // `%StringPrototype%`: a fresh ordinary object whose
                // `[[Prototype]]` is `%ObjectPrototype%` (mirroring
                // `%ArrayPrototype%`). Primitive-string wrappers link here so
                // they resolve `@@iterator` through the proper prototype chain
                // instead of via the `%ObjectPrototype%` fallback.
                let string_proto = js_runtime::object::ObjectData::new_handle();
                string_proto.borrow_mut().proto = object_proto.map(Value::object);
                realm.string_proto = Some(string_proto.clone());
                // Install `@@iterator` on the *real* `%ArrayPrototype%` and
                // `%StringPrototype%` — never on `%ObjectPrototype%`, so
                // ordinary objects remain non-iterable and a non-iterable
                // receiver's TypeError is raised in VM code (entering the
                // current frame's handler) rather than escaping a native call.
                let array_iterator_fn = crate::builtins::install_iterator_builtins(
                    &mut realm,
                    &array_proto,
                    &string_proto,
                );
                // `%ArrayPrototype%.toString` (join ",") — a real method so it
                // shadows `%ObjectPrototype%.toString` under ToPrimitive.
                crate::builtins::install_array_prototype_methods(&array_proto, &realm);
                // `%TypedArray%.prototype.toString` is the SAME function object
                // as `%Array%.prototype.toString` (§22.2.3.28): its body calls
                // the receiver's `join`, so a detached TypedArray still throws
                // TypeError (join runs ValidateTypedArray).
                if let Some(typed_array_proto) = realm.typed_array_proto.clone() {
                    if let Some(array_to_string) = array_proto
                        .borrow()
                        .properties
                        .get("toString")
                        .cloned()
                    {
                        typed_array_proto
                            .borrow_mut()
                            .insert_string_property("toString".into(), array_to_string);
                    }
                }
                // Wire `%PromisePrototype%.constructor = %Promise%` and cache
                // the realm's `%Promise%` for `PromiseResolve`'s species check.
                crate::builtins::wire_promise_constructor(&mut realm);
                // Mint `%AsyncFromSyncIteratorPrototype%` (next/return/throw)
                // for `for await (x of syncIterable)` adaptation.
                crate::builtins::install_async_from_sync_prototype(&mut realm);
                crate::builtins::install_async_function_intrinsics(&mut realm);
                crate::builtins::install_async_generator_intrinsics(&mut realm);
                // `%Array.prototype.values%` doubles as the arguments object's
                // stable `@@iterator` (§10.4.4.7/8). Cache it on the realm so
                // `install_arguments_object` uses the intrinsic, never a later
                // user overwrite of `Array.prototype[Symbol.iterator]`.
                realm.array_iterator_fn = Some(array_iterator_fn);
                // Wire `Array.prototype` to this realm's `%ArrayPrototype%` as a
                // real property on the Array constructor (mirroring
                // `Object.prototype`), so it resolves through the ordinary
                // property walk — no thread-local, so two interpreters on one
                // thread never cross-contaminate prototypes.
                if let Some(array_ctor_value) = realm.globals.get("Array").cloned() {
                    array_proto.borrow_mut().insert_string_property(
                        "constructor".into(),
                        js_runtime::object::PropertyDescriptor::Data {
                            value: array_ctor_value.clone(),
                            attr: js_runtime::object::Attribute {
                                writable: true,
                                enumerable: false,
                                configurable: true,
                            },
                        },
                    );
                    let array_ctor = obj_as_object(&array_ctor_value)
                        .expect("the Array intrinsic must be an object");
                    array_ctor.borrow_mut().properties.insert(
                        "prototype".into(),
                        js_runtime::object::PropertyDescriptor::Data {
                            value: Value::object(array_proto.clone()),
                            attr: js_runtime::object::Attribute::read_only(),
                        },
                    );
                }
                // Wire `Promise.prototype` to this realm's per-realm
                // `%PromisePrototype%` as a real property on the Promise
                // constructor (mirroring `Array.prototype` above), so
                // `Promise.prototype` and `SubPromise instanceof Promise`
                // resolve to the CURRENT realm's prototype through the ordinary
                // property walk — no thread-local, so two interpreters on one
                // thread never cross-contaminate Promise prototypes.
                if let (Some(promise_ctor), Some(promise_proto)) = (
                    realm.globals.get("Promise").and_then(obj_as_object),
                    realm.promise_proto.clone(),
                ) {
                    promise_ctor.borrow_mut().properties.insert(
                        "prototype".into(),
                        js_runtime::object::PropertyDescriptor::Data {
                            value: Value::object(promise_proto),
                            attr: js_runtime::object::Attribute {
                                writable: false,
                                enumerable: false,
                                configurable: false,
                            },
                        },
                    );
                }
                // `%NumberPrototype%` / `%BooleanPrototype%` / `%SymbolPrototype%`
                // / `%BigIntPrototype%`: fresh ordinary objects whose
                // `[[Prototype]]` is `%ObjectPrototype%` (mirroring
                // `%StringPrototype%`). Per-type methods and the constructor
                // `.prototype` wiring are populated separately; for now the
                // handles exist so primitive wrappers resolve `instanceof`
                // through the real prototype chain instead of the VM's
                // `%ObjectPrototype%` fallback.
                let object_proto = realm.object_proto.clone();
                let make_proto = || {
                    let proto = js_runtime::object::ObjectData::new_handle();
                    proto.borrow_mut().proto = object_proto.clone().map(Value::object);
                    proto
                };
                realm.number_proto = Some(make_proto());
                realm.boolean_proto = Some(make_proto());
                realm.symbol_proto = Some(make_proto());
                realm.bigint_proto = Some(make_proto());
                // Install valueOf/toString/constructor on the four primitive
                // prototypes and wire each constructor's `prototype` property
                // to its proto. Runs once per realm, after the proto handles
                // exist and after install_globals has registered the
                // Number/Boolean/Symbol constructors.
                crate::builtins::install_wrapper_prototype_methods(&mut realm);
                crate::builtins::install_temporal_intrinsics(&mut realm);
                crate::builtins::intl::install(&mut realm);
                // Explicit Resource Management + ShadowRealm globals. The realm
                // guard below (`intrinsics_initialized`) means `$262.createRealm`
                // / ShadowRealm child realms get these globals too.
                crate::builtins::install_disposable_stack_intrinsics(&mut realm);
                crate::builtins::install_shadow_realm_intrinsics(&mut realm);
                // `%AbstractModuleSourcePrototype%`: a real prototype for every
                // host-created ModuleSource object, so
                // `moduleSource instanceof $262.AbstractModuleSource` resolves
                // through the prototype chain (not the legacy constructor_chain
                // identity table). `$262.AbstractModuleSource.prototype` points
                // at this handle by identity, so OrdinaryHasInstance matches.
                let module_source_proto = js_runtime::object::ObjectData::new_handle();
                module_source_proto.borrow_mut().proto =
                    realm.object_proto.clone().map(Value::object);
                realm.abstract_module_source_proto = Some(module_source_proto.clone());
                if let Some(dollar_262) = realm
                    .globals
                    .get("$262")
                    .and_then(|v| obj_as_object(v).cloned())
                {
                    if let Some(js_runtime::object::PropertyDescriptor::Data {
                        value: ams, ..
                    }) = dollar_262
                        .borrow()
                        .properties
                        .get("AbstractModuleSource")
                        .cloned()
                    {
                        if let Some(ams_fn) = obj_as_object(&ams).cloned() {
                            crate::builtins::wire_module_source_prototype(
                                &module_source_proto,
                                &ams,
                                realm.function_proto.clone(),
                            );
                            ams_fn.borrow_mut().properties.insert(
                                "prototype".to_string(),
                                js_runtime::object::PropertyDescriptor::Data {
                                    value: Value::object(module_source_proto),
                                    attr: js_runtime::object::Attribute {
                                        writable: false,
                                        enumerable: false,
                                        configurable: false,
                                    },
                                },
                            );
                        }
                    }
                }
                // The Object Record of the global environment is the actual
                // global object, not merely the `realm.globals` lookup cache.
                // Materialize every intrinsic binding so `this.Array`,
                // `globalThis.parseInt`, accessor definition, and identifier
                // lookup all observe the same property identity. Restricted
                // globals installed above keep their non-writable descriptor.
                let intrinsic_globals: Vec<_> = realm
                    .globals
                    .iter()
                    .map(|(name, value)| (name.clone(), value.clone()))
                    .collect();
                let mut global_object = realm.global_object.borrow_mut();
                for (name, value) in intrinsic_globals {
                    if !global_object.properties.contains_key(&name) {
                        global_object.insert_string_property(
                            name,
                            PropertyDescriptor::Data {
                                value,
                                attr: js_runtime::object::Attribute {
                                    writable: true,
                                    enumerable: false,
                                    configurable: true,
                                },
                            },
                        );
                    }
                }
                drop(global_object);
                realm.error_prototypes = crate::builtins::snapshot_error_prototypes();
                stamp_realm_callables(&realm, realm_id);
                realm.intrinsics_initialized = true;
            }
        }
        crate::builtins::activate_error_prototypes(&interp.ctx.realm);
        interp
    }

    pub fn set_max_steps(&mut self, max_steps: u64) {
        self.max_steps = max_steps;
    }

    pub(crate) fn can_inline_call(&self) -> bool {
        self.frames.len() < MAX_FRAMES
    }

    /// The id of the currently active realm (for native builtins that must
    /// resolve a target's realm without crossing the private-field boundary).
    pub(crate) fn current_realm_id(&self) -> js_runtime::code::RealmId {
        self.realm_id
    }

    /// Public variant of `activate_realm` for native builtins (ShadowRealm)
    /// that must switch realms to mint a foreign-realm error and switch back.
    pub(crate) fn activate_realm_public(
        &mut self,
        id: js_runtime::code::RealmId,
    ) -> Result<(), InterpError> {
        self.activate_realm(id)
    }

    /// Construct a fresh `TypeError` value from the CURRENT realm's intrinsic.
    pub(crate) fn new_type_error_value(&self, message: &str) -> Value {
        crate::builtins::type_error_value(message)
    }

    /// Make `id` the active Realm Record for operations performed outside the
    /// ordinary one-instruction dispatch boundary (notably native calls and
    /// function-frame construction). Bytecode dispatch also calls this from
    /// the top frame, so returning to a caller deterministically restores its
    /// realm on the next instruction.
    fn activate_realm(&mut self, id: js_runtime::code::RealmId) -> Result<(), InterpError> {
        if self.realm_id != id {
            let context =
                self.persistent.borrow().resolve_realm(id).ok_or_else(|| {
                    InterpError::Internal(format!("realm {id:?} is not registered"))
                })?;
            self.ctx = context;
            self.realm_id = id;
            set_current_object_proto(
                self.ctx
                    .realm
                    .borrow()
                    .object_proto
                    .as_ref()
                    .map(|proto| Value::object(proto.clone())),
            );
            crate::builtins::activate_error_prototypes(&self.ctx.realm);
        }
        Ok(())
    }

    /// Construct an interpreter with a fresh realm.
    pub fn fresh() -> Interpreter {
        let persistent = Rc::new(RefCell::new(crate::persistent::PersistentVmState::default()));
        // A realm always carries a real, engine-allocated id; mint one from the
        // interpreter's own fresh persistent state (test/standalone helper — a
        // real engine shares ONE persistent state across every realm it owns).
        let realm_id = persistent
            .borrow_mut()
            .allocate_realm_id()
            .expect("fresh interpreter realm id");
        Interpreter::new(RealmContext::fresh(realm_id), persistent)
    }

    fn module_ptr(
        &self,
        modules: &BytecodeGraph<'_>,
        module_index: usize,
    ) -> Option<*const BytecodeModule> {
        modules
            .get(module_index)
            .map(|module| *module as *const BytecodeModule)
    }

    /// Resolve a frame's bytecode, preferring the retained Stored handle
    /// (Script/eval frames) over the graph lookup by `module_index` (module-
    /// graph frames). An associated function (no `&self`): callers hold
    /// `&self.frames` and resolve a frame's bytecode without borrowing `self`.
    /// Using the wrong module here indexes out of bounds. `stored_module`
    /// borrows the frame safely — no `unsafe` `Rc::as_ptr`; the Stored variant
    /// owns the `Rc`.
    fn frame_module_ref<'a>(
        modules: &BytecodeGraph<'a>,
        frame: &'a CallFrame,
    ) -> Option<&'a BytecodeModule> {
        frame
            .stored_module()
            .or_else(|| frame.graph_slot.and_then(|slot| modules.get(slot).copied()))
    }

    /// Resolve a live function or generator's non-null `CodeId`. A missing
    /// owner is an engine-internal bug, reported as an
    /// `InterpError::Internal`, never a silent graph fallback.
    fn resolve_frame_code(
        &self,
        code: js_runtime::code::CodeId,
    ) -> Result<Rc<BytecodeModule>, InterpError> {
        self.persistent.borrow().resolve_code(code).ok_or_else(|| {
            InterpError::Internal(format!("CodeId {code:?} not registered in code store"))
        })
    }

    /// Register bytecode into the engine's code store and return its stable
    /// [`CodeId`]. Called by the module-graph loader (pipeline) so every
    /// module's functions and top-level frame carry a non-null CodeId — the
    /// same store `run_module` registers Script/eval bytecode into. `&self` is
    /// enough: the mutable state lives behind the shared `Rc<RefCell<..>>`.
    /// The id space is practically unbounded (64-bit); a failure here is an
    /// engine-internal bug.
    ///
    /// [`CodeId`]: js_runtime::code::CodeId
    pub fn register_code(
        &self,
        module: Rc<BytecodeModule>,
    ) -> Result<js_runtime::code::CodeId, InterpError> {
        self.persistent
            .borrow_mut()
            .register_code(module)
            .map_err(|_| InterpError::Internal("code store id space exhausted".into()))
    }

    pub(crate) fn symbol_for(&self, key: String) -> js_runtime::value::JsSymbol {
        self.persistent.borrow_mut().symbol_for(key)
    }

    pub(crate) fn symbol_key_for(&self, id: u64) -> Option<String> {
        self.persistent.borrow().symbol_key_for(id)
    }

    pub(crate) fn is_registered_symbol(&self, id: u64) -> bool {
        self.persistent.borrow().is_registered_symbol(id)
    }

    pub(crate) fn agent(&self) -> Option<Rc<RefCell<crate::agent::Agent>>> {
        self.persistent.borrow().agent.clone()
    }

    #[inline]
    pub(crate) fn agent_stopped(&self) -> bool {
        self.agent_stop.as_ref().is_some_and(|stop| stop.load(std::sync::atomic::Ordering::Acquire))
    }

    /// An explicit host can keep a worker or async test alive until its next
    /// signal. Embedders retain the default of returning with pending work.
    pub fn wait_for_agent_job(&mut self) -> bool {
        let delay = {
            let state = self.persistent.borrow();
            if state.atomics_waiters.is_empty() || self.ctx.realm.borrow().test262_done_called
                || !state.agent.as_ref().is_some_and(|a| a.borrow().keep_alive && !a.borrow().stopped())
            {
                return false;
            }
            state.atomics_waiters.iter().filter_map(|(waiter, _)| waiter.deadline()).min()
        };
        if !self.has_promise_jobs() {
            match delay {
                Some(t) => std::thread::park_timeout(t.saturating_duration_since(std::time::Instant::now())),
                None => std::thread::park(),
            }
        }
        self.poll_atomic_waiters();
        true
    }

    pub(crate) fn can_block(&self) -> bool {
        self.persistent.borrow().can_block
    }

    pub(crate) fn atomics_register_waiter(
        &self,
        waiter: std::sync::Arc<js_runtime::object::Waiter>,
        promise: Value,
    ) {
        self.persistent.borrow_mut().atomics_waiters.push((waiter, promise));
    }

    pub(crate) fn poll_atomic_waiters(&mut self) {
        let mut ready = Vec::new();
        self.persistent.borrow_mut().atomics_waiters.retain(|(waiter, promise)| {
            let Some(status) = waiter.poll() else { return true };
            ready.push((promise.clone(), status));
            false
        });
        for (promise, status) in ready {
            if let ValueData::Object(p) = promise.data() {
                crate::builtins::fulfill_promise(self, p.clone(), Value::string(status));
            }
        }
    }

    /// Allocate a fresh `ModuleInstanceId` for a newly-instantiated Module
    /// Record. Called by the module-graph loader (pipeline) once per module per
    /// `run_module`, so two instantiations of the same bytecode get distinct
    /// ids. Mirrors `register_code`'s wrapping of the private `persistent`.
    pub fn allocate_module_instance(
        &self,
    ) -> Result<js_runtime::code::ModuleInstanceId, InterpError> {
        self.persistent
            .borrow_mut()
            .allocate_module_instance()
            .map_err(|_| InterpError::Internal("module instance id space exhausted".into()))
    }

    /// Allocate a fresh private-brand id from the engine-wide counter. Private
    /// brands are **engine/agent** identity (not `CodeId`, not
    /// `ModuleInstanceId`, not `Realm`): the same class expression evaluated in
    /// two executions — or a Script class followed by a module class — must not
    /// share a brand, or `#x` of one would resolve against `#x` of another. The
    /// counter therefore spans every interpreter the engine creates. Mirrors
    /// `allocate_module_instance`'s wrapping of the private `persistent`.
    pub fn allocate_private_brand(&self) -> Result<u64, InterpError> {
        self.persistent
            .borrow_mut()
            .allocate_private_brand()
            .map_err(|_| InterpError::Internal("private brand id space exhausted".into()))
    }

    /// Install the per-execution `ModuleInstanceId` ↔ graph-slot mapping.
    /// Called once per `run_module` after the graph is loaded; each module gets
    /// a fresh `ModuleInstanceId` (allocated in pipeline). Script/eval runs
    /// leave this unset.
    pub fn configure_module_instances(&mut self, ids: Vec<js_runtime::code::ModuleInstanceId>) {
        let reverse = ids
            .iter()
            .enumerate()
            .map(|(slot, id)| (*id, slot))
            .collect();
        self.module_instances = Some(ModuleInstanceMap {
            forward: ids,
            reverse,
        });
    }

    /// Resolve a module instance id to the current graph's slot index. `None`
    /// if the instance is not in the active graph (a function born in a prior
    /// `run_module` whose mapping is gone — its bytecode is still resolvable by
    /// `CodeId`, and a graph slot is only needed for module-internal
    /// environment/deferred lookups, which such a call never makes).
    fn slot_for(&self, instance: js_runtime::code::ModuleInstanceId) -> Option<usize> {
        self.module_instances
            .as_ref()?
            .reverse
            .get(&instance)
            .copied()
    }

    /// Resolve a graph slot back to its `ModuleInstanceId`. Used only at module-
    /// graph suspension/resumption boundaries (TLA `await`, dynamic-import
    /// dispatch), which are reached exclusively by module frames — never by
    /// Script/eval, which cannot trigger TLA suspension. The forward mapping is
    /// always installed for these call sites (configure_module_instances runs
    /// before the graph executes), so a missing entry is an engine-internal bug
    /// — reported as [`InterpError::Internal`], never a `panic` (a corrupted
    /// invariant must surface as a test failure, not abort the process).
    fn instance_at(
        &self,
        graph_slot: usize,
    ) -> Result<js_runtime::code::ModuleInstanceId, InterpError> {
        self.module_instances
            .as_ref()
            .and_then(|m| m.forward.get(graph_slot).copied())
            .ok_or_else(|| {
                InterpError::Internal(format!("module graph slot {graph_slot} has no instance id"))
            })
    }

    /// Resolve `import.meta` for the current frame's Module Record instance.
    ///
    /// `import.meta` is keyed by Module Record identity (`module_instance`),
    /// NOT graph slot: the meta object must stay stable across
    /// resumptions/continuations AND across executions — an escaped module
    /// function called after its graph is destroyed resolves `import.meta` on a
    /// LATER interpreter, so the cache lives in the engine-spanning
    /// `PersistentVmState`, not on `Interpreter`.
    ///
    /// The two-phase borrow dance keeps the cache reentrancy-safe:
    /// 1. `module_instance` is read off the top frame. `None` is impossible in
    ///    well-formed execution (the compiler rejects `import.meta` outside a
    ///    module body, so a module frame always carries an instance), so it is
    ///    surfaced as `InterpError::Internal` — never a `panic`.
    /// 2. A read-only probe of the persistent cache (brief borrow, released at
    ///    the statement end).
    /// 3. On a miss, the null-prototype object is built with NO persistent
    ///    borrow held — so no JS/getter/host hook can ever run under a
    ///    `RefMut<PersistentVmState>`.
    /// 4. A second (mutable) borrow inserts via entry/`or_insert`: if a value
    ///    for this id appeared between 2 and 4, the existing one wins and the
    ///    fresh object is dropped — no duplicate, no overwrite.
    fn get_import_meta_value(&mut self) -> Result<Value, InterpError> {
        let instance = self.top().module_instance.ok_or_else(|| {
            InterpError::Internal("GetImportMeta executed outside a module frame".into())
        })?;
        let cached = self.persistent.borrow().get_import_meta(instance);
        Ok(match cached {
            Some(value) => value,
            None => {
                let object = js_runtime::object::ObjectData::new_handle();
                object.borrow_mut().set_explicit_null_prototype(true);
                let created = Value::object(object);
                self.persistent
                    .borrow_mut()
                    .get_or_insert_import_meta(instance, created)
            }
        })
    }

    /// Register the instantiated module graph used by deferred namespace
    /// objects. Ordinary dependencies are evaluated recursively when a
    /// deferred namespace first becomes observable.
    pub fn configure_module_graph(
        &mut self,
        locals: Vec<Vec<js_runtime::value::Cell>>,
        has_tla: Vec<bool>,
        requested_deps: Vec<Vec<usize>>,
        evaluation_deps: Vec<Vec<usize>>,
    ) {
        self.deferred_modules = Some(DeferredModuleGraph {
            preinitialized: Default::default(),
            locals,
            has_tla,
            requested_deps,
            evaluation_deps,
        });
    }

    pub fn configure_preinitialized_modules(&mut self, entries: impl Iterator<Item = usize>) {
        if let Some(graph) = self.deferred_modules.as_mut() {
            graph.preinitialized = entries.collect();
        }
    }

    pub fn configure_dynamic_imports(
        &mut self,
        resolutions: Vec<Vec<Result<usize, DynamicImportError>>>,
    ) {
        self.dynamic_imports = Some(resolutions);
    }

    pub fn configure_script_dynamic_imports(
        &mut self,
        resolutions: Vec<Result<usize, DynamicImportError>>,
    ) {
        self.script_dynamic_imports = Some(resolutions);
    }

    /// Install the shared module-evaluation-state table (the same
    /// `Rc<RefCell<...>>` the engine's `ModuleGraph` owns), so a deferred
    /// namespace `[[Get]]` can read a module's LIVE status while it is
    /// mid-(async-)evaluation and re-throw its cached error. Called once per
    /// `run_module`, after `configure_module_graph`; `None`/absent for
    /// Script/eval runs.
    pub fn configure_module_evaluation_state(
        &mut self,
        state: Rc<RefCell<Vec<crate::ModuleEvaluationState>>>,
    ) {
        self.evaluation_status = Some(state);
    }

    /// Replace the host root set with every GC value the engine's
    /// `ModuleGraph` holds right now (module namespaces, environment/source
    /// cells, evaluation values, dynamic-import waiter promises). The engine
    /// calls this before every round of interpreter-driven bytecode
    /// execution: graph-only values are invisible to the precise roots, so
    /// without this snapshot a minor GC collects live objects mid-run
    /// (use-after-free — see `host_roots`).
    pub fn install_host_roots(
        &mut self,
        values: Vec<Value>,
        cells: Vec<js_runtime::value::Cell>,
    ) {
        self.host_roots = values;
        self.host_cell_roots = cells;
    }

    pub fn configure_module_realms(&mut self, realms: Vec<Option<js_runtime::code::RealmId>>) {
        self.module_realms = realms;
    }

    pub(crate) fn request_shadow_import(
        &mut self,
        realm: js_runtime::code::RealmId,
        specifier: String,
        promise: js_runtime::object::JsObject,
    ) {
        if self.dynamic_imports.is_none() && self.script_dynamic_imports.is_none() {
            crate::builtins::reject_promise(
                self,
                promise,
                type_error("no module loader is available"),
            );
            return;
        }
        self.dynamic_import_requests.push_back(DynamicImportRequest {
            target_realm: Some(realm),
            referrer: self.frames.last().and_then(|frame| frame.graph_slot),
            resolution: None,
            specifier,
            phase: js_syntax::ImportPhase::Eval,
            attributes: Vec::new(),
            promise,
        });
    }

    pub fn take_dynamic_import_requests(&mut self) -> Vec<DynamicImportRequest> {
        self.dynamic_import_requests.drain(..).collect()
    }

    pub fn enqueue_dynamic_import_requests(
        &mut self,
        requests: impl IntoIterator<Item = DynamicImportRequest>,
    ) {
        self.dynamic_import_requests.extend(requests);
    }

    pub fn has_dynamic_import_requests(&self) -> bool {
        !self.dynamic_import_requests.is_empty()
    }

    pub fn has_unresolved_dynamic_import_requests(&self) -> bool {
        self.dynamic_import_requests
            .iter()
            .any(|request| request.resolution.is_none())
    }

    pub fn has_promise_jobs(&self) -> bool {
        !self.jobs.is_empty() || self.persistent.borrow().atomics_waiters.iter()
            .any(|(waiter, _)| waiter.poll().is_some())
    }

    /// The current realm's `%ArrayPrototype%`, for ordinary array construction.
    /// Read straight from the realm so each interpreter's arrays link to its own
    /// prototype — no thread-local, so two interpreters on one thread stay
    /// isolated. Returns `None` only before realm bootstrapping sets the field.
    pub fn array_prototype(&self) -> Option<Value> {
        self.ctx
            .realm
            .borrow()
            .array_proto
            .as_ref()
            .map(|handle| Value::object(handle.clone()))
    }

    /// The current realm's `%SetPrototype%` (set-operation result sets link
    /// here).
    pub fn set_prototype(&self) -> Option<Value> {
        self.ctx.realm.borrow().set_proto.clone().map(Value::object)
    }

    /// The current realm's `%MapPrototype%` (grouping results link here).
    pub fn map_prototype(&self) -> Option<Value> {
        self.ctx.realm.borrow().map_proto.clone().map(Value::object)
    }

    pub fn regexp_prototype(&self) -> Option<Value> {
        self.ctx
            .realm
            .borrow()
            .regexp_proto
            .clone()
            .map(Value::object)
    }

    /// The current realm's `%RegExp%` intrinsic, used as the
    /// `defaultConstructor` argument to `SpeciesConstructor`.
    pub(crate) fn regexp_constructor(&self) -> Option<Value> {
        self.ctx.realm.borrow().globals.get("RegExp").cloned()
    }

    /// Read the current realm's legacy RegExp last-match record (Annex B
    /// §22.2.10). The closure runs while both borrows are live, so no
    /// borrowed handle can escape across a JS call.
    pub(crate) fn with_legacy_regexp_statics<R>(
        &self,
        f: impl FnOnce(&js_runtime::realm::LegacyRegExpStatics) -> R,
    ) -> R {
        f(&self.ctx.realm.borrow().legacy_regexp_statics.borrow())
    }

    /// Overwrite the current realm's legacy RegExp last-match record.
    pub(crate) fn with_legacy_regexp_statics_mut<R>(
        &self,
        f: impl FnOnce(&mut js_runtime::realm::LegacyRegExpStatics) -> R,
    ) -> R {
        f(&mut self.ctx.realm.borrow().legacy_regexp_statics.borrow_mut())
    }

    /// The current realm's `%StringPrototype%`. Primitive-string wrappers link
    /// here so they resolve `@@iterator` (and other inherited methods) through
    /// the proper prototype chain. Returns `None` only before realm
    /// bootstrapping sets the field.
    pub fn string_prototype(&self) -> Option<Value> {
        self.ctx
            .realm
            .borrow()
            .string_proto
            .as_ref()
            .map(|handle| Value::object(handle.clone()))
    }

    pub(crate) fn array_iterator_prototype(&self) -> Option<Value> {
        self.ctx
            .realm
            .borrow()
            .array_iterator_proto
            .as_ref()
            .map(|handle| Value::object(handle.clone()))
    }

    pub(crate) fn iterator_constructor(&self) -> Option<Value> {
        self.ctx.realm.borrow().globals.get("Iterator").cloned()
    }

    pub(crate) fn iterator_prototype_handle(&self) -> Option<js_runtime::object::JsObject> {
        self.ctx.realm.borrow().iterator_proto.clone()
    }

    pub(crate) fn iterator_helper_prototype(&self) -> Option<Value> {
        self.ctx
            .realm
            .borrow()
            .iterator_helper_proto
            .clone()
            .map(Value::object)
    }

    pub(crate) fn iterator_wrapper_prototype(&self) -> Option<Value> {
        self.ctx
            .realm
            .borrow()
            .iterator_wrapper_proto
            .clone()
            .map(Value::object)
    }

    pub(crate) fn string_iterator_prototype(&self) -> Option<Value> {
        self.ctx
            .realm
            .borrow()
            .string_iterator_proto
            .as_ref()
            .map(|handle| Value::object(handle.clone()))
    }

    pub(crate) fn regexp_string_iterator_prototype(&self) -> Option<Value> {
        self.ctx
            .realm
            .borrow()
            .regexp_string_iterator_proto
            .as_ref()
            .map(|handle| Value::object(handle.clone()))
    }

    pub(crate) fn array_buffer_prototype(&self) -> Option<Value> {
        self.ctx
            .realm
            .borrow()
            .array_buffer_proto
            .as_ref()
            .map(|handle| Value::object(handle.clone()))
    }

    pub(crate) fn shared_array_buffer_prototype(&self) -> Option<Value> {
        self.ctx
            .realm
            .borrow()
            .shared_array_buffer_proto
            .as_ref()
            .map(|handle| Value::object(handle.clone()))
    }

    pub(crate) fn data_view_prototype(&self) -> Option<Value> {
        self.ctx
            .realm
            .borrow()
            .data_view_proto
            .as_ref()
            .map(|handle| Value::object(handle.clone()))
    }

    pub(crate) fn intl_fallback(&self) -> Value {
        let realm = self.ctx.realm.borrow();
        let symbol = realm.intl_fallback.get_or_init(||
            js_runtime::value::JsSymbol::new(Some("IntlLegacyConstructedSymbol".into())));
        Value::symbol(symbol.clone())
    }

    pub(crate) fn intl_prototype(&self, name: &str) -> Option<Value> {
        self.ctx.realm.borrow().intl_prototypes.get(name).cloned().map(Value::object)
    }

    pub(crate) fn temporal_plain_date_prototype(&self) -> Option<Value> {
        self.ctx
            .realm
            .borrow()
            .temporal_plain_date_proto
            .as_ref()
            .map(|handle| Value::object(handle.clone()))
    }

    pub(crate) fn temporal_plain_month_day_prototype(&self) -> Option<Value> {
        self.ctx
            .realm
            .borrow()
            .temporal_plain_month_day_proto
            .as_ref()
            .map(|handle| Value::object(handle.clone()))
    }

    pub(crate) fn temporal_plain_year_month_prototype(&self) -> Option<Value> {
        self.ctx
            .realm
            .borrow()
            .temporal_plain_year_month_proto
            .as_ref()
            .map(|handle| Value::object(handle.clone()))
    }

    pub(crate) fn temporal_plain_date_time_prototype(&self) -> Option<Value> {
        self.ctx
            .realm
            .borrow()
            .temporal_plain_date_time_proto
            .as_ref()
            .map(|handle| Value::object(handle.clone()))
    }

    pub(crate) fn temporal_plain_time_prototype(&self) -> Option<Value> {
        self.ctx
            .realm
            .borrow()
            .temporal_plain_time_proto
            .as_ref()
            .map(|handle| Value::object(handle.clone()))
    }

    pub(crate) fn temporal_instant_prototype(&self) -> Option<Value> {
        self.ctx
            .realm
            .borrow()
            .temporal_instant_proto
            .as_ref()
            .map(|handle| Value::object(handle.clone()))
    }

    pub(crate) fn temporal_duration_prototype(&self) -> Option<Value> {
        self.ctx
            .realm
            .borrow()
            .temporal_duration_proto
            .as_ref()
            .map(|handle| Value::object(handle.clone()))
    }

    pub(crate) fn temporal_zoned_date_time_prototype(&self) -> Option<Value> {
        self.ctx
            .realm
            .borrow()
            .temporal_zoned_date_time_proto
            .as_ref()
            .map(|handle| Value::object(handle.clone()))
    }

    pub(crate) fn typed_array_instance_prototype(
        &self,
        kind: js_runtime::object::TypedArrayKind,
    ) -> Option<Value> {
        self.ctx
            .realm
            .borrow()
            .typed_array_protos
            .get(kind.class_name())
            .map(|handle| Value::object(handle.clone()))
    }

    pub(crate) fn collection_iterator_prototype(&self, map: bool) -> Option<Value> {
        let realm = self.ctx.realm.borrow();
        let prototype = if map {
            &realm.map_iterator_proto
        } else {
            &realm.set_iterator_proto
        };
        prototype
            .as_ref()
            .map(|handle| Value::object(handle.clone()))
    }

    /// The current realm's `%ObjectPrototype%`, for ordinary object allocation.
    pub fn object_prototype(&self) -> Option<Value> {
        self.ctx
            .realm
            .borrow()
            .object_proto
            .as_ref()
            .map(|handle| Value::object(handle.clone()))
    }

    /// The current realm's callable `%FunctionPrototype%` object.
    pub fn function_prototype(&self) -> Option<Value> {
        self.ctx.realm.borrow().function_proto.clone()
    }

    pub fn async_function_prototype(&self) -> Option<Value> {
        self.ctx
            .realm
            .borrow()
            .async_function_proto
            .as_ref()
            .map(|prototype| Value::object(prototype.clone()))
    }

    pub fn generator_function_prototype(&self) -> Option<Value> {
        self.ctx
            .realm
            .borrow()
            .generator_function_proto
            .as_ref()
            .map(|prototype| Value::object(prototype.clone()))
    }

    pub fn generator_prototype(&self) -> Option<Value> {
        self.ctx
            .realm
            .borrow()
            .generator_proto
            .as_ref()
            .map(|prototype| Value::object(prototype.clone()))
    }

    pub fn async_generator_function_prototype(&self) -> Option<Value> {
        self.ctx
            .realm
            .borrow()
            .async_generator_function_proto
            .as_ref()
            .map(|prototype| Value::object(prototype.clone()))
    }

    pub fn async_generator_prototype(&self) -> Option<Value> {
        self.ctx
            .realm
            .borrow()
            .async_generator_proto
            .as_ref()
            .map(|prototype| Value::object(prototype.clone()))
    }

    /// The current realm's `%Promise%` constructor, cached at bootstrap so
    /// `PromiseResolve(%Promise%, x)` can do the spec's species identity check
    /// `SameValue(Get(x, "constructor"), %Promise%)` without a global lookup on
    /// every `await`. `None` only before `wire_promise_constructor` runs.
    pub fn promise_constructor(&self) -> Option<Value> {
        self.ctx.realm.borrow().promise_ctor.clone()
    }

    /// The current realm's PER-REALM `%PromisePrototype%` as a `Value`, used as
    /// the `[[Prototype]]` of every promise created in this realm. Falls back to
    /// a bare ordinary object only before `wire_promise_constructor` runs (so
    /// promises allocated during bootstrap still get a valid prototype); the
    /// species check is unreachable until bootstrap finishes anyway. Per-realm,
    /// not a thread-local — two realms on one thread keep independent prototypes.
    pub(crate) fn promise_prototype_value(&self) -> Value {
        self.ctx
            .realm
            .borrow()
            .promise_proto
            .as_ref()
            .map(|handle| Value::object(handle.clone()))
            .unwrap_or_else(|| Value::object(js_runtime::object::ObjectData::new_handle()))
    }

    /// The current realm's `%AsyncFromSyncIteratorPrototype%`, the
    /// `[[Prototype]]` of every async-from-sync iterator wrapper. `None` until
    /// `install_async_from_sync_prototype` runs at bootstrap.
    pub fn async_from_sync_prototype(&self) -> Option<Value> {
        self.ctx
            .realm
            .borrow()
            .async_from_sync_proto
            .as_ref()
            .map(|handle| Value::object(handle.clone()))
    }

    /// The current realm's `%AbstractModuleSourcePrototype%`, the
    /// `[[Prototype]]` of every host-created ModuleSource object. `None`
    /// before the interpreter intrinsics block bootstraps it.
    pub fn abstract_module_source_prototype(&self) -> Option<Value> {
        self.ctx
            .realm
            .borrow()
            .abstract_module_source_proto
            .as_ref()
            .map(|handle| Value::object(handle.clone()))
    }

    /// Execute a module and retain source identity, throw location and the
    /// JavaScript call stack when execution does not complete normally.
    /// GC root provider 入口:从裸地址重建 `&Interpreter` 并遍历其全部
    /// GC 可达状态。GC 在安全点触发(mutator 暂停),重建的共享引用不会
    /// 与任何访问并发 —— 这是 GC 实现的惯例(Boehm 等)。
    fn gc_trace_roots_entry(addr: usize, v: &mut dyn js_runtime::gc::Visitor) {
        let interp = unsafe { &*(addr as *const Interpreter) };
        interp.trace_roots(v);
    }

    /// Interpreter 持有的全部 GC 根:活跃 frames(operand 栈/局部 cell/
    /// 环境)、微任务队列、各类挂起状态(async/模块/生成器)、动态 import
    /// 请求、realm 与引擎级持久状态。
    pub fn trace_roots(&self, v: &mut dyn js_runtime::gc::Visitor) {
        use js_runtime::gc::Trace;
        self.ctx.realm.borrow().trace(v);
        self.persistent.borrow().trace_roots(v);
        self.regexp_literals.trace(v);
        for frame in &self.frames {
            trace_frame_roots(frame, v);
        }
        for job in &self.jobs {
            match job {
                PromiseJob::Reaction { reaction, argument, .. } => {
                    reaction.trace(v);
                    v.visit_value(argument);
                }
                PromiseJob::ResolveThenable { promise, thenable, then } => {
                    v.visit_object(promise);
                    v.visit_value(thenable);
                    v.visit_value(then);
                }
                PromiseJob::AsyncGeneratorRequest { generator, request } => {
                    v.visit_gc(generator.header_ptr());
                    request.trace(v);
                }
            }
        }
        for sm in self.suspended_modules.values() {
            for frame in &sm.frames {
                trace_frame_roots(frame, v);
            }
            v.visit_value(&sm.awaited);
        }
        for req in &self.dynamic_import_requests {
            v.visit_object(&req.promise);
        }
        if let Some(dm) = &self.deferred_modules {
            for cells in &dm.locals {
                for c in cells {
                    v.visit_cell(c);
                }
            }
        }
        if let Some(es) = &self.evaluation_status {
            for s in es.borrow().iter() {
                if let Some(e) = &s.error {
                    v.visit_value(e);
                }
            }
        }
        // Cached global-lexical cells share identity with the realm's
        // GlobalLexicalRecord cells (traced via `realm` above); listed here
        // so the cache stays correct even if that sharing ever changes.
        for cell in self.global_cell_cache.values() {
            v.visit_cell(cell);
        }
        // Host (engine-side ModuleGraph) values: namespaces, environment
        // cells, waiters — reachable ONLY through the graph, so they must be
        // traced explicitly or a minor GC collects them mid-run.
        v.visit_value_slice(&self.host_roots);
        for cell in &self.host_cell_roots {
            v.visit_cell(cell);
        }
    }

}

/// Build the default native-function table (generator `.next`/`.return`/`.
/// throw`, then the Array/String builtin methods).
fn default_natives() -> Vec<Box<dyn NativeFn>> {
    let mut v: Vec<Box<dyn NativeFn>> =
        vec![Box::new(GenNext), Box::new(GenReturn), Box::new(GenThrow)];
    v.extend(crate::builtins::all_builtins());
    // The async-generator trio occupies the slots right after the builtin
    // range (native_id::ASYNC_GEN_*), keeping `natives[id] == id` aligned.
    v.push(Box::new(generator::AsyncGenNext));
    v.push(Box::new(generator::AsyncGenReturn));
    v.push(Box::new(generator::AsyncGenThrow));
    v
}

/// The current realm's %ObjectPrototype% for free-function object minters
/// (`iter_result` has 40+ callers and no interpreter handle). Updated at realm
/// activation; a `None` (no realm yet) leaves the object proto-less, which is
/// the previous behavior.
thread_local! {
    static CURRENT_OBJECT_PROTO: std::cell::RefCell<Option<Value>> =
        const { std::cell::RefCell::new(None) };
}

pub(crate) fn set_current_object_proto(proto: Option<Value>) {
    // The slot holds a live Gc handle across arbitrary code, so it MUST be a
    // GC root: register the tracer exactly once (the FIRST Interpreter::new).
    thread_local! {
        static ROOTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    if !ROOTED.replace(true) {
        js_runtime::gc::heap::add_extra_root_tracer(|visitor| {
            CURRENT_OBJECT_PROTO.with(|slot| {
                if let Some(value) = slot.borrow().as_ref() {
                    visitor.visit_value(value);
                }
            });
        });
    }
    CURRENT_OBJECT_PROTO.with(|slot| *slot.borrow_mut() = proto);
}

fn current_object_proto() -> Option<Value> {
    CURRENT_OBJECT_PROTO.with(|slot| slot.borrow().clone())
}

/// Construct an iterator-result object `{ value, done }` with
/// `[[Prototype]] = %ObjectPrototype%` (CreateIterResultObject §8.7.2).
pub(crate) fn iter_result(value: Value, done: bool) -> Value {
    let o = js_runtime::object::ObjectData::new_handle();
    {
        let mut b = o.borrow_mut();
        b.proto = current_object_proto();
        b.insert_string_property(
            "value".to_string(),
            js_runtime::object::PropertyDescriptor::data(value),
        );
        b.insert_string_property(
            "done".to_string(),
            js_runtime::object::PropertyDescriptor::data(Value::boolean(done)),
        );
    }
    Value::object(o)
}

/// GC 持久根注册 guard:构造时把 Interpreter 压入 GC root provider 栈,
/// drop 时弹出(嵌套 Interpreter 结束后恢复外层)。
struct GcRoots;

impl GcRoots {
    fn install(interp: &Interpreter) -> GcRoots {
        js_runtime::gc::heap::note_stack_base();
        js_runtime::gc::heap::push_root_provider(
            interp as *const Interpreter as usize,
            Interpreter::gc_trace_roots_entry,
        );
        GcRoots
    }
}

impl Drop for GcRoots {
    fn drop(&mut self) {
        js_runtime::gc::heap::pop_root_provider();
    }
}

/// 遍历一个 CallFrame 持有的全部 GC 指针(活跃或挂起)。
fn trace_frame_roots(frame: &CallFrame, v: &mut dyn js_runtime::gc::Visitor) {
    use js_runtime::gc::Trace;
    v.visit_value_slice(&frame.registers);
    v.visit_value_slice(&frame.member_keys);
    for c in &frame.locals {
        v.visit_cell(c);
    }
    v.visit_value_slice(&frame.arguments);
    v.visit_opt_value(&frame.deferred_arguments);
    for c in frame.upvalues.iter() {
        v.visit_cell(c);
    }
    if let Some(env) = &frame.dynamic_environment {
        v.visit_dynamic_env(env);
    }
    for e in &frame.outer_dynamic_environments {
        v.visit_dynamic_env(e);
    }
    v.visit_value_slice(&frame.with_environments);
    frame.binding_references.trace(v);
    v.visit_opt_value(&frame.statement_completion);
    v.visit_value(&frame.this);
    v.visit_cell(&frame.this_binding);
    if let Some(c) = &frame.captured_this {
        v.visit_cell(c);
    }
    if let Some(g) = &frame.generator {
        v.visit_gc(g.header_ptr());
    }
    v.visit_opt_value(&frame.constructor);
    v.visit_opt_value(&frame.new_target);
    v.visit_opt_object(&frame.async_generator_promise);
    v.visit_opt_object(&frame.async_promise);
    if let Some((_, val)) = &frame.generator_resume {
        v.visit_value(val);
    }
    for handler in &frame.try_stack {
        handler.trace(v);
    }
    if let Some(c) = &frame.completion {
        c.trace(v);
    }
    v.visit_opt_value(&frame.superclass);
    v.visit_opt_value(&frame.home_object);
    if let Some(keys) = &frame.class_field_keys {
        for val in keys.borrow().iter() {
            v.visit_value(val);
        }
    }
    for s in &frame.disposable_scopes {
        s.trace(v);
    }
    if let Some(p) = &frame.pending_control {
        p.trace(v);
    }
    if let Some(d) = &frame.dispose_continuation {
        trace_dispose_continuation(d, v);
    }
}

fn trace_dispose_continuation(d: &js_runtime::value::DisposeContinuation, v: &mut dyn js_runtime::gc::Visitor) {
    use js_runtime::gc::Trace;
    for r in &d.remaining {
        r.trace(v);
    }
    v.visit_opt_value(&d.accumulated);
    if let Some(p) = &d.pending {
        p.trace(v);
    }
}

fn type_error(message: &str) -> Value {
    crate::builtins::error_ctor(&Value::undefined(), &[Value::string(message)], "TypeError")
}

/// A `RangeError` value (used by BigInt division-by-zero and out-of-range
/// exponent/shift — ECMA-262 §13.5 et al. raise RangeError for these).
fn range_error(message: &str) -> Value {
    crate::builtins::error_ctor(&Value::undefined(), &[Value::string(message)], "RangeError")
}

fn constant_string(module: &BytecodeModule, index: u16) -> String {
    match module.constants.get(index).data() {
        ValueData::String(value) => value.as_str().to_string(),
        _ => String::new(),
    }
}

fn type_error_named(name: &str, message: &str) -> Value {
    crate::builtins::error_ctor(&Value::undefined(), &[Value::string(message)], name)
}

/// `obj[key] = value` for object/array targets.
pub(crate) fn set_property(obj: &Value, key: &Value, value: Value) {
    let _ = set_property_checked(obj, key, value);
}

/// Run a module end-to-end, lifting structured runtime failures into the
/// legacy `DiagResult` shape. New host integrations should prefer
/// [`Interpreter::run_module_report`] so JavaScript exceptions remain distinct.
pub fn run(module: Rc<BytecodeModule>, ctx: RealmContext) -> DiagResult<Value> {
    match Interpreter::new(
        ctx,
        Rc::new(RefCell::new(crate::persistent::PersistentVmState::default())),
    )
    .run_module_report(module)
    {
        Ok(v) => Ok(v),
        Err(RuntimeError::Fault(error)) => {
            let mut diagnostic = js_diagnostics::Diagnostic::new(
                js_diagnostics::Severity::Bug,
                error.span(),
                error.message,
            )
            .with_phase(js_diagnostics::DiagnosticPhase::Internal)
            .with_code("JS-INTERNAL");
            for frame in error.stack.iter().skip(1) {
                diagnostic =
                    diagnostic.with_note(frame.span, format!("called from `{}`", frame.function));
            }
            Err(vec![diagnostic])
        }
        Err(RuntimeError::Exception(error)) => {
            let mut diagnostic = js_diagnostics::Diagnostic::error(
                error.span(),
                format!("Uncaught {}", to_string(&error.value)),
            )
            .with_phase(js_diagnostics::DiagnosticPhase::Runtime)
            .with_code("JS-RUNTIME");
            for frame in error.stack.iter().skip(1) {
                diagnostic =
                    diagnostic.with_note(frame.span, format!("called from `{}`", frame.function));
            }
            Err(vec![diagnostic])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn returns_undefined_for_empty_module() {
        let module = js_bytecode::compile_program(&js_syntax::ast::Program::new(
            js_syntax::Span::DUMMY,
            js_syntax::ast::ProgramKind::Script,
            vec![],
        ))
        .expect("compile");
        let v = Interpreter::fresh()
            .run_module(Rc::new(module))
            .expect("run");
        assert!(v.is_undefined());
    }

    /// `GetImportMeta` on a frame with no Module Record identity
    /// (`module_instance == None`) is impossible in well-formed execution — the
    /// compiler rejects `import.meta` outside a module body, so a module frame
    /// always carries an instance. It MUST therefore surface as
    /// `InterpError::Internal`, never a `panic` (a corrupted invariant becomes a
    /// test failure, not a process abort). A None-instance frame is constructed
    /// directly here (`CallFrame::new` defaults `module_instance` to `None`).
    #[test]
    fn get_import_meta_without_module_instance_is_internal_not_panic() {
        let mut interp = Interpreter::fresh();
        interp
            .frames
            .push(CallFrame::new(0, js_syntax::Span::DUMMY));
        match interp.get_import_meta_value() {
            Err(InterpError::Internal(msg)) => assert!(
                msg.contains("module"),
                "expected an Internal error mentioning module, got: {msg}"
            ),
            other => panic!("expected InterpError::Internal, got {other:?}"),
        }
    }

    /// `run_registered_code` resolves its bytecode from the code store by id
    /// ALONE (the single source of bytecode identity — no competing `module`
    /// argument). A `code_id` that was never registered is impossible in well-
    /// formed execution (an id is only handed out by `register_code`), so a store
    /// miss MUST surface as `InterpError::Internal` — never a silent fallback to
    /// stale/wrong bytecode or an out-of-bounds risk. Forged id 99_999 below was
    /// never registered, so the run rejects it before touching any frame.
    #[test]
    fn run_registered_code_rejects_unknown_code_id() {
        let mut interp = Interpreter::fresh();
        let unknown = js_runtime::code::CodeId::from_raw(99_999);
        match interp.run_registered_code(unknown) {
            Err(InterpError::Internal(msg)) => assert!(
                msg.contains("code id"),
                "expected an Internal error mentioning the unregistered code id, got: {msg}"
            ),
            other => {
                panic!("expected InterpError::Internal for an unregistered code id, got {other:?}")
            }
        }
    }

    /// A deferred-namespace status read/write MUST surface a missing or
    /// out-of-bounds evaluation-state table as `InterpError::Internal`. The graph
    /// and the status table are kept slot-parallel by construction, so a mismatch
    /// is a corrupted invariant — never a silent fallback to `Unlinked` (which
    /// would re-evaluate or skip the wrong module) and never a `panic`. Forged
    /// index 5 is out of bounds for the single-entry table installed below, and
    /// `fresh()` carries no table at all.
    #[test]
    fn evaluation_state_table_out_of_bounds_is_internal_not_silent() {
        let mut interp = Interpreter::fresh();
        // No table configured (Script/eval): a read must NOT silently yield
        // `Unlinked`.
        match interp.module_status(0) {
            Err(InterpError::Internal(msg)) => assert!(
                msg.contains("state"),
                "expected an Internal error mentioning the state table, got: {msg}"
            ),
            other => panic!("missing table must be Internal, got {other:?}"),
        }
        // Install a single-entry table; index 5 is out of bounds.
        let table = Rc::new(RefCell::new(vec![crate::ModuleEvaluationState {
            status: ModuleStatus::Linked,
            error: None,
        }]));
        interp.configure_module_evaluation_state(table);
        match interp.module_status(5) {
            Err(InterpError::Internal(msg)) => assert!(
                msg.contains("out of bounds"),
                "expected an out-of-bounds Internal error, got: {msg}"
            ),
            other => panic!("OOB index must be Internal, got {other:?}"),
        }
        match interp.set_module_status(5, ModuleStatus::Evaluating) {
            Err(InterpError::Internal(_)) => {}
            other => panic!("OOB set must be Internal, got {other:?}"),
        }
        match interp.module_cached_error(5) {
            Err(InterpError::Internal(_)) => {}
            other => panic!("OOB error read must be Internal, got {other:?}"),
        }
        // In-bounds access still works and is unchanged by the hardening.
        assert_eq!(interp.module_status(0).unwrap(), ModuleStatus::Linked);
        assert!(interp.module_cached_error(0).unwrap().is_none());
    }

    // ---- IteratorRecord / iterator-opcode semantics -----------------------
    //
    // The shared iterator primitives (`iterator_call_next` /
    // `iterator_complete` / `iterator_value` / `iterator_close`) are exercised
    // here through the bytecode paths that already exist: array spread
    // (GetIterator + IterNext + GetProp), `yield*` (step_yield_star), and the
    // throwing accessor paths. `for-of` lowers to the frozen `IterStep` opcode,
    // which Agent B's compiler consumes with `JumpIfFalse`; the spread path is
    // used where possible because it does not depend on that branching shape.
    //
    // The tests assert the *runtime* behaviour the ECMA-262 algorithms require:
    // observable `@@iterator`, done stickiness, result validation, error
    // propagation, iterator-to-array, and realm Array prototype.

    fn run(src: &str) -> Result<Value, String> {
        let prog = js_parser::parse(src).map_err(|e| format!("parse: {:?}", e))?;
        let module =
            js_bytecode::compile_program(&prog).map_err(|e| format!("compile: {:?}", e))?;
        Interpreter::fresh()
            .run_module(Rc::new(module))
            .map_err(|e| format!("run: {:?}", e))
    }

    fn run_ok(src: &str) -> Value {
        run(src).unwrap_or_else(|e| panic!("{}", e))
    }

    /// Run a script that must throw; return the thrown Value (for property
    /// inspection). Panics if the script completed normally.
    fn run_throw(src: &str) -> Value {
        let prog = js_parser::parse(src).expect("parse");
        let module = js_bytecode::compile_program(&prog).expect("compile");
        match Interpreter::fresh().run_module(Rc::new(module)) {
            Err(InterpError::Throw(v)) => v,
            other => panic!("expected throw, got {:?}", other),
        }
    }

    /// The thrown value's `name` property (e.g. "TypeError"), or empty.
    fn thrown_name(v: &Value) -> String {
        to_string(&get_property(v, &Value::string("name")))
    }

    /// The thrown value's `message` property, or empty.
    fn thrown_message(v: &Value) -> String {
        to_string(&get_property(v, &Value::string("message")))
    }

    fn as_number(v: &Value) -> f64 {
        match v.data() {
            ValueData::Integer(i) => *i as f64,
            ValueData::Number(n) => *n,
            other => panic!("expected number, got {:?}", other),
        }
    }

    fn as_string(v: &Value) -> String {
        to_string(v)
    }

    /// Custom iterator's `next` is invoked exactly as many times as values are
    /// produced; once `done` is true no further `next` call occurs (done
    /// stickiness). Driven via spread, which calls IterNext once per element.
    #[test]
    fn custom_iterator_next_call_count_and_done_stickiness() {
        let src = "var calls = 0; \
                   var it = {}; \
                   it[Symbol.iterator] = function() { \
                     return { next: function() { \
                       calls = calls + 1; \
                       if (calls <= 2) { return { value: calls, done: false }; } \
                       return { value: undefined, done: true }; \
                     } }; \
                   }; \
                   var arr = [...it]; arr.join(',') + ':' + calls";
        let v = run_ok(src);
        assert_eq!(as_string(&v), "1,2:3");
    }

    /// A non-object iterator result is a TypeError and the iterator is marked
    /// done (no further `next`).
    #[test]
    fn non_object_iterator_result_is_type_error() {
        let src = "var it = { [Symbol.iterator]() { return { next() { return 42 } } } }; \
                   [...it]";
        let thrown = run_throw(src);
        assert_eq!(thrown_name(&thrown), "TypeError");
        assert!(
            thrown_message(&thrown).contains("iterator result is not an object"),
            "message: {}",
            thrown_message(&thrown)
        );
    }

    /// A throwing `done` getter propagates (observable Get runs the accessor).
    #[test]
    fn throwing_done_getter_propagates() {
        let src = "var it = { [Symbol.iterator]() { return { next() { return { \
                   get done() { throw 'done-throw' }, value: 1 } } } } }; \
                   [...it]";
        let err = run(src).expect_err("must throw");
        assert!(format!("{:?}", err).contains("done-throw"));
    }

    /// A throwing `value` getter propagates through the observable Get on the
    /// result object (spread path reads `.value` via GetProp).
    #[test]
    fn throwing_value_getter_propagates() {
        let src = "var it = { [Symbol.iterator]() { return { next() { return { \
                   done: false, get value() { throw 'value-throw' } } } } } }; \
                   [...it]";
        let err = run(src).expect_err("must throw");
        assert!(format!("{:?}", err).contains("value-throw"));
    }

    /// An overridden `Array.prototype[Symbol.iterator]` is observed: spread
    /// resolves the user-installed method rather than silently indexing.
    #[test]
    fn overridden_array_iterator_is_observed() {
        let src = "var hits = 0; \
                   Array.prototype[Symbol.iterator] = function() { \
                     hits++; var i = 0, self = this, len = self.length; \
                     return { next() { \
                       if (i < len) { i++; return { value: self[i-1] * 100, done: false }; } \
                       return { value: undefined, done: true }; \
                     } }; }; \
                   var arr = [...[1,2,3]]; arr.join(',') + '#' + hits";
        let v = run_ok(src);
        // Override produced 100,200,300 (not 1,2,3), proving the lookup
        // resolved to the user-installed method, not the indexing fast path.
        assert_eq!(as_string(&v), "100,200,300#1");
    }

    /// A non-callable `Symbol.iterator` is a TypeError ("not iterable").
    #[test]
    fn non_callable_symbol_iterator_is_type_error() {
        let src = "var a = [1,2]; a[Symbol.iterator] = 5; [...a]";
        let thrown = run_throw(src);
        assert_eq!(thrown_name(&thrown), "TypeError");
        let msg = thrown_message(&thrown);
        assert!(
            msg.contains("not iterable") || msg.contains("not callable"),
            "unexpected message: {}",
            msg
        );
    }

    /// Iterator-to-array (via spread) preserves values in order.
    #[test]
    fn spread_collects_remaining_values_in_order() {
        let src = "var it = { [Symbol.iterator]() { var i = 0; return { next() { \
                   i++; return i <= 3 ? { value: i*10, done: false } \
                                     : { value: undefined, done: true } } } } }; \
                   var arr = [...it]; arr.join(',') + '#' + arr.length";
        let v = run_ok(src);
        assert_eq!(as_string(&v), "10,20,30#3");
    }

    /// Realm Array prototype: a spread result links to the realm's
    /// `%ArrayPrototype%` (Object.getPrototypeOf equals Array.prototype).
    #[test]
    fn spread_result_uses_realm_array_prototype() {
        let src = "var arr = [...[1,2,3]]; \
                   Object.getPrototypeOf(arr) === Array.prototype ? 'yes' : 'no'";
        let v = run_ok(src);
        assert_eq!(as_string(&v), "yes");
    }

    /// `yield*` over an array delegates its values (1 then 2). The argument
    /// passed to the second `.next(99)` is forwarded to the delegate's `next`,
    /// which an indexing array iterator ignores — so the second yielded value
    /// is 2, not 99. This pins the actual `yield*` semantics.
    #[test]
    fn yield_star_over_array_delegates_values() {
        let src = "function* g(){ var result = yield *[1,2]; return result } \
                   var it = g(); it.next().value + ',' + it.next(99).value";
        let v = run_ok(src);
        assert_eq!(as_string(&v), "1,2");
    }

    /// `yield*` over a custom iterator forwards a `throw` to its `throw` method.
    #[test]
    fn yield_star_forwards_throw_to_delegate() {
        let src = "var iterator = { \
                 next: function(){ return { value: 1, done: false } }, \
                 throw: function(v){ return { value: v + 1, done: true } }, \
                 [Symbol.iterator]: function(){ return this } \
               }; \
               function* outer(){ return yield* iterator } \
               var g = outer(); g.next(); g.throw(8).value";
        let v = run_ok(src);
        assert_eq!(as_number(&v), 9.0);
    }

    /// `yield*` over a custom iterator forwards a `return` and observes the
    /// `return()` result value.
    #[test]
    fn yield_star_forwards_return_to_delegate() {
        let src = "var iterator = { \
                 next: function(){ return { value: 1, done: false } }, \
                 return: function(v){ return { value: v + 2, done: true } }, \
                 [Symbol.iterator]: function(){ return this } \
               }; \
               function* outer(){ return yield* iterator } \
               var g = outer(); g.next(); g.return(8).value";
        let v = run_ok(src);
        assert_eq!(as_number(&v), 10.0);
    }

    /// A throwing `next` method propagates through spread.
    #[test]
    fn throwing_next_method_propagates() {
        let src = "var it = { [Symbol.iterator]() { return { next() { throw 'next-throw' } } } }; \
                   [...it]";
        let err = run(src).expect_err("must throw");
        assert!(format!("{:?}", err).contains("next-throw"));
    }

    /// Iterating a string via spread resolves `Symbol.iterator` on
    /// `%StringPrototype%` (installed by Agent C). The lookup is observable,
    /// so deleting that builtin must make strings non-iterable.
    #[test]
    fn spreading_a_string_works() {
        let src = "[...'abc'].join('')";
        let v = run_ok(src);
        assert_eq!(as_string(&v), "abc");
    }

    /// Spreading an array resolves `Symbol.iterator` on `%ArrayPrototype%`
    /// (installed by Agent C) and preserves all values (done stickiness
    /// terminates the loop). The engine's indexing fast path was removed so
    /// user overrides and deletions are honoured.
    #[test]
    fn spreading_an_array_preserves_values() {
        let src = "var arr = [10,20,30]; var spread = [...arr]; \
                   spread.join(',') + '#' + spread.length";
        let v = run_ok(src);
        assert_eq!(as_string(&v), "10,20,30#3");
    }

    /// A `null`/`undefined` iterable is a TypeError ("not iterable").
    #[test]
    fn null_and_undefined_are_not_iterable() {
        for src in ["[...null]", "[...undefined]"] {
            let thrown = run_throw(src);
            assert_eq!(thrown_name(&thrown), "TypeError", "for `{}`", src);
            let msg = thrown_message(&thrown);
            assert!(
                msg.contains("not iterable") || msg.contains("is not a function"),
                "for `{}` unexpected message: {}",
                src,
                msg
            );
        }
    }

    /// A generator retains its iterator across `yield` suspension: stepping the
    /// generator does not lose for-of state. (Spread over a generator drives
    /// IterNext across yield suspension points.)
    #[test]
    fn generator_retains_iteration_state_across_yield() {
        let src = "function* g() { yield 1; yield 2; yield 3 } \
                   var arr = [...g()]; arr.join(',')";
        let v = run_ok(src);
        assert_eq!(as_string(&v), "1,2,3");
    }

    // ---- Agent A round-2: CopyDataProperties observable semantics -----------
    //
    // These tests exercise the `Interpreter::copy_data_properties` path
    // (object spread / object rest lower to the CopyDataProperties opcode).
    // They assert that Get invokes accessor getters, non-enumerable and
    // inherited properties are excluded, Symbol keys are copied, and the
    // exclusion list (object rest) suppresses already-selected keys.

    /// Object spread copies enumerable own properties (string keys).
    #[test]
    fn object_spread_copies_enumerable_own() {
        let src = "var o = { a: 1, b: 2 }; var c = { ...o }; \
                   c.a + ',' + c.b + ',' + (c === o ? 'same' : 'fresh')";
        let v = run_ok(src);
        assert_eq!(as_string(&v), "1,2,fresh");
    }

    /// Object spread invokes an accessor getter via observable Get.
    #[test]
    fn object_spread_invokes_accessor_getter() {
        let src = "var calls = 0; \
                   var o = {}; \
                   Object.defineProperty(o, 'g', { get: function(){ calls++; return 42 }, enumerable: true }); \
                   var c = { ...o }; \
                   c.g + '#' + calls";
        let v = run_ok(src);
        assert_eq!(as_string(&v), "42#1");
    }

    /// Non-enumerable own properties are not copied by spread.
    #[test]
    fn object_spread_skips_non_enumerable() {
        let src = "var o = {}; \
                   Object.defineProperty(o, 'hidden', { value: 7, enumerable: false, configurable: true }); \
                   var c = { ...o }; \
                   'hidden' in c ? 'present' : 'absent'";
        let v = run_ok(src);
        assert_eq!(as_string(&v), "absent");
    }

    /// Symbol-keyed enumerable own properties are copied by spread.
    #[test]
    fn object_spread_copies_symbol_keys() {
        let src = "var s = Symbol('k'); var o = {}; o[s] = 'sym'; \
                   var c = { ...o }; c[s]";
        let v = run_ok(src);
        assert_eq!(as_string(&v), "sym");
    }

    /// Object rest excludes already-selected keys and copies the remainder.
    /// (Only the rest object is asserted here — the `a` binding's value is a
    /// separate concern owned by the compiler's object-pattern leaf.)
    #[test]
    fn object_rest_excludes_selected_keys() {
        let src = "var o = { a: 1, b: 2, c: 3 }; var { a, ...rest } = o; \
                   rest.b + ',' + rest.c + ',' + ('a' in rest ? 'hasA' : 'noA')";
        let v = run_ok(src);
        assert_eq!(as_string(&v), "2,3,noA");
    }

    /// CopyDataProperties of a null/undefined source yields an empty object.
    #[test]
    fn object_spread_of_null_is_empty() {
        let src = "var c = { ...null, ...undefined }; \
                   Object.keys(c).length";
        let v = run_ok(src);
        assert_eq!(as_number(&v), 0.0);
    }

    /// IterValue value-abrupt sets `[[Done]]`: when the `value` getter throws
    /// inside an array-pattern rest, the iterator's `return` is NOT invoked
    /// (close-skip completion-record rule). The throw propagates.
    #[test]
    fn iter_value_abrupt_skips_return() {
        let src = "var returns = 0; \
                   var it = { [Symbol.iterator]() { var i = 0; return { \
                     next() { i++; return i <= 2 ? { get value() { throw 'v-throws' }, done: false } : { value: undefined, done: true } }, \
                     return() { returns++; return {} } \
                   } } }; \
                   try { var [...rest] = it; } catch (e) {} \
                   returns";
        let v = run_ok(src);
        assert_eq!(as_number(&v), 0.0);
    }

    #[test]
    fn gen_return_runs_dstr_iterator_close() {
        // `iter.return(v)` on a generator suspended inside an array-pattern's
        // element loop must run IteratorClose (calling `iterator.return()`)
        // before completing — the core Return-through-finally fix.
        let src = "var nextCount = 0; var returnCount = 0; var thisValue = null; \
                   var iterator = { next() { nextCount++; return {done: false, value: undefined} }, return() { thisValue = this; returnCount++; return {} } }; \
                   var iterable = {}; iterable[Symbol.iterator] = function() { return iterator; }; \
                   function* g() { var result; var vals = iterable; result = [ {} = yield ] = vals; } \
                   var iter = g(); iter.next(); \
                   var r = iter.return(777); \
                   returnCount + ',' + nextCount + ',' + r.value + ',' + r.done + ',' + (thisValue === iterator)";
        let v = run_ok(src);
        assert_eq!(as_string(&v), "1,1,777,true,true");
    }

    #[test]
    fn dstr_no_gen_in_try() {
        // Plain destructuring (no generator) that throws via iterator.return,
        // wrapped in try/catch — isolates whether dstr handlers interfere
        // with the caller's try/catch.
        let src = "var iterator = { next() { return {done:false, value:undefined} }, return() { throw 'ret-throws' } }; \
                   var iterable = {}; iterable[Symbol.iterator] = function() { return iterator; }; \
                   var thrown = null; \
                   try { var [a] = iterable; } catch (e) { thrown = e; } \
                   'caught:' + thrown";
        let v = run_ok(src);
        assert_eq!(as_string(&v), "caught:ret-throws");
    }

    #[test]
    fn gen_return_dstr_return_throws_propagates() {
        // generator .return() where the dstr IteratorClose's iterator.return()
        // throws: the throw must propagate to the caller's try/catch (Return
        // completion does NOT suppress the inner throw — IteratorClose §8).
        let src = "var iterator = { next() { return {done:false, value:undefined} }, return() { throw 'ret-throws' } }; \
                   var iterable = {}; iterable[Symbol.iterator] = function() { return iterator; }; \
                   function* g() { var result; result = [ {} = yield ] = iterable; } \
                   var iter = g(); iter.next(); \
                   var thrown = null; \
                   try { iter.return(777); } catch (e) { thrown = e; } \
                   'caught:' + thrown";
        let v = run_ok(src);
        assert_eq!(as_string(&v), "caught:ret-throws");
    }
}

/// White-box tests for the `%AsyncFromSyncIteratorPrototype%` native methods
/// (`next`/`return`/`throw`), constructed directly via
/// `make_async_from_sync_iterator` and invoked as the prototype natives — NOT
/// driven through bytecode or `for await`. These pin the ECMA-262 27.1.5.2 /
/// 27.5.1.1.1 behaviour the for-await path relies on but the end-to-end
/// (yield* / for-await) tests exercise only indirectly:
///   * `.return(42)` with no underlying `return` → fulfilled `{value: 42,
///     done: true}` (suppliedValue carried verbatim, not forced to undefined).
///   * `.throw(input)` with no underlying `throw` → close the sync iterator by
///     calling its `return()`, then reject with a FRESH TypeError ≠ input.
///   * `.next()` whose sync call is abrupt → a REJECTED Promise (never a
///     synchronous throw escaping the native).
#[cfg(test)]
mod async_from_sync_native_tests {
    use super::*;
    use js_runtime::object::{Attribute, JsObject, ObjectData, PromiseState};

    /// Build a native function Value bound to native-table index `id`. Mirrors
    /// `builtins::native_fn` (private): the test registers its own `NativeFn`
    /// impls by pushing onto `interp.natives` and referencing that index here.
    fn native_fn_at(name: &str, id: u16) -> Value {
        let mut f = JsFunction::new(name, 0, 0);
        f.native = Some(id);
        Value::function(f)
    }

    /// Push a test `NativeFn` onto the interpreter's native table and return
    /// `(index, function-value)` bound to it. The table is grown once during
    /// setup and never mutated during a subsequent `call_value`, so the
    /// dispatch borrow (`self.natives[nid]`) taken fresh per call stays valid.
    fn add_native(interp: &mut Interpreter, name: &str, native: Box<dyn NativeFn>) -> Value {
        let id = interp.natives.len() as u16;
        interp.natives.push(native);
        native_fn_at(name, id)
    }

    /// The realm's `%AsyncFromSyncIteratorPrototype%` (installed by the
    /// interpreter bootstrap) as a Value — the `[[Prototype]]` for the wrapper
    /// built by `make_async_from_sync_iterator`.
    fn afs_proto(interp: &Interpreter) -> Value {
        let proto = interp
            .ctx
            .realm
            .borrow()
            .async_from_sync_proto
            .clone()
            .expect("bootstrap installed %AsyncFromSyncIteratorPrototype%");
        Value::object(proto)
    }

    /// Build an `%AsyncFromSyncIterator%` wrapper around a sync iterator object
    /// (methods installed by the caller) — the white-box entry point that
    /// for-await `GetAsyncIterator` produces for a sync iterable. The wrapper
    /// captures `next_method` from the iterator's `next` property, mirroring
    /// GetAsyncIterator (the spec captures it once at iterator creation and the
    /// prototype `next` calls THAT, not a fresh Get).
    fn make_wrapper(interp: &Interpreter, sync_iter: &JsObject) -> Value {
        let next_method = sync_iter
            .borrow()
            .properties
            .get("next")
            .and_then(|d| match d {
                PropertyDescriptor::Data { value, .. } => Some(value.clone()),
                _ => None,
            })
            .unwrap_or_else(Value::undefined);
        let record = IteratorRecord {
            iterator: Value::object(sync_iter.clone()),
            next_method,
            done: false,
            async_from_sync: false,
        };
        crate::builtins::make_async_from_sync_iterator(afs_proto(interp), record)
    }

    /// Install `method` as a data property `name` on `obj`.
    fn install_method(obj: &JsObject, name: &str, method: Value) {
        obj.borrow_mut().properties.insert(
            name.to_string(),
            PropertyDescriptor::Data {
                value: method,
                attr: Attribute {
                    writable: true,
                    enumerable: true,
                    configurable: true,
                },
            },
        );
    }

    /// Read a data field off an iter-result object.
    fn iter_field(obj: &Value, name: &str) -> Value {
        let ValueData::Object(o) = obj.data() else {
            panic!("iter result is not an object");
        };
        match o.borrow().properties.get(name) {
            Some(PropertyDescriptor::Data { value, .. }) => value.clone(),
            _ => panic!("iter result missing field {name}"),
        }
    }

    /// Assert `promise` settled synchronously and return its (cloned) state.
    fn settled(promise: &Value) -> PromiseState {
        let o = match promise.data() {
            ValueData::Object(o) => o.clone(),
            _ => panic!("expected a Promise object, got {:?}", promise.data()),
        };
        let state = o
            .borrow()
            .promise_slot()
            .as_ref()
            .expect("value carries a Promise slot")
            .state
            .clone();
        assert!(
            !matches!(state, PromiseState::Pending),
            "the native must settle its returned Promise synchronously"
        );
        state
    }

    /// ECMA-262 27.1.5.2.2 step 8: a sync iterator with no `return` makes
    /// `%AsyncFromSyncIteratorPrototype%.return(42)` resolve to a Promise
    /// fulfilled with `{value: 42, done: true}`. The wrapper's `return` IS the
    /// new prototype native, and the supplied value is carried verbatim (not
    /// forced to `undefined`).
    #[test]
    fn return_with_no_underlying_return_fulfills_value_42_done_true() {
        let mut interp = Interpreter::fresh();
        // Sync iterator with no `return` at all.
        let sync_iter = ObjectData::new_handle();
        let wrapper = make_wrapper(&interp, &sync_iter);

        let result = crate::builtins::async_from_sync_return(
            &mut interp,
            &[],
            &wrapper,
            vec![Value::integer(42)],
        );
        let promise = match result {
            Ok(NativeResult::Value(v)) => v,
            Ok(_) => panic!("return() returned an unexpected NativeResult variant"),
            Err(e) => panic!("return() returned an error: {e:?}"),
        };
        match settled(&promise) {
            PromiseState::Fulfilled(value) => {
                assert!(
                    value.is_object(),
                    "fulfilled value is an iter-result object"
                );
                assert!(
                    matches!(iter_field(&value, "done").data(), ValueData::Boolean(true)),
                    "done === true"
                );
                assert!(
                    matches!(iter_field(&value, "value").data(), ValueData::Integer(i) if *i == 42),
                    "value === 42 (suppliedValue carried verbatim)"
                );
            }
            other => panic!("expected Fulfilled, got {other:?}"),
        }
    }

    /// A native `return()` that records it was called and returns a valid
    /// iter-result object so `IteratorClose`'s result validation passes.
    struct RecordingReturn {
        called: Rc<RefCell<bool>>,
    }
    impl NativeFn for RecordingReturn {
        fn call(
            &self,
            _interp: &mut Interpreter,
            _modules: &BytecodeGraph<'_>,
            _this: Value,
            _f: &JsFunction,
            _args: Vec<Value>,
            _is_construct: bool,
            _new_target: Option<Value>,
        ) -> Result<NativeResult, InterpError> {
            *self.called.borrow_mut() = true;
            Ok(NativeResult::Value(iter_result(Value::undefined(), true)))
        }
    }

    /// ECMA-262 27.1.5.2.3 step 8: a sync iterator with no `throw` makes
    /// `%AsyncFromSyncIteratorPrototype%.throw(input)` (1) close the sync
    /// iterator via its `return()` (observed here), then (2) reject with a FRESH
    /// TypeError — the input value is deliberately NOT the rejection.
    #[test]
    fn throw_with_no_underlying_throw_closes_then_rejects_fresh_typeerror() {
        let mut interp = Interpreter::fresh();
        let return_called = Rc::new(RefCell::new(false));
        let return_fn = add_native(
            &mut interp,
            "return",
            Box::new(RecordingReturn {
                called: return_called.clone(),
            }),
        );
        // Sync iterator: has `return`, NO `throw`.
        let sync_iter = ObjectData::new_handle();
        install_method(&sync_iter, "return", return_fn);
        let wrapper = make_wrapper(&interp, &sync_iter);

        let result = crate::builtins::async_from_sync_throw(
            &mut interp,
            &[],
            &wrapper,
            vec![Value::string("boom")],
        );
        let promise = match result {
            Ok(NativeResult::Value(v)) => v,
            Ok(_) => panic!("throw() returned an unexpected NativeResult variant"),
            Err(e) => panic!("throw() returned an error: {e:?}"),
        };
        // (1) The close path invoked the underlying `return()`.
        assert!(
            *return_called.borrow(),
            "missing `throw` must close the sync iterator by calling its `return()`"
        );
        // (2) Rejected with a fresh TypeError that is NOT the input value.
        match settled(&promise) {
            PromiseState::Rejected(reason) => {
                assert!(
                    !matches!(reason.data(), ValueData::String(s) if s.as_str() == "boom"),
                    "rejection must be a fresh TypeError, not the input value"
                );
                assert!(
                    matches!(reason.data(), ValueData::Object(_)),
                    "rejection reason is a TypeError object"
                );
            }
            other => panic!("expected Rejected, got {other:?}"),
        }
    }

    /// A native `next()` that is abrupt — models a sync iterator whose `next()`
    /// call throws.
    struct ThrowingNext {
        err: Value,
    }
    impl NativeFn for ThrowingNext {
        fn call(
            &self,
            _interp: &mut Interpreter,
            _modules: &BytecodeGraph<'_>,
            _this: Value,
            _f: &JsFunction,
            _args: Vec<Value>,
            _is_construct: bool,
            _new_target: Option<Value>,
        ) -> Result<NativeResult, InterpError> {
            Err(InterpError::Throw(self.err.clone()))
        }
    }

    /// ECMA-262 27.5.1.1.1 IfAbruptRejectPromise: an abrupt `next()` call MUST
    /// surface as a REJECTED Promise — never a synchronous throw escaping the
    /// native. The thrown value is carried verbatim as the rejection reason.
    #[test]
    fn next_sync_abrupt_surfaces_as_rejected_promise_not_throw() {
        let mut interp = Interpreter::fresh();
        let sentinel = Value::string("next-ka-boom");
        let next_fn = add_native(
            &mut interp,
            "next",
            Box::new(ThrowingNext {
                err: sentinel.clone(),
            }),
        );
        let sync_iter = ObjectData::new_handle();
        install_method(&sync_iter, "next", next_fn);
        let wrapper = make_wrapper(&interp, &sync_iter);

        // The KEY assertion: the abrupt becomes a rejected Promise, not an
        // `Err(InterpError::Throw(_))` escaping the native.
        let result = crate::builtins::async_from_sync_next(&mut interp, &[], &wrapper, vec![]);
        let promise = match result {
            Ok(NativeResult::Value(v)) => v,
            Ok(_) => panic!("next() returned an unexpected NativeResult variant"),
            Err(e) => panic!(
                "next() abrupt must return Ok(rejected-promise), not escape synchronously; got error: {e:?}"
            ),
        };
        match settled(&promise) {
            PromiseState::Rejected(reason) => {
                assert!(
                    matches!(reason.data(), ValueData::String(s) if s.as_str() == "next-ka-boom"),
                    "rejection carries the original thrown value verbatim"
                );
            }
            other => panic!("expected Rejected, got {other:?}"),
        }
    }
}
