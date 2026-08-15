//! The dispatch loop.
//!
//! [`Interpreter::run_module`] pushes a frame for `<main>` and dispatches
//! instructions until a `Return` unwinds to the top. Function calls push new
//! frames; `Return` pops them and pushes the return value onto the caller's
//! operand stack — so the whole call tree runs inside one flat loop, no Rust
//! recursion.

use crate::frame::CallFrame;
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

/// A continuation suspended on a pending Promise inside an async generator.
/// Only the generator is retained — the await-site lives in
/// `GeneratorState::async_state.await_site` and the request promise is owned by
/// `async_state.active_request`, so the continuation needs nothing else.
struct AsyncGeneratorAwaitContinuation {
    generator: Gc<GeneratorState>,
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

struct GenNext;
struct GenReturn;
struct GenThrow;

fn generator_receiver(
    this: &Value,
    function: &JsFunction,
) -> Result<Gc<GeneratorState>, InterpError> {
    function
        .bound_generator
        .clone()
        .or_else(|| this.as_generator().cloned())
        .ok_or_else(|| {
            InterpError::Throw(type_error(
                "Generator.prototype method called on incompatible receiver",
            ))
        })
}

/// Begin a consumer request on an async generator. Returns `true` when the
/// caller must start the generator immediately (it was idle), `false` when the
/// request was queued behind the active one (the queue drains when the active
/// request settles — AsyncGeneratorResumeNext).
fn begin_async_generator_request(
    generator: &Gc<GeneratorState>,
    kind: GeneratorResumeKind,
    value: Value,
    promise: js_runtime::object::JsObject,
) -> bool {
    let mut state = generator.borrow_mut();
    if let Some(async_state) = &mut state.async_state {
        if async_state.active_request.is_some() {
            async_state
                .queue
                .push_back(js_runtime::value::AsyncGeneratorRequest {
                    kind,
                    value,
                    promise,
                });
            return false;
        }
        async_state.active_request = Some(js_runtime::value::AsyncGeneratorRequest {
            kind,
            value,
            promise,
        });
        true
    } else {
        state.async_state = Some(js_runtime::value::AsyncGeneratorState {
            active_request: Some(js_runtime::value::AsyncGeneratorRequest {
                kind,
                value,
                promise,
            }),
            queue: VecDeque::new(),
            await_site: None,
        });
        true
    }
}

impl NativeFn for GenThrow {
    fn call(
        &self,
        interp: &mut Interpreter,
        _modules: &BytecodeGraph<'_>,
        this: Value,
        f: &JsFunction,
        args: Vec<Value>,
        _is_construct: bool,
        _new_target: Option<Value>,
    ) -> Result<NativeResult, InterpError> {
        let gen = generator_receiver(&this, f)?;
        let value = args.into_iter().next().unwrap_or_else(Value::undefined);
        let (is_async, done, started) = {
            let state = gen.borrow();
            (state.is_async, state.done, state.started)
        };
        if done || !started {
            gen.borrow_mut().done = true;
            if is_async {
                return Ok(NativeResult::Value(crate::builtins::promise_rejected(
                    interp, value,
                )));
            }
            return Err(InterpError::Throw(value));
        }
        if is_async {
            let promise = crate::builtins::promise_pending(interp);
            if !begin_async_generator_request(
                &gen,
                GeneratorResumeKind::Throw,
                value.clone(),
                promise.clone(),
            ) {
                return Ok(NativeResult::Value(Value::object(promise)));
            }
            Ok(NativeResult::ResumeAsyncGenerator(
                gen,
                GeneratorResumeKind::Throw,
                value,
                promise,
            ))
        } else {
            Ok(NativeResult::ResumeGenerator(
                gen,
                GeneratorResumeKind::Throw,
                value,
            ))
        }
    }
}

impl NativeFn for GenNext {
    fn call(
        &self,
        interp: &mut Interpreter,
        modules: &BytecodeGraph<'_>,
        this: Value,
        f: &JsFunction,
        args: Vec<Value>,
        _is_construct: bool,
        _new_target: Option<Value>,
    ) -> Result<NativeResult, InterpError> {
        let gen = generator_receiver(&this, f)?;
        let arg = args.into_iter().next().unwrap_or_else(Value::undefined);
        if gen.borrow().is_async {
            if gen.borrow().done {
                let promise = crate::builtins::promise_resolved(
                    interp,
                    modules,
                    iter_result(Value::undefined(), true),
                )?;
                return Ok(NativeResult::Value(promise));
            }
            let promise = crate::builtins::promise_pending(interp);
            if !begin_async_generator_request(
                &gen,
                GeneratorResumeKind::Next,
                arg.clone(),
                promise.clone(),
            ) {
                return Ok(NativeResult::Value(Value::object(promise)));
            }
            Ok(NativeResult::ResumeAsyncGenerator(
                gen,
                GeneratorResumeKind::Next,
                arg,
                promise,
            ))
        } else {
            Ok(NativeResult::ResumeGenerator(
                gen,
                GeneratorResumeKind::Next,
                arg,
            ))
        }
    }
}

impl NativeFn for GenReturn {
    fn call(
        &self,
        interp: &mut Interpreter,
        modules: &BytecodeGraph<'_>,
        this: Value,
        f: &JsFunction,
        args: Vec<Value>,
        _is_construct: bool,
        _new_target: Option<Value>,
    ) -> Result<NativeResult, InterpError> {
        let gen = generator_receiver(&this, f)?;
        let value = args.into_iter().next().unwrap_or_else(Value::undefined);
        let (is_async, done, started) = {
            let state = gen.borrow();
            (state.is_async, state.done, state.started)
        };
        if done || !started {
            gen.borrow_mut().done = true;
            let result = iter_result(value, true);
            if is_async {
                return Ok(NativeResult::Value(crate::builtins::promise_resolved(
                    interp, modules, result,
                )?));
            }
            return Ok(NativeResult::Value(result));
        }
        if is_async {
            let promise = crate::builtins::promise_pending(interp);
            if !begin_async_generator_request(
                &gen,
                GeneratorResumeKind::Return,
                value.clone(),
                promise.clone(),
            ) {
                return Ok(NativeResult::Value(Value::object(promise)));
            }
            Ok(NativeResult::ResumeAsyncGenerator(
                gen,
                GeneratorResumeKind::Return,
                value,
                promise,
            ))
        } else {
            Ok(NativeResult::ResumeGenerator(
                gen,
                GeneratorResumeKind::Return,
                value,
            ))
        }
    }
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
    ctx: RealmContext,
    /// The stable realm identity this interpreter executes under, cached from
    /// `ctx.realm` at construction (it is immutable for the realm's lifetime).
    /// The per-realm tagged-template cache keys on it — reading the cached copy
    /// avoids a `RefCell` borrow of the realm on every `GetTemplateObject`.
    realm_id: js_runtime::code::RealmId,
    frames: Vec<CallFrame>,
    /// Registered native (Rust) builtins, indexed by `JsFunction.native`.
    natives: Vec<Box<dyn NativeFn>>,
    /// Instructions executed so far. Bounded by `max_steps` so a runaway loop
    /// (a VM bug or an infinite-loop test) terminates as `Internal` instead of
    /// hanging the conformance runner.
    steps: u64,
    max_steps: u64,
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
    suspended_async: HashMap<u64, AsyncContinuation>,
    suspended_async_generators: HashMap<u64, AsyncGeneratorAwaitContinuation>,
    next_async_continuation: u64,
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
/// Maximum nested call depth. JS recursion drives Rust recursion through
/// `step → invoke → call_value → step`, so this bounds the native stack and
/// prevents a stack-overflow abort on deep (or runaway) recursion.
const MAX_FRAMES: usize = 2000;

impl Interpreter {
    pub fn new(
        ctx: RealmContext,
        persistent: Rc<RefCell<crate::persistent::PersistentVmState>>,
    ) -> Interpreter {
        // Cache the realm id once: it is immutable for the realm's lifetime, so
        // the per-realm template-cache key can read `self.realm_id` without
        // borrowing the (shared, sometimes mutably borrowed) realm.
        let realm_id = ctx.realm.borrow().realm_id;
        persistent.borrow_mut().register_realm(ctx.clone());
        let interp = Interpreter {
            ctx,
            realm_id,
            frames: Vec::new(),
            natives: default_natives(),
            steps: 0,
            max_steps: DEFAULT_MAX_STEPS,
            error_trace: Vec::new(),
            jobs: VecDeque::new(),
            suspended_modules: HashMap::new(),
            dynamic_imports: None,
            script_dynamic_imports: None,
            dynamic_import_requests: VecDeque::new(),
            deferred_modules: None,
            module_instances: None,
            suspended_async: HashMap::new(),
            suspended_async_generators: HashMap::new(),
            next_async_continuation: 1,
            dispatch_depth: 0,
            persistent,
            evaluation_status: None,
            host_roots: Vec::new(),
            host_cell_roots: Vec::new(),
        };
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
                // `%ThrowTypeError%` is minted exactly once per realm and shared
                // by every unmapped arguments object's `callee` accessor
                // (§10.4.4.6). `interp.ctx.realm` is the same Rc shared by all
                // interpreters on this realm, so the singleton survives across
                // executes.
                realm.throw_type_error = Some(crate::builtins::make_throw_type_error());
                // install_test262_harness surfaces `assert`/`Test262Error`/`$DONE`
                // and the host `$262` object (with `.AbstractModuleSource`), so
                // Engine.run paths (not just the test262 runner) can exercise
                // `instanceof $262.AbstractModuleSource`.
                crate::builtins::install_test262_harness(&mut realm);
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
                crate::builtins::wire_intrinsic_namespace_prototypes(&mut realm);
                crate::builtins::wire_regexp_constructor(&mut realm);
                crate::builtins::wire_date_constructor(&mut realm);
                crate::builtins::wire_weak_ref_constructor(&mut realm);
                crate::builtins::wire_finalization_registry_constructor(&mut realm);
                // Wire Function last among constructor families created so
                // far: its graph walk assigns `%FunctionPrototype%` to every
                // native method installed by those family-specific steps.
                crate::builtins::wire_function_constructor(&mut realm);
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
                    prototype.is_exotic_array = true;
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
                crate::builtins::install_array_prototype_methods(&array_proto);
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

    /// Resolve a non-null `CodeId` to its bytecode. The store never forgets a
    /// registered id, so a miss is an engine-internal bug — reported as an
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

    /// Register an `Atomics.waitAsync` waiter under `(buffer_ptr, byte_index)`.
    /// `Atomics.notify` later wakes it. The key uses the backing-store
    /// allocation pointer so views over the same buffer wake one another.
    pub(crate) fn atomics_register_waiter(&self, key: (usize, usize), promise: Value) {
        self.persistent
            .borrow_mut()
            .atomics_waiters
            .entry(key)
            .or_default()
            .push(promise);
    }

    /// Remove and return every `Atomics.waitAsync` waiter parked at `key` so
    /// `Atomics.notify` can fulfill them to "ok".
    pub(crate) fn atomics_take_waiters(&self, key: (usize, usize)) -> Vec<Value> {
        self.persistent
            .borrow_mut()
            .atomics_waiters
            .remove(&key)
            .unwrap_or_default()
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
                object.borrow_mut().explicit_null_prototype = true;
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
            locals,
            has_tla,
            requested_deps,
            evaluation_deps,
        });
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
        !self.jobs.is_empty()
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

    /// ToObject within the current realm: boxes primitives with the realm's
    /// matching wrapper prototype (`%NumberPrototype%` / `%BooleanPrototype%` /
    /// `%SymbolPrototype%` / `%BigIntPrototype%` / `%StringPrototype%`) so the
    /// wrapper's `[[Prototype]]` resolves through the real prototype chain.
    /// Mirrors the free [`builtins::to_object`] but supplies the realm
    /// automatically (the free helper takes `&Realm`).
    pub fn to_object(&self, value: &Value) -> Result<Value, InterpError> {
        let realm = self.ctx.realm.borrow();
        crate::builtins::to_object(value, &realm)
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

    pub fn resolve_host_promise(
        &mut self,
        modules: &BytecodeGraph<'_>,
        promise: js_runtime::object::JsObject,
        value: Value,
    ) -> Result<(), InterpError> {
        crate::builtins::resolve_promise(self, modules, promise, value)
    }

    pub fn resolve_host_promise_report(
        &mut self,
        modules: &BytecodeGraph<'_>,
        module_index: usize,
        promise: js_runtime::object::JsObject,
        value: Value,
    ) -> Result<(), RuntimeError> {
        self.resolve_host_promise(modules, promise, value)
            .map_err(|error| self.runtime_error(modules, module_index, error))
    }

    pub fn reject_host_promise(&mut self, promise: js_runtime::object::JsObject, reason: Value) {
        crate::builtins::reject_promise(self, promise, reason);
    }

    /// Instantiate a top-level function declaration against an already-created
    /// module environment. This is used during module linking, before any body
    /// evaluation, as required by ModuleDeclarationInstantiation.
    pub fn instantiate_module_function(
        &self,
        module: &BytecodeModule,
        module_index: usize,
        function_id: u32,
        locals: &[js_runtime::value::Cell],
        code_id: js_runtime::code::CodeId,
        module_instance: Option<js_runtime::code::ModuleInstanceId>,
    ) -> Result<Value, String> {
        let _ = module_index; // addressing-only; identity is `module_instance`
        let function = func_ref(module, function_id as usize);
        let mut upvalues = Vec::with_capacity(function.upvalues.len());
        for spec in &function.upvalues {
            if !spec.is_local {
                return Err(format!(
                    "top-level function {} has a non-local upvalue",
                    function.name
                ));
            }
            let cell = locals.get(spec.index as usize).cloned().ok_or_else(|| {
                format!(
                    "top-level function {} captures missing slot {}",
                    function.name, spec.index
                )
            })?;
            upvalues.push(cell);
        }
        let mut value = JsFunction::new_with_length(
            function.name.clone(),
            function_id,
            function.param_count,
            function.function_length,
        );
        value.object.borrow_mut().function_realm = Some(self.realm_id);
        value.module_instance = module_instance;
        value.code = code_id;
        value.upvalues = upvalues;
        value.is_generator = function.is_generator;
        value.generator_default_proto = if function.is_generator {
            if function.is_async {
                self.ctx.realm.borrow().async_generator_proto.clone()
            } else {
                self.ctx.realm.borrow().generator_proto.clone()
            }
        } else {
            None
        };
        value.is_constructor = function.is_class_constructor
            || (!function.is_arrow
                && !function.is_async
                && !function.is_generator
                && !function.is_method);
        value.object.borrow_mut().proto = if function.is_generator {
            if function.is_async {
                self.async_generator_function_prototype()
            } else {
                self.generator_function_prototype()
            }
        } else if function.is_async {
            self.async_function_prototype()
        } else {
            self.function_prototype()
        };
        if !value.is_constructor && !function.is_generator {
            value
                .object
                .borrow_mut()
                .remove_string_property("prototype");
        } else if let Some(PropertyDescriptor::Data {
            value: prototype, ..
        }) = value.object.borrow().properties.get("prototype").cloned()
        {
            if let Some(prototype) = obj_as_object(&prototype) {
                prototype.borrow_mut().proto = if function.is_generator {
                    if function.is_async {
                        self.async_generator_prototype()
                    } else {
                        self.generator_prototype()
                    }
                } else {
                    self.object_prototype()
                };
                if !function.is_generator {
                    prototype.borrow_mut().insert_string_property(
                        "constructor".into(),
                        PropertyDescriptor::Data {
                            value: Value::function(value.clone()),
                            attr: js_runtime::object::Attribute {
                                writable: true,
                                enumerable: false,
                                configurable: true,
                            },
                        },
                    );
                }
            }
        }
        if !function.is_strict
            && !function.is_arrow
            && !function.is_generator
            && !function.is_async
            && !function.is_method
        {
            value.object.borrow_mut().insert_string_property(
                "caller".into(),
                PropertyDescriptor::Data {
                    value: Value::undefined(),
                    attr: js_runtime::object::Attribute::read_only(),
                },
            );
        }
        Ok(Value::function(value))
    }

    /// ECMA-262 GlobalDeclarationInstantiation for a classic Script: install
    /// the Script's top-level declarations into the realm's
    /// GlobalEnvironmentRecord before the body runs. Module and direct-eval
    /// bodies never call this — their top-level bindings are local-scoped.
    ///
    /// Object sub-record (global object): `var` names → configurable/writable/
    /// enumerable `undefined` properties when absent; function declarations →
    /// pre-instantiated and defined (overwriting any var placeholder), so a
    /// forward reference resolves to the function value (hoisting). Declarative
    /// sub-record (`global_lexical`): each `let`/`const`/`class` → a TDZ cell
    /// (mutable for `let`/`class`, immutable for `const`/`using`), finalized by
    /// `InitGlobalLexical` at the declaration site.
    ///
    /// Conflict checks surface `SyntaxError`: a lexical name redeclares an
    /// existing lexical; a var/function name collides with an existing lexical;
    /// a function name collides with a non-configurable global property.
    pub fn global_declaration_instantiation(
        &mut self,
        module: &BytecodeModule,
        code_id: js_runtime::code::CodeId,
        deletable: bool,
    ) -> Result<(), InterpError> {
        let decls = &module.global_declarations;
        if decls.var_names.is_empty() && decls.functions.is_empty() && decls.lexical.is_empty() {
            return Ok(());
        }
        let syntax_error = |message: String| {
            InterpError::Throw(crate::builtins::error_ctor(
                &Value::undefined(),
                &[Value::string(message)],
                "SyntaxError",
            ))
        };

        // 1. Declaration conflicts against both halves of the existing Global
        //    Environment Record. A lexical name conflicts with an earlier
        //    global var/function declaration (`HasVarDeclaration`) and with a
        //    non-configurable own property (`HasRestrictedGlobalProperty`), in
        //    addition to the Declarative sub-record checks shared by var and
        //    function declarations.
        {
            let realm = self.ctx.realm.borrow();
            let lex = realm.global_lexical.borrow();
            let var_names = realm.global_var_names.borrow();
            for (name, _) in &decls.lexical {
                let restricted = realm
                    .global_object
                    .borrow()
                    .properties
                    .get(name)
                    .is_some_and(|descriptor| match descriptor {
                        PropertyDescriptor::Data { attr, .. }
                        | PropertyDescriptor::Accessor { attr, .. } => !attr.configurable,
                    });
                if lex.contains(name) || var_names.contains(name) || restricted {
                    return Err(syntax_error(format!(
                        "Identifier '{name}' has already been declared"
                    )));
                }
            }
            for name in &decls.var_names {
                if lex.contains(name) {
                    return Err(syntax_error(format!(
                        "Identifier '{name}' has already been declared"
                    )));
                }
            }
            for (name, _) in &decls.functions {
                if lex.contains(name) {
                    return Err(syntax_error(format!(
                        "Identifier '{name}' has already been declared"
                    )));
                }
            }
        }

        // 2. CanDeclareGlobalFunction (ECMA-262 19.2.1.2): a function
        //    declaration may take a name only if no existing own property
        //    blocks it. An existing property blocks it UNLESS it is
        //    configurable, OR a writable+enumerable data property. NaN/
        //    Infinity/undefined are non-configurable AND non-enumerable → block
        //    (`function NaN(){}` throws TypeError), reported as TypeError.
        let global_handle = self.ctx.realm.borrow().global_object.clone();
        for (name, _) in &decls.functions {
            let can_declare = {
                let data = global_handle.borrow();
                match data.properties.get(name) {
                    None => !data.non_extensible,
                    Some(PropertyDescriptor::Data { attr, .. }) => {
                        attr.configurable || (attr.writable && attr.enumerable)
                    }
                    Some(PropertyDescriptor::Accessor { attr, .. }) => attr.configurable,
                }
            };
            if !can_declare {
                return Err(InterpError::Throw(crate::builtins::error_ctor(
                    &Value::undefined(),
                    &[Value::string(format!(
                        "Identifier '{name}' has already been declared"
                    ))],
                    "TypeError",
                )));
            }
        }

        // 3. CanDeclareGlobalVar: an existing own property is always a valid
        // var binding target; otherwise the Object Record must be extensible.
        // Perform every check before creating lexical/function/var bindings so
        // a rejected declaration instantiation leaves the global environment
        // unchanged.
        for name in &decls.var_names {
            let can_declare = {
                let data = global_handle.borrow();
                data.properties.contains_key(name) || !data.non_extensible
            };
            if !can_declare {
                return Err(InterpError::Throw(crate::builtins::error_ctor(
                    &Value::undefined(),
                    &[Value::string(format!(
                        "Cannot declare global variable '{name}'"
                    ))],
                    "TypeError",
                )));
            }
        }

        // 4. Install Declarative sub-record TDZ cells.
        {
            let realm = self.ctx.realm.borrow();
            let mut lex = realm.global_lexical.borrow_mut();
            for (name, kind) in &decls.lexical {
                let mutable = matches!(*kind, js_bytecode::local::BindingKind::Let);
                lex.insert(
                    name.clone(),
                    js_runtime::value::Cell::uninitialized(mutable),
                );
            }
        }

        // 5. Pre-instantiate top-level functions and define them on the global
        //    object (CreateGlobalFunctionBinding: configurable+writable+
        //    enumerable; overwrites any var placeholder from step 5/earlier).
        let locals = build_locals(&module.main, &[]);
        for (name, fid) in &decls.functions {
            let value = self
                .instantiate_module_function(module, 0, *fid, &locals, code_id, None)
                .map_err(|message| {
                    InterpError::Throw(crate::builtins::error_ctor(
                        &Value::undefined(),
                        &[Value::string(message)],
                        "Error",
                    ))
                })?;
            // CreateGlobalFunctionBinding (ECMA-262 9.1.1.2): if the existing
            // own property is absent OR configurable, define with the full
            // descriptor whose `configurable` is `D` (= `deletable`). Otherwise
            // the existing property is non-configurable — CanDeclareGlobalFunction
            // (step 2 above) already guaranteed it is a writable+enumerable data
            // property — so the spec's descriptor OMITS [[Configurable]], leaving
            // the existing `configurable:false` in place. Forcing
            // `configurable:deletable` here would, for a global eval
            // (`deletable=true`), trip `define_own_property`'s
            // non-configurable→configurable rejection and silently drop the
            // function binding.
            let existing_configurable =
                global_handle
                    .borrow()
                    .properties
                    .get(name)
                    .map(|d| match d {
                        PropertyDescriptor::Data { attr, .. }
                        | PropertyDescriptor::Accessor { attr, .. } => attr.configurable,
                    });
            let preserve_non_configurable = matches!(existing_configurable, Some(false));
            define_own_property(
                &global_handle,
                &Value::string(name.as_str()),
                PropertyDescriptor::Data {
                    value,
                    // `configurable` is the `D` (deletable) argument — `false`
                    // for a Script declaration (non-deletable global function,
                    // `delete f` → false), `true` for a global-eval declaration
                    // (deletable). Preserved as `false` when an existing
                    // non-configurable writable+enumerable property is being
                    // rebound (see above). writable+enumerable are always true.
                    attr: js_runtime::object::Attribute {
                        writable: true,
                        enumerable: true,
                        configurable: if preserve_non_configurable {
                            false
                        } else {
                            deletable
                        },
                    },
                },
            );
            // Only Script declarations become persistent
            // `[[VarDeclaredNames]]`. Non-strict global eval creates deletable
            // object bindings and intentionally does not make a later Script
            // lexical declaration conflict with them.
            if !deletable {
                self.ctx
                    .realm
                    .borrow()
                    .global_var_names
                    .borrow_mut()
                    .insert(name.clone());
            }
        }

        // 6. CreateGlobalVarBinding: a `var` name becomes an undefined
        //    configurable+writable+enumerable property ONLY when no own data
        //    property exists yet (never overwrites an existing binding).
        for name in &decls.var_names {
            let exists = global_handle.borrow().properties.contains_key(name);
            if !exists {
                define_own_property(
                    &global_handle,
                    &Value::string(name.as_str()),
                    PropertyDescriptor::Data {
                        value: Value::undefined(),
                        // CreateGlobalVarBinding: `configurable` is the `D`
                        // (deletable) argument — false for Script (non-deletable
                        // `var`), true for global eval.
                        attr: js_runtime::object::Attribute {
                            writable: true,
                            enumerable: true,
                            configurable: deletable,
                        },
                    },
                );
            }
            if !deletable {
                self.ctx
                    .realm
                    .borrow()
                    .global_var_names
                    .borrow_mut()
                    .insert(name.clone());
            }
        }
        Ok(())
    }

    /// Record Test262's `$DONE` signal. When `error` is `Some`, `$DONE` was
    /// invoked with a failure value; that value is retained so the host runner
    /// can classify the test as failed even though the throw is swallowed by
    /// the surrounding Promise reaction. First error wins.
    pub(crate) fn mark_test262_done(&mut self, error: Option<Value>) {
        let mut realm = self.ctx.realm.borrow_mut();
        realm.test262_done_called = true;
        if realm.test262_done_error.is_none() {
            realm.test262_done_error = error;
        }
    }

    /// Execute a compiled module's top-level function.
    pub fn run_module(&mut self, module: Rc<BytecodeModule>) -> Result<Value, InterpError> {
        let code_id = self
            .persistent
            .borrow_mut()
            .register_code(module.clone())
            .map_err(|_| InterpError::Internal("code store id space exhausted".into()))?;
        // GlobalDeclarationInstantiation for a classic Script: install var/
        // function/lexical declarations before the body runs. Module bodies
        // keep their top-level bindings module-scoped and skip this.
        if !module.is_module {
            self.global_declaration_instantiation(&module, code_id, false)?;
        }
        let modules = [&*module];
        let locals = build_locals(&module.main, &[]);
        self.run_module_in_graph(&modules, 0, locals, code_id)
    }

    /// Run bytecode that is ALREADY registered under `code_id`. The module is
    /// resolved from the `PersistentVmState` code store — the SINGLE source of
    /// bytecode identity — so a caller CANNOT submit two competing identities
    /// (a `module` argument AND a `code_id` that disagree, where GDI/locals use
    /// one and frame resolution uses the other). Two interpreters (e.g. two
    /// realms sharing one `PersistentVmState`) can therefore execute the SAME
    /// `CodeId` and differ ONLY by realm, which is what makes the per-realm
    /// tagged-template cache isolatable.
    ///
    /// An unregistered `code_id` returns `InterpError::Internal` rather than
    /// running against stale or wrong bytecode: a well-formed execution never
    /// hands out an id without registering it, so a store miss is an invariant
    /// violation (surfaced as a test failure, not silent misexecution or an
    /// out-of-bounds risk). Does everything `run_module` does
    /// (GlobalDeclarationInstantiation for classic Scripts, local-cell setup)
    /// except registering a new id.
    pub fn run_registered_code(
        &mut self,
        code_id: js_runtime::code::CodeId,
    ) -> Result<Value, InterpError> {
        // Resolve the ONE module for this id from the store. The returned Rc is
        // a cloned handle, so the `PersistentVmState` borrow is released at the
        // end of this statement — GDI/run below hold no borrow across a RefCell
        // boundary into dispatch.
        let module = self
            .persistent
            .borrow()
            .resolve_code(code_id)
            .ok_or_else(|| {
                InterpError::Internal(format!(
                    "run_registered_code: code id is not registered in the code store"
                ))
            })?;
        if !module.is_module {
            self.global_declaration_instantiation(&module, code_id, false)?;
        }
        let modules = [&*module];
        let locals = build_locals(&module.main, &[]);
        self.run_module_in_graph(&modules, 0, locals, code_id)
    }

    /// Execute one top-level module using pre-instantiated environment cells.
    /// Functions created during execution retain `module_index`, so imports can
    /// call bytecode defined in another module from the same graph.
    pub fn run_module_in_graph(
        &mut self,
        modules: &BytecodeGraph<'_>,
        module_index: usize,
        locals: Vec<js_runtime::value::Cell>,
        code_id: js_runtime::code::CodeId,
    ) -> Result<Value, InterpError> {
        let Some(module) = modules.get(module_index).copied() else {
            return Err(InterpError::Internal(format!(
                "module index {module_index} is outside the bytecode graph"
            )));
        };
        if locals.len() != module.main.locals.slot_count() as usize {
            return Err(InterpError::Internal(format!(
                "module environment has {} cells, expected {}",
                locals.len(),
                module.main.locals.slot_count()
            )));
        }
        if let Err(errors) = js_bytecode::verify_module(module) {
            let detail = errors
                .iter()
                .take(3)
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("; ");
            return Err(InterpError::Internal(format!("invalid bytecode: {detail}")));
        }
        let mut outcome = self.start_module_in_graph(modules, module_index, locals, code_id)?;
        loop {
            match outcome {
                ModuleExecution::Completed(value) => {
                    // Drive any promise jobs (including async-generator
                    // `yield*` continuations suspended on pending promises) to
                    // completion. A top-level script that starts an async chain
                    // must not leave it stranded: run jobs until none remain. A
                    // suspended continuation whose promise never settles (no
                    // host event loop to resolve it) has no job queued, so the
                    // loop exits instead of spinning.
                    while self.has_promise_jobs() {
                        self.drain_jobs(modules)?;
                    }
                    return Ok(value);
                }
                ModuleExecution::Suspended => {
                    self.drain_jobs(modules)?;
                    outcome = self.resume_module_in_graph(modules, module_index)?;
                }
            }
        }
    }

    pub fn start_module_in_graph(
        &mut self,
        modules: &BytecodeGraph<'_>,
        module_index: usize,
        locals: Vec<js_runtime::value::Cell>,
        code_id: js_runtime::code::CodeId,
    ) -> Result<ModuleExecution, InterpError> {
        let module = modules.get(module_index).copied().ok_or_else(|| {
            InterpError::Internal(format!(
                "module index {module_index} is outside the bytecode graph"
            ))
        })?;
        if locals.len() != module.main.locals.slot_count() as usize {
            return Err(InterpError::Internal(format!(
                "module environment has {} cells, expected {}",
                locals.len(),
                module.main.locals.slot_count()
            )));
        }
        // The suspended-state guard only applies to module-graph frames
        // (Script/eval cannot suspend on TLA `await`). When no instance mapping
        // is installed (Script/eval runs), there is by construction nothing
        // suspended for this slot, so skip the check.
        if let Some(instance) = self
            .module_instances
            .as_ref()
            .and_then(|m| m.forward.get(module_index).copied())
        {
            if self.suspended_modules.contains_key(&instance) {
                return Err(InterpError::Internal(format!(
                    "module {module_index} is already suspended"
                )));
            }
        }
        self.error_trace.clear();
        self.steps = 0;
        self.frames.clear();
        let mut frame = CallFrame::with_locals(
            module.is_module.then_some(module_index),
            0,
            locals,
            module.main.span,
        );
        frame.realm_id = Some(self.realm_id);
        // Set the top-level module frame's Module Record identity from the
        // current graph's forward mapping (`Some` for module frames; absent for
        // Script/eval runs, where module_instances is None → identity stays
        // `None`). Identity is what import.meta / suspension state keys on;
        // graph_slot is addressing only.
        frame.module_instance = module
            .is_module
            .then(|| {
                self.module_instances
                    .as_ref()
                    .and_then(|m| m.forward.get(module_index).copied())
            })
            .flatten();
        if !code_id.is_null() {
            // Script/eval frame: attach the registered bytecode so dispatch
            // resolves it without a per-instruction store lookup. A non-null id
            // MUST resolve (the store never forgets), else InternalError —
            // never a silent graph fallback.
            frame.set_stored_code(code_id, self.resolve_frame_code(code_id)?);
        }
        // The top-level frame's VariableEnvironment IS the global record iff
        // this bytecode's `<main>` runs in the global scope (compiler's
        // `is_global_body`): a classic Script, or a sloppy indirect/direct-
        // global eval. A direct eval reads its CALLER frame's value here to
        // decide if its own sloppy var/function leak to the global object —
        // replacing the `func_index == 0 && outer_bindings.is_empty()`
        // heuristic. Module top-level and ordinary-function frames stay false.
        frame.runs_in_global_scope = module.is_global_body;
        if !module.is_module {
            let global_this = Value::object(self.ctx.realm.borrow().global_object.clone());
            frame.this = global_this.clone();
            frame.this_binding = js_runtime::value::Cell::mutable(global_this);
        }
        self.frames.push(frame);
        self.dispatch_module(modules, module_index)
    }

    pub fn start_module_in_graph_report(
        &mut self,
        modules: &BytecodeGraph<'_>,
        module_index: usize,
        locals: Vec<js_runtime::value::Cell>,
        code_id: js_runtime::code::CodeId,
    ) -> Result<ModuleExecution, RuntimeError> {
        self.start_module_in_graph(modules, module_index, locals, code_id)
            .map_err(|error| self.runtime_error(modules, module_index, error))
    }

    pub fn resume_module_in_graph(
        &mut self,
        modules: &BytecodeGraph<'_>,
        module_index: usize,
    ) -> Result<ModuleExecution, InterpError> {
        let instance = self.instance_at(module_index)?;
        let suspended = self.suspended_modules.remove(&instance).ok_or_else(|| {
            InterpError::Internal(format!("module {module_index} is not suspended"))
        })?;
        let push_result = suspended.push_result;
        let site = suspended.site.clone();
        match crate::builtins::promise_result(&suspended.awaited) {
            Some(crate::builtins::AwaitedPromise::Pending) => {
                self.suspended_modules.insert(instance, suspended);
                return Ok(ModuleExecution::Suspended);
            }
            Some(crate::builtins::AwaitedPromise::Fulfilled(value)) => {
                self.frames = suspended.frames;
                // `push_result` (ordinary top-level `await`) pushes the resolved
                // value back for the opcode to consume; a disposer / `for await`
                // close never does (the replayed `DisposeResources` / the
                // following finally reads no value here).
                if push_result {
                    self.top().stack.push(value.clone());
                }
                self.route_await_completion(modules, &site, push_result, value, false, 0)?;
            }
            Some(crate::builtins::AwaitedPromise::Rejected(value)) => {
                self.frames = suspended.frames;
                self.route_await_completion(modules, &site, push_result, value, true, 0)?;
            }
            None => unreachable!("await continuation must hold a Promise"),
        }
        self.dispatch_module(modules, module_index)
    }

    pub fn resume_module_in_graph_report(
        &mut self,
        modules: &BytecodeGraph<'_>,
        module_index: usize,
    ) -> Result<ModuleExecution, RuntimeError> {
        self.resume_module_in_graph(modules, module_index)
            .map_err(|error| self.runtime_error(modules, module_index, error))
    }

    pub fn module_is_ready(&self, module_index: usize) -> bool {
        let Some(instance) = self
            .module_instances
            .as_ref()
            .and_then(|m| m.forward.get(module_index).copied())
        else {
            return false;
        };
        self.suspended_modules
            .get(&instance)
            .is_some_and(|suspended| {
                !matches!(
                    crate::builtins::promise_result(&suspended.awaited),
                    Some(crate::builtins::AwaitedPromise::Pending)
                )
            })
    }

    pub fn run_promise_jobs(&mut self, modules: &BytecodeGraph<'_>) -> Result<(), InterpError> {
        self.drain_jobs(modules)
    }

    pub fn run_promise_jobs_report(
        &mut self,
        modules: &BytecodeGraph<'_>,
        module_index: usize,
    ) -> Result<(), RuntimeError> {
        self.run_promise_jobs(modules)
            .map_err(|error| self.runtime_error(modules, module_index, error))
    }

    /// Run at most one Promise job. Module evaluation uses this narrow
    /// checkpoint so a newly-settled top-level await can resume before an
    /// unrelated promise chain drains its later reactions.
    pub fn run_one_promise_job_report(
        &mut self,
        modules: &BytecodeGraph<'_>,
        module_index: usize,
    ) -> Result<(), RuntimeError> {
        self.drain_promise_jobs_up_to(modules, 1)
            .map_err(|error| self.runtime_error(modules, module_index, error))
    }

    fn runtime_error(
        &mut self,
        modules: &BytecodeGraph<'_>,
        module_index: usize,
        error: InterpError,
    ) -> RuntimeError {
        let fallback = modules
            .get(module_index)
            .and_then(|module| module.source.clone());
        let stack = std::mem::take(&mut self.error_trace);
        let source = stack
            .first()
            .and_then(|frame| frame.source.clone())
            .or(fallback);
        match error {
            InterpError::Throw(value) => RuntimeError::Exception(JsException {
                value,
                source,
                stack,
            }),
            InterpError::Internal(message) => {
                RuntimeError::Fault(EngineFault::new(message, source, stack))
            }
        }
    }

    fn dispatch_module(
        &mut self,
        modules: &BytecodeGraph<'_>,
        module_index: usize,
    ) -> Result<ModuleExecution, InterpError> {
        match self.dispatch(modules)? {
            Step::Done(value) => Ok(ModuleExecution::Completed(value)),
            Step::Suspend(suspend) => {
                let frames = std::mem::take(&mut self.frames);
                let instance = self.instance_at(module_index)?;
                self.suspended_modules.insert(
                    instance,
                    SuspendedModule {
                        frames,
                        awaited: suspend.awaited,
                        push_result: suspend.push_result,
                        site: suspend.site,
                    },
                );
                Ok(ModuleExecution::Suspended)
            }
            Step::More => unreachable!(),
        }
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
        for ac in self.suspended_async.values() {
            trace_frame_roots(&ac.frame, v);
            if let Some(d) = &ac.dispose {
                trace_dispose_continuation(d, v);
            }
        }
        for ag in self.suspended_async_generators.values() {
            v.visit_gc(ag.generator.header_ptr());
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
        // Host (engine-side ModuleGraph) values: namespaces, environment
        // cells, waiters — reachable ONLY through the graph, so they must be
        // traced explicitly or a minor GC collects them mid-run.
        v.visit_value_slice(&self.host_roots);
        for cell in &self.host_cell_roots {
            v.visit_cell(cell);
        }
    }

    pub fn run_module_report(&mut self, module: Rc<BytecodeModule>) -> Result<Value, RuntimeError> {
        // 注册 GC 持久根(栈式,嵌套 Interpreter 安全;guard drop 时恢复外层)。
        let _gc_roots = GcRoots::install(self);
        let code_id = self
            .persistent
            .borrow_mut()
            .register_code(module.clone())
            .map_err(|_| {
                RuntimeError::Fault(EngineFault::new(
                    "code store id space exhausted",
                    module.source.clone(),
                    Vec::new(),
                ))
            })?;
        let modules = [&*module];
        // GlobalDeclarationInstantiation for a classic Script (var/function →
        // global object; let/const/class → global_lexical). Module bodies keep
        // their top-level bindings module-scoped and skip this.
        if !module.is_module {
            self.global_declaration_instantiation(&module, code_id, false)
                .map_err(|error| self.runtime_error(&modules, 0, error))?;
        }
        let locals = build_locals(&module.main, &[]);
        self.run_module_in_graph_report(&modules, 0, locals, code_id)
    }

    pub fn run_module_in_graph_report(
        &mut self,
        modules: &BytecodeGraph<'_>,
        module_index: usize,
        locals: Vec<js_runtime::value::Cell>,
        code_id: js_runtime::code::CodeId,
    ) -> Result<Value, RuntimeError> {
        let source = modules
            .get(module_index)
            .and_then(|module| module.source.clone());
        match self.run_module_in_graph(modules, module_index, locals, code_id) {
            Ok(value) => Ok(value),
            Err(InterpError::Throw(value)) => {
                let stack = std::mem::take(&mut self.error_trace);
                let source = stack
                    .first()
                    .and_then(|frame| frame.source.clone())
                    .or(source);
                Err(RuntimeError::Exception(JsException {
                    value,
                    source,
                    stack,
                }))
            }
            Err(InterpError::Internal(message)) => {
                let stack = std::mem::take(&mut self.error_trace);
                let source = stack
                    .first()
                    .and_then(|frame| frame.source.clone())
                    .or(source);
                Err(RuntimeError::Fault(EngineFault::new(
                    message, source, stack,
                )))
            }
        }
    }

    /// Main dispatch loop: runs instructions until the top-level frame returns.
    /// Exceptions surface as `Err` from [`Self::step`]; [`Self::handle_exception`]
    /// either installs a catch/finally (continue) or propagates (pop frame).
    fn dispatch(&mut self, modules: &BytecodeGraph<'_>) -> Result<Step, InterpError> {
        // 嵌套 dispatch(native 回调里的 call_value → 新 dispatch)深度 +1:
        // 自动 GC 只允许在最外层(depth == 1)的 opcode 边界触发 —— 彼时任何
        // native 持值链已返回,frames/persistent/realm 是完备精确根。
        self.dispatch_depth += 1;
        let result = loop {
            match self.step(modules) {
                Ok(Step::More) => {
                    if self.dispatch_depth == 1 {
                        js_runtime::gc::heap::maybe_collect();
                        // 手动 gc(`$262.gc()`/宿主 API)在非安全点
                        // (native 回调链内)发起的延迟请求:此刻 native
                        // 链已返回,代为执行。
                        if js_runtime::gc::heap::take_minor_request() {
                            js_runtime::gc::heap::gc_minor();
                        }
                        if js_runtime::gc::heap::take_gc_request() {
                            js_runtime::gc::heap::gc();
                        }
                        // GC 弱处理可能产生 FinalizationRegistry cleanup 项:
                        // 同样在最外层 opcode 边界触发(native 链都已返回,
                        // 调用 cleanup 回调安全)。空队列检查是纯 TLS 读。
                        self.run_finalization_cleanups(modules);
                    }
                }
                Ok(done @ (Step::Done(_) | Step::Suspend(_))) => break Ok(done),
                Err(e) => match self.handle_exception(modules, e, 0) {
                    Ok(()) => {}
                    Err(e) => break Err(e),
                },
            }
        };
        self.dispatch_depth -= 1;
        result
    }

    /// 触发 GC 弱处理阶段积压的 FinalizationRegistry cleanup 回调
    /// (`CleanupFinalizationRegistry` job 的同步近似:在 opcode 边界执行,
    /// 而非排入微任务队列 —— 时点差异不可被 JS 观察,cleanup 本身时点
    /// 就是不确定的)。同一回调函数收敛为一次调用,收到整批 held values
    /// 数组(spec:一次 job 处理一个 registry 的全部待收集 cell)。
    /// 回调抛出的异常按 spec 是未捕获错误,这里静默丢弃保持宿主简单。
    fn run_finalization_cleanups(&mut self, modules: &BytecodeGraph<'_>) {
        let pending = js_runtime::gc::heap::take_pending_finalizations();
        if pending.is_empty() {
            return;
        }
        // 以回调函数对象地址分组(同一 registry 的 cleanup_callback 同一)。
        let mut groups: Vec<(usize, Value, Vec<Value>)> = Vec::new();
        for (callback, held) in pending {
            let key = callback.as_function().map(|f| f.object.addr()).unwrap_or(0);
            match groups.iter_mut().find(|(k, _, _)| *k == key) {
                Some((_, _, helds)) => helds.push(held),
                None => groups.push((key, callback, vec![held])),
            }
        }
        for (_, callback, helds) in groups {
            let args = vec![make_array(helds, self.array_prototype())];
            let _ = self.call_value(modules, callback, args, Value::undefined());
        }
    }

    /// Try to handle an exception: pop frames (down to `stop_depth`) until one
    /// has an active catch/finally to install; if none, propagate the exception
    /// (return `Err`). `dispatch` uses stop_depth 0; `call_value` uses its
    /// caller-depth target so it never touches the suspended caller frame.
    fn handle_exception(
        &mut self,
        modules: &BytecodeGraph<'_>,
        e: InterpError,
        stop_depth: usize,
    ) -> Result<(), InterpError> {
        let thrown = match e {
            InterpError::Throw(v) => v,
            other => {
                // Internal errors are never catchable. Capture the intact stack
                // once before returning it to the host.
                if self.error_trace.is_empty() {
                    self.error_trace = self
                        .frames
                        .iter()
                        .rev()
                        .filter_map(|frame| {
                            Self::frame_module_ref(modules, frame)
                                .map(|module| runtime_frame(module, frame))
                        })
                        .collect();
                }
                return Err(other);
            }
        };
        while self.frames.len() > stop_depth {
            let handler = self.frames.last_mut().unwrap().try_stack.pop();
            match handler {
                Some(h) => {
                    let frame = self.frames.last_mut().unwrap();
                    if let Some(catch_pc) = h.catch_pc {
                        // A catch handles this propagation. Any frames
                        // accumulated while crossing a native callback no
                        // longer describe an escaping exception.
                        self.error_trace.clear();
                        frame.pc = catch_pc as usize;
                        frame.stack.push(thrown);
                        frame.completion = None;
                        // The catch arm consumed the combined handler, but its
                        // body is still protected by the same finally. Re-arm
                        // a finally-only handler; the compiler emits a matching
                        // TryEnd for normal catch fallthrough.
                        if h.finally_pc.is_some() {
                            frame.try_stack.push(crate::frame::ActiveTry {
                                catch_pc: None,
                                finally_pc: h.finally_pc,
                            });
                        }
                    } else if let Some(finally_pc) = h.finally_pc {
                        frame.pc = finally_pc as usize;
                        frame.completion = Some(Completion::Throw(thrown)); // re-raise after finally
                    }
                    return Ok(());
                }
                None => {
                    let frame = self.frames.last().unwrap();
                    let module = Self::frame_module_ref(modules, frame).ok_or_else(|| {
                        InterpError::Internal(format!(
                            "frame refers to missing bytecode module (graph_slot = {:?})",
                            frame.graph_slot
                        ))
                    })?;
                    if let Some(generator) = frame.generator.clone() {
                        {
                            let mut state = generator.borrow_mut();
                            state.done = true;
                            state.executing = false;
                            state.delegate = None;
                        }
                        let active_promise = frame.async_generator_promise.clone();
                        if let Some(promise) = active_promise {
                            crate::builtins::reject_promise(self, promise.clone(), thrown);
                            self.frames.pop();
                            self.take_active_request(&generator);
                            self.finish_async_generator_request(generator);
                            if let Some(caller) = self.frames.last_mut() {
                                caller.stack.push(Value::object(promise));
                                return Ok(());
                            }
                            return Ok(());
                        }
                    } else if let Some(promise) = frame.async_promise.clone() {
                        crate::builtins::reject_promise(self, promise.clone(), thrown);
                        self.frames.pop();
                        if let Some(caller) = self.frames.last_mut() {
                            caller.stack.push(Value::object(promise));
                            return Ok(());
                        }
                        return Ok(());
                    }
                    self.error_trace.push(runtime_frame(module, frame));
                    self.frames.pop(); // no handler here → unwind to caller
                }
            }
        }
        Err(InterpError::Throw(thrown))
    }

    /// One-instruction outcome of [`Self::step`]: keep going, or the running
    /// frame returned `Value` (the top-level script, in [`Self::dispatch`]).
    fn step(&mut self, modules: &BytecodeGraph<'_>) -> Result<Step, InterpError> {
        let frame_realm = self
            .frames
            .last()
            .and_then(|frame| frame.realm_id)
            .ok_or_else(|| InterpError::Internal("active frame has no realm identity".into()))?;
        self.activate_realm(frame_realm)?;
        // Step budget: bound runaway loops so a stuck program surfaces as an
        // `Internal` error instead of hanging the runner.
        self.steps = self.steps.saturating_add(1);
        if self.steps > self.max_steps {
            return Err(InterpError::Internal(
                "step budget exceeded (possible infinite loop)".into(),
            ));
        }
        // A plain `yield` resumes at the following instruction. Apply its
        // completion before fetching that instruction; delegated yields replay
        // `YieldStar`, which consumes the completion itself.
        let plain_resume = self.frames.last_mut().and_then(|frame| {
            let delegated = frame
                .generator
                .as_ref()
                .is_some_and(|generator| generator.borrow().delegate.is_some());
            (!delegated)
                .then(|| frame.generator_resume.take())
                .flatten()
        });
        if let Some((kind, value)) = plain_resume {
            match kind {
                GeneratorResumeKind::Next => self.top().stack.push(value),
                GeneratorResumeKind::Throw => return Err(InterpError::Throw(value)),
                GeneratorResumeKind::Return => return self.route_generator_return(value),
            }
        }
        // Script/eval frames carry their bytecode in `retained_module` (stable
        // across executions); module-graph frames resolve via `graph_slot`
        // against the active graph. A `ModuleGraph`-sourced frame exists only
        // while it runs inside its own graph, so its `graph_slot` is `Some`;
        // `None` here means a module-graph frame lost its slot (an internal
        // invariant violation) — never a reason to alias another graph's slot
        // 0. The raw pointer does not borrow the frame, so the subsequent
        // `last_mut` is sound.
        let (module_index, module_ptr): (Option<usize>, *const BytecodeModule) = {
            let frame = self.frames.last().unwrap();
            let module_index = frame.graph_slot;
            let ptr = match frame.stored_module() {
                // SAFETY: the Stored `Rc` lives in `frame.code_source`, which
                // lives in `self.frames`; it outlives this borrow while the
                // frame stays on the stack. The raw pointer does not borrow the
                // frame, so the subsequent `last_mut` is sound.
                Some(module) => module as *const BytecodeModule,
                None => {
                    let Some(slot) = module_index else {
                        return Err(InterpError::Internal(
                            "module-graph frame has no active graph slot".into(),
                        ));
                    };
                    match self.module_ptr(modules, slot) {
                        Some(p) => p,
                        None => {
                            return Err(InterpError::Internal(format!(
                                "frame refers to missing bytecode module {slot}"
                            )))
                        }
                    }
                }
            };
            (module_index, ptr)
        };
        let _ = module_index;
        let module = unsafe { &*module_ptr };
        // Fetch + advance the PC without holding a long-lived borrow.
        let ins = {
            let frame = self.frames.last_mut().unwrap();
            let func = func_ref(module, frame.func_index);
            let pc = frame.pc;
            match func.code.get(pc) {
                Some(ins) => {
                    frame.pc += 1;
                    frame.span = func.source_span(pc);
                    *ins
                }
                None => {
                    // Fell off the end of a function without an explicit
                    // Return — treat as `return undefined`.
                    return Ok(Step::Done(Value::undefined()));
                }
            }
        };

        match ins.op {
            Opcode::Nop => {}
            Opcode::EnterDisposableScope => {
                self.top()
                    .disposable_scopes
                    .push(js_runtime::value::DisposableScope::default());
            }
            Opcode::AddDisposableResource => {
                let kind = if ins.operand == 0 {
                    js_runtime::value::DisposeKind::Sync
                } else {
                    js_runtime::value::DisposeKind::Async
                };
                let resource = self.top().stack.peek().clone();
                if let Some(record) = self.add_disposable_resource(modules, &resource, kind)? {
                    self.top()
                        .disposable_scopes
                        .last_mut()
                        .expect("AddDisposableResource outside a DisposableScope")
                        .resources
                        .push(record);
                }
            }
            Opcode::DisposeResources => {
                // Disposal may suspend (async resources) or resume a pending
                // control-flow (`return`/`throw`/`break`/`continue`) after the
                // disposers run.
                return self.dispose_scope(modules);
            }
            Opcode::ArrayPush => {
                let v = self.top().stack.pop();
                let arr = self.top().stack.peek().clone();
                array_append(&arr, v);
            }
            Opcode::ArrayExtend => {
                let src = self.top().stack.pop();
                let arr = self.top().stack.peek().clone();
                let values: Vec<Value> = match src.data() {
                    ValueData::Object(o) => {
                        let b = o.borrow();
                        let len = b
                            .properties
                            .get("length")
                            .and_then(|d| match d {
                                js_runtime::object::PropertyDescriptor::Data { value, .. } => {
                                    Some(value.clone())
                                }
                                _ => None,
                            })
                            .and_then(|v| match v.data() {
                                ValueData::Integer(i) => Some(*i as usize),
                                ValueData::Number(n) => Some(*n as usize),
                                _ => None,
                            })
                            .unwrap_or(0);
                        (0..len)
                            .filter_map(|i| {
                                b.properties.get(&i.to_string()).and_then(|d| match d {
                                    js_runtime::object::PropertyDescriptor::Data {
                                        value, ..
                                    } => Some(value.clone()),
                                    _ => None,
                                })
                            })
                            .collect()
                    }
                    ValueData::String(s) => s
                        .as_str()
                        .chars()
                        .map(|c| Value::string(c.to_string()))
                        .collect(),
                    _ => Vec::new(),
                };
                for v in values {
                    array_append(&arr, v);
                }
            }
            Opcode::GetIterator => {
                let v = self.top().stack.pop();
                let record = self.get_iterator_record(modules, v, false)?;
                self.top().stack.push(iterator_record_value(record));
            }
            Opcode::IterNext => {
                // Legacy single-shot step: pushes the raw `{value, done}` result
                // object. Routed through the shared `iterator_call_next` /
                // `iterator_complete` helpers so `[[Done]]` stays authoritative
                // (the record is marked done the moment a result reports it,
                // and `next` is never re-issued afterwards).
                let record_value = self.top().stack.pop();
                let result = self.iterator_call_next(modules, &record_value)?;
                let done_val = self.iterator_complete(modules, &result)?;
                if is_truthy(&done_val) {
                    self.mark_iter_done(&record_value);
                }
                self.top().stack.push(result);
            }
            // --- destructuring iterator opcodes (Phase 0 frozen contracts) ---
            // ECMA-262 §7.4: IteratorStep / IteratorValue / IteratorToList /
            // IteratorClose, operating on the opaque iterRecord Value pushed by
            // `GetIterator`. `done` is authoritative: once true, no further
            // `next` is issued and `IterClose` becomes a no-op.
            Opcode::IterStep => {
                // `[iterRecord] -> [result | false]`
                let record = self.top().stack.pop();
                match self.iterator_step(modules, &record)? {
                    Some(result) => self.top().stack.push(result),
                    None => self.top().stack.push(Value::boolean(false)),
                }
            }
            Opcode::IterValue => {
                // Frozen contract: `[iterRecord, result] -> [value]`.
                // ECMA-262 IteratorValue: read `result.value` via an observable
                // Get. The iterator record is carried on the stack *only* so
                // that an abrupt completion from the `value` getter can mark
                // `[[Done]]` true before propagating — this prevents a later
                // `IterClose`/`IterCollect` from invoking `return()` in
                // violation of the completion-record rules (an abrupt get is
                // not an iterator-produced completion that should drive close).
                let result = self.top().stack.pop();
                let record = self.top().stack.pop();
                let value = match self.iterator_value(modules, &result) {
                    Ok(v) => v,
                    Err(error) => {
                        // value getter abrupt → set [[Done]] so subsequent close
                        // is a no-op (matching the close-skip completion rule).
                        self.mark_iter_done(&record);
                        return Err(error);
                    }
                };
                self.top().stack.push(value);
            }
            Opcode::IterCollect => {
                // `[iterRecord] -> [array]` — IteratorToList. The opcode owns
                // the record for its duration: because it pops the record on
                // entry, no caller-side handler can close it on an abrupt
                // exit. Abrupt completions from `next` or `value` follow the
                // engine's unified "close-skip" posture (matching IterValue and
                // `iterator_call_next`): `[[Done]]` is set true before the error
                // propagates, so `iterator_close_on_abrupt` becomes a no-op and
                // `return()` is NOT invoked — the original throw wins unchanged.
                let record = self.top().stack.pop();
                let mut collected = Vec::new();
                let collect_result: Result<(), InterpError> = (|| {
                    loop {
                        match self.iterator_step(modules, &record)? {
                            Some(result) => {
                                let value = match self.iterator_value(modules, &result) {
                                    Ok(v) => v,
                                    Err(error) => {
                                        // value getter abrupt → mark done so the
                                        // close below is a no-op (close-skip).
                                        self.mark_iter_done(&record);
                                        return Err(error);
                                    }
                                };
                                collected.push(value);
                            }
                            None => break,
                        }
                    }
                    Ok(())
                })();
                match collect_result {
                    Ok(()) => {
                        self.mark_iter_done(&record);
                        let proto = self.array_prototype();
                        self.top().stack.push(make_array(collected, proto));
                    }
                    Err(error) => {
                        // IfAbruptCloseIterator with the original throw
                        // preserved. `iterator_close_on_abrupt` suppresses any
                        // error raised by `return()` so the original completion
                        // propagates unchanged; with done=true it is a no-op.
                        self.iterator_close_on_abrupt(modules, &record);
                        return Err(error);
                    }
                }
            }
            Opcode::IterClose => {
                // `[iterRecord] -> []` — IteratorClose, completion-aware.
                let record = self.top().stack.pop();
                self.iterator_close(modules, &record, false, Value::undefined())?;
            }
            Opcode::GetAsyncIterator => {
                // `[iterable] -> [iterRecord]` — GetIterator(async): prefer
                // `Symbol.asyncIterator`; else `Symbol.iterator` + an
                // Async-from-Sync wrapper so the body sees a uniform async
                // iterator (`.next()` returns the continuation Promise).
                let v = self.top().stack.pop();
                let record = self.get_iterator_record(modules, v, true)?;
                let record = if record.async_from_sync {
                    self.wrap_async_from_sync(modules, record)?
                } else {
                    record
                };
                self.top().stack.push(iterator_record_value(record));
            }
            Opcode::AsyncIterNext => {
                // `[iterRecord] -> [nextRaw]` — call next, push the raw result
                // (a Promise for a native async iterator / the inline
                // async-from-sync wrapper, or a plain result object). A separate
                // `Await` follows so the suspension goes through the Promise job.
                let record = self.top().stack.pop();
                let raw = self.iterator_call_next_raw(modules, &record)?;
                self.top().stack.push(raw);
            }
            Opcode::AsyncIterComplete => {
                // `[iterRecord, result] -> [result | false]` — validate the
                // (awaited) result is an object, then observe `done`. Output
                // mirrors sync `IterStep` so the compiler branches identically.
                let result = self.top().stack.pop();
                let record = self.top().stack.pop();
                if !result.is_object() {
                    self.mark_iter_done(&record);
                    return Err(InterpError::Throw(type_error(
                        "iterator result is not an object",
                    )));
                }
                let done_val = self.iterator_complete(modules, &result)?;
                if is_truthy(&done_val) {
                    self.mark_iter_done(&record);
                    self.top().stack.push(Value::boolean(false));
                } else {
                    self.top().stack.push(result);
                }
            }
            Opcode::AsyncIterValue => {
                // `[iterRecord, result] -> [value]`. Read `value` via an
                // observable Get; an abrupt getter marks `[[Done]]` so a later
                // close is a no-op. The value is already unwrapped for an
                // async-from-sync iterator (the wrapper's continuation awaited
                // it), so no extra await is needed here.
                let result = self.top().stack.pop();
                let record = self.top().stack.pop();
                let value = match self.iterator_value(modules, &result) {
                    Ok(v) => v,
                    Err(error) => {
                        self.mark_iter_done(&record);
                        return Err(error);
                    }
                };
                self.top().stack.push(value);
            }
            Opcode::AsyncIterClose => {
                // `[iterRecord] -> []` — AsyncIteratorClose, completion-aware;
                // the return() result is AWAITED (replay-on-resume pattern).
                return self.async_iter_close(modules);
            }
            Opcode::RequireObjectCoercible => {
                // `[value] -> [value]`; throw TypeError on null/undefined.
                let v = self.top().stack.peek().clone();
                if v.is_nullish() {
                    return Err(InterpError::Throw(type_error(
                        "cannot destructure null or undefined",
                    )));
                }
            }
            Opcode::ObjectKeys => {
                let v = self.top().stack.pop();
                self.ensure_deferred_namespace(modules, &v)?;
                let keys: Vec<String> = match v.data() {
                    ValueData::String(s) => (0..s.len()).map(|i| i.to_string()).collect(),
                    _ if obj_as_object(&v).is_some() => {
                        self.enumerate_object_properties(modules, v)?
                    }
                    _ => Vec::new(),
                };
                let o = js_runtime::object::ObjectData::new_handle();
                {
                    let mut obj = o.borrow_mut();
                    obj.class = "Array";
                    obj.is_exotic_array = true;
                    for (i, k) in keys.iter().enumerate() {
                        obj.properties.insert(
                            i.to_string(),
                            js_runtime::object::PropertyDescriptor::data(Value::string(k.clone())),
                        );
                    }
                    obj.properties.insert(
                        "length".to_string(),
                        js_runtime::object::PropertyDescriptor::data(Value::integer(
                            keys.len() as i32
                        )),
                    );
                }
                self.top().stack.push(Value::object(o));
            }

            // ---- stack / constants ----
            Opcode::LdaUndefined => self.top().stack.push(Value::undefined()),
            Opcode::LdaNull => self.top().stack.push(Value::null()),
            Opcode::LdaTrue => self.top().stack.push(Value::boolean(true)),
            Opcode::LdaFalse => self.top().stack.push(Value::boolean(false)),
            Opcode::LdaConst => {
                let v = module.constants.get(ins.operand).clone();
                self.top().stack.push(v);
            }
            Opcode::LdaFunction => {
                let f = self.function_value(module, module_index, ins.operand as u32)?;
                self.top().stack.push(Value::function(f));
            }
            Opcode::SetFunctionName => {
                let name = match module.constants.get(ins.operand).data() {
                    ValueData::String(name) => name.as_str().to_string(),
                    _ => {
                        return Err(InterpError::Internal(
                            "SetFunctionName operand is not a string".into(),
                        ))
                    }
                };
                let mut value = self.top().stack.pop();
                if let Some(mut function) = value.as_function_mut() {
                    function.name = name.clone();
                    function.object.borrow_mut().insert_string_property(
                        "name".into(),
                        PropertyDescriptor::Data {
                            value: Value::string(name),
                            attr: js_runtime::object::Attribute {
                                writable: false,
                                enumerable: false,
                                configurable: true,
                            },
                        },
                    );
                }
                self.top().stack.push(value);
            }
            Opcode::LdaThis => {
                let v = self.current_this()?;
                self.top().stack.push(v);
            }
            Opcode::LdaNewTarget => {
                let value = self
                    .frames
                    .last()
                    .and_then(|frame| frame.new_target.clone())
                    .unwrap_or_else(Value::undefined);
                self.top().stack.push(value);
            }
            Opcode::LdaSuperBase => {
                let base = self.super_base_value()?;
                self.top().stack.push(base);
            }
            Opcode::LdaUpvalue => {
                let v = self.top().upvalues[ins.operand as usize]
                    .get()
                    .map_err(binding_error_value)?;
                self.top().stack.push(v);
            }
            Opcode::StaUpvalue => {
                let v = self.top().stack.pop();
                let strict = func_ref(module, self.top().func_index).is_strict || module.is_module;
                self.top().upvalues[ins.operand as usize]
                    .set_mutable_with_strict(v, strict)
                    .map_err(binding_error_value)?;
            }
            Opcode::InitUpvalue => {
                let v = self.top().stack.pop();
                self.top().upvalues[ins.operand as usize]
                    .initialize(v)
                    .map_err(binding_error_value)?;
            }
            Opcode::LdaLocal => {
                let v = self.top().locals[ins.operand as usize]
                    .get()
                    .map_err(binding_error_value)?;
                self.top().stack.push(v);
            }
            Opcode::LdaRestArgs => {
                let values = self
                    .top()
                    .arguments
                    .get(ins.operand as usize..)
                    .unwrap_or_default()
                    .to_vec();
                let array = make_array(values, self.array_prototype());
                self.top().stack.push(array);
            }
            Opcode::StaLocal => {
                let v = self.top().stack.pop();
                let strict = func_ref(module, self.top().func_index).is_strict || module.is_module;
                self.top().locals[ins.operand as usize]
                    .set_mutable_with_strict(v, strict)
                    .map_err(binding_error_value)?;
            }
            Opcode::InitLocal => {
                let v = self.top().stack.pop();
                self.top().locals[ins.operand as usize]
                    .initialize(v)
                    .map_err(binding_error_value)?;
            }
            Opcode::RenewLocal => {
                // Mint a fresh binding cell for this slot, replacing the one
                // currently occupying it. The slot index is stable across loop
                // iterations and sibling blocks; only the cell is swapped, so
                // any closure that already captured the previous cell keeps
                // holding it (a Cell is a shared Rc) — exactly the per-iteration
                // fresh-binding semantics for `let` in `for`/`for-in`/`for-of`,
                // and the per-block re-declaration semantics for `let`/`const`.
                let (slot, kind) = js_bytecode::decode_renew_local(ins.operand);
                let frame = self.top();
                let idx = slot as usize;
                if idx >= frame.locals.len() {
                    return Err(InterpError::Throw(type_error(
                        &format!("RenewLocal slot {slot} out of range").as_str(),
                    )));
                }
                let fresh = match kind {
                    js_bytecode::local::BindingKind::Let => {
                        js_runtime::value::Cell::uninitialized(true)
                    }
                    js_bytecode::local::BindingKind::Const => {
                        js_runtime::value::Cell::uninitialized(false)
                    }
                    js_bytecode::local::BindingKind::FunctionName => {
                        js_runtime::value::Cell::uninitialized_immutable(false)
                    }
                    // Var/Parameter: an already-initialized mutable cell. The
                    // compiler does not currently emit RenewLocal for these,
                    // but the opcode honors the kind if it ever does.
                    js_bytecode::local::BindingKind::Var
                    | js_bytecode::local::BindingKind::Parameter => {
                        js_runtime::value::Cell::mutable(Value::undefined())
                    }
                };
                frame.locals[idx] = fresh;
            }
            Opcode::Pop => {
                self.top().stack.pop();
            }
            Opcode::SetCompletionValue => {
                let value = self.top().stack.pop();
                self.top().statement_completion = Some(value);
            }
            Opcode::SetCompletionUndefined => {
                self.top().statement_completion = Some(Value::undefined());
            }
            Opcode::LoadCompletionValue => {
                let value = self
                    .top()
                    .statement_completion
                    .clone()
                    .unwrap_or_else(Value::undefined);
                self.top().stack.push(value);
            }
            Opcode::Dup => {
                let v = self.top().stack.peek().clone();
                self.top().stack.push(v);
            }
            Opcode::Swap => {
                let b = self.top().stack.pop();
                let a = self.top().stack.pop();
                self.top().stack.push(b);
                self.top().stack.push(a);
            }
            Opcode::SetClassHeritage => {
                let mut class = self.top().stack.pop();
                let superclass = self.top().stack.pop();
                if !superclass.is_null()
                    && !superclass
                        .as_function()
                        .is_some_and(|function| function.is_constructor)
                {
                    return Err(InterpError::Throw(type_error(
                        "class extends value is not a constructor or null",
                    )));
                }
                let super_prototype = if superclass.is_null() {
                    Value::null()
                } else {
                    let value = self.get_property_value(
                        modules,
                        &superclass,
                        &Value::string("prototype"),
                        &superclass,
                    )?;
                    if !value.is_null() && !value.is_object() {
                        return Err(InterpError::Throw(type_error(
                            "superclass prototype is not an object or null",
                        )));
                    }
                    value
                };
                if let Some(class_object) = obj_as_object(&class) {
                    // A null heritage changes only the instance prototype
                    // chain. The constructor itself still inherits from
                    // %FunctionPrototype%; an object heritage becomes the
                    // constructor's [[Prototype]].
                    if obj_as_object(&superclass).is_some() {
                        class_object.borrow_mut().proto = Some(superclass.clone());
                    }
                    let class_prototype = class_object
                        .borrow()
                        .properties
                        .get("prototype")
                        .and_then(|descriptor| match descriptor {
                            PropertyDescriptor::Data { value, .. } => Some(value),
                            PropertyDescriptor::Accessor { .. } => None,
                        })
                        .cloned();
                    if let Some(class_prototype) = class_prototype {
                        if let Some(class_prototype) = obj_as_object(&class_prototype) {
                            class_prototype.borrow_mut().proto = Some(super_prototype.clone());
                        }
                    }
                }
                {
                    let mut function = class.as_function_mut().unwrap();
                    function.superclass = Some(Box::new(superclass.clone()));
                    if let Some(initializer) = function.instance_initializer.as_deref_mut() {
                        if let Some(mut initializer) = initializer.as_function_mut() {
                            initializer.superclass = Some(Box::new(superclass));
                        }
                    }
                }
                refresh_function_prototype_constructor(&class);
                self.top().stack.push(class);
            }
            Opcode::SetClassInstanceInitializer => {
                let mut initializer = self.top().stack.pop();
                let mut class = self.top().stack.pop();
                let class_brands = class
                    .as_function()
                    .map(|function| function.private_brands.clone())
                    .ok_or_else(|| {
                        InterpError::Internal(
                            "class instance initializer target is not a function".into(),
                        )
                    })?;
                {
                    let mut initializer_function = initializer.as_function_mut().ok_or_else(|| {
                        InterpError::Internal("class instance initializer is not a function".into())
                    })?;
                    initializer_function.private_brands.extend(class_brands);
                    initializer_function.class_field_keys =
                        class.as_function().unwrap().class_field_keys.clone();
                    initializer_function.home_object =
                        Some(Box::new(get_property(&class, &Value::string("prototype"))));
                }
                class.as_function_mut().unwrap().instance_initializer = Some(Box::new(initializer));
                refresh_function_prototype_constructor(&class);
                self.top().stack.push(class);
            }
            Opcode::DefineClassFieldKey => {
                let key = self.top().stack.pop();
                let class = self.top().stack.pop();
                let key = self.to_property_key_value(modules, key)?;
                {
                    let function = class.as_function().ok_or_else(|| {
                        InterpError::Internal("computed class key target is not a function".into())
                    })?;
                    function.class_field_keys.borrow_mut().push(key);
                }
                self.top().stack.push(class);
            }
            Opcode::LoadClassFieldKey => {
                let key = self
                    .frames
                    .last()
                    .unwrap()
                    .class_field_keys
                    .borrow()
                    .get(ins.operand as usize)
                    .cloned()
                    .ok_or_else(|| {
                        InterpError::Internal(format!(
                            "computed class key {} was not initialized",
                            ins.operand
                        ))
                    })?;
                self.top().stack.push(key);
            }
            Opcode::ActivateClassPrivateEnvironment => {
                let brands = self
                    .top()
                    .stack
                    .peek()
                    .as_function()
                    .ok_or_else(|| {
                        InterpError::Internal(
                            "class private environment target is not a function".into(),
                        )
                    })?
                    .private_brands
                    .clone();
                let frame = self.top();
                frame
                    .private_environment_stack
                    .push(frame.private_brands.clone());
                frame.private_brands.extend(brands);
            }
            Opcode::DeactivateClassPrivateEnvironment => {
                let previous = self.top().private_environment_stack.pop().ok_or_else(|| {
                    InterpError::Internal("class private environment stack is unbalanced".into())
                })?;
                self.top().private_brands = previous;
            }

            // ---- arithmetic / binary (all route through shared ToPrimitive) ----
            Opcode::Add => self.op_add(modules)?,
            Opcode::Sub => self.op_numeric_binary(modules, NumericBinOp::Sub)?,
            Opcode::ToNumeric => self.op_to_numeric(modules)?,
            Opcode::ToString => self.op_to_string(modules)?,
            Opcode::Inc => self.op_update(modules, true)?,
            Opcode::Dec => self.op_update(modules, false)?,
            Opcode::Mul => self.op_numeric_binary(modules, NumericBinOp::Mul)?,
            Opcode::Div => self.op_numeric_binary(modules, NumericBinOp::Div)?,
            Opcode::Mod => self.op_numeric_binary(modules, NumericBinOp::Mod)?,
            Opcode::Exp => self.op_numeric_binary(modules, NumericBinOp::Exp)?,
            Opcode::BitAnd => self.op_numeric_binary(modules, NumericBinOp::BitAnd)?,
            Opcode::BitOr => self.op_numeric_binary(modules, NumericBinOp::BitOr)?,
            Opcode::BitXor => self.op_numeric_binary(modules, NumericBinOp::BitXor)?,
            Opcode::Shl => self.op_numeric_binary(modules, NumericBinOp::Shl)?,
            Opcode::Shr => self.op_numeric_binary(modules, NumericBinOp::Shr)?,
            Opcode::Ushr => self.op_numeric_binary(modules, NumericBinOp::Ushr)?,

            // ---- comparison ----
            Opcode::Eq => self.op_eq_loose(modules)?,
            Opcode::StrictEq => self.cmp(eq_strict),
            Opcode::Lt => self.op_compare(modules, OrdDir::Lt)?,
            Opcode::Le => self.op_compare(modules, OrdDir::Le)?,
            Opcode::Gt => self.op_compare(modules, OrdDir::Gt)?,
            Opcode::Ge => self.op_compare(modules, OrdDir::Ge)?,
            Opcode::Instanceof => {
                let b = self.top().stack.pop();
                let a = self.top().stack.pop();
                let result = self.instanceof_operator(modules, &a, &b)?;
                self.top().stack.push(Value::boolean(result));
            }
            Opcode::In => {
                let object = self.top().stack.pop();
                let key = self.top().stack.pop();
                if !is_object_value(&object) {
                    return Err(InterpError::Throw(type_error(
                        "right-hand side of 'in' is not an object",
                    )));
                }
                // ToPropertyKey runs as part of HasProperty, i.e. AFTER the
                // right-hand side is type-checked (§13.10.2).
                let key = self.to_property_key_value(modules, key)?;
                let result = self.has_property_observable(modules, &object, &key)?;
                self.top().stack.push(Value::boolean(result));
            }

            // ---- unary ----
            Opcode::Neg => self.op_numeric_unary(modules, UnaryOp::Neg)?,
            Opcode::Pos => self.op_numeric_unary(modules, UnaryOp::Pos)?,
            Opcode::Not => {
                let b = is_falsy(&self.top().stack.pop());
                self.top().stack.push(Value::boolean(b));
            }
            Opcode::BitNot => self.op_numeric_unary(modules, UnaryOp::BitNot)?,
            Opcode::Typeof => self.unary(typeof_),
            Opcode::Void => {
                self.top().stack.pop();
                self.top().stack.push(Value::undefined());
            }

            // ---- globals ----
            Opcode::GetGlobal => {
                let name = match module.constants.get(ins.operand).data() {
                    ValueData::String(s) => s.as_str(),
                    _ => "",
                };
                // GlobalEnvironmentRecord.HasBinding: the Declarative sub-record
                // (`global_lexical`, top-level let/const/class) shadows the
                // Object sub-record (global object properties) and the intrinsics
                // cache. A TDZ cell here surfaces ReferenceError via `Cell::get`.
                if let Some(cell) = self.dynamic_binding_cell(name) {
                    let value = cell.get().map_err(binding_error_value)?;
                    self.top().stack.push(value);
                    return Ok(Step::More);
                }
                let (lexical_cell, binding, global_object) = {
                    let realm = self.ctx.realm.borrow();
                    let lexical_cell = realm.global_lexical.borrow().get(name).cloned();
                    let binding = realm.globals.get(name).cloned();
                    let global_object = realm.global_object.clone();
                    (lexical_cell, binding, global_object)
                };
                let v = if let Some(cell) = lexical_cell {
                    cell.get().map_err(binding_error_value)?
                } else {
                    // A user assignment (`globalThis.eval = 5`, or a sloppy
                    // implicit global) writes an OWN property on the global
                    // object; that MUST shadow the intrinsics cache, otherwise
                    // `eval = 5` is silently ignored (GetGlobal returns the
                    // native function from `realm.globals`). So consult the
                    // global object FIRST, falling back to intrinsics only when
                    // no own/inherited property exists.
                    let global = Value::object(global_object);
                    if let Some(value) =
                        get_property_string_checked(&global, name).map_err(binding_error_value)?
                    {
                        value
                    } else {
                        binding.ok_or_else(|| {
                            InterpError::Throw(crate::builtins::error_ctor(
                                &Value::undefined(),
                                &[Value::string(format!("{name} is not defined"))],
                                "ReferenceError",
                            ))
                        })?
                    }
                };
                self.top().stack.push(v);
            }
            Opcode::GetGlobalObject => {
                let name = match module.constants.get(ins.operand).data() {
                    ValueData::String(s) => s.as_str(),
                    _ => "",
                };
                let global_handle = self.ctx.realm.borrow().global_object.clone();
                let own_data = {
                    let global = global_handle.borrow();
                    match global.properties.get(name) {
                        Some(PropertyDescriptor::Data { value, .. }) => Some(value.clone()),
                        _ => None,
                    }
                };
                let value = if let Some(value) = own_data {
                    value
                } else {
                    // A deletable eval binding may have disappeared, or user
                    // code may have replaced the descriptor with an accessor.
                    // Preserve the full observable [[Get]] behavior in either
                    // case; only the stable own-data case is specialized.
                    let global = Value::object(global_handle);
                    let key = Value::string(name);
                    if !self.has_property_observable(modules, &global, &key)? {
                        return Err(InterpError::Throw(crate::builtins::error_ctor(
                            &Value::undefined(),
                            &[Value::string(format!("{name} is not defined"))],
                            "ReferenceError",
                        )));
                    }
                    self.get_property_value(modules, &global, &key, &global)?
                };
                self.top().stack.push(value);
            }
            Opcode::TypeofGlobal => {
                let name = match module.constants.get(ins.operand).data() {
                    ValueData::String(s) => s.as_str(),
                    _ => "",
                };
                // GlobalEnvironmentRecord.HasBinding: the Declarative sub-record
                // (`global_lexical`, a cross-Script top-level `let`/`const`/
                // `class`) shadows the intrinsics cache and the global object.
                // `typeof` of a TDZ lexical binding STILL throws ReferenceError
                // (GetValue on a resolved-but-uninitialized reference throws —
                // `typeof` suppresses ReferenceError only for an UNRESOLVABLE
                // reference, not a TDZ one). Only a name absent from BOTH
                // sub-records yields "undefined".
                if let Some(cell) = self.dynamic_binding_cell(name) {
                    let value = cell.get().map_err(binding_error_value)?;
                    self.top().stack.push(typeof_(value));
                    return Ok(Step::More);
                }
                let (lexical_cell, intrinsic, global_object) = {
                    let realm = self.ctx.realm.borrow();
                    let lexical_cell = realm.global_lexical.borrow().get(name).cloned();
                    let intrinsic = realm.globals.get(name).cloned();
                    let global_object = realm.global_object.clone();
                    (lexical_cell, intrinsic, global_object)
                };
                let value = if let Some(cell) = lexical_cell {
                    Some(cell.get().map_err(binding_error_value)?)
                } else {
                    let global = Value::object(global_object);
                    let key = Value::string(name);
                    if has_property(&global, &key) {
                        Some(self.get_property_value(modules, &global, &key, &global)?)
                    } else {
                        intrinsic
                    }
                };
                self.top().stack.push(match value {
                    Some(value) => typeof_(value),
                    None => Value::string("undefined"),
                });
            }
            Opcode::SetGlobal => {
                let v = self.top().stack.pop();
                let name = match module.constants.get(ins.operand).data() {
                    ValueData::String(s) => s.as_str(),
                    _ => "",
                };
                let strict = {
                    let frame = self.top();
                    func_ref(module, frame.func_index).is_strict
                } || module.is_module;
                // A top-level lexical binding (`global_lexical`) takes the
                // assignment through its cell: `let` accepts, `const` rejects
                // (TypeError), TDZ rejects (ReferenceError). This covers a
                // global-lexical reference that resolved to `Global` at compile
                // time — e.g. inside an eval body or a nested function referring
                // to a Script-top-level `let`/`const`. Only when the name is NOT
                // a global lexical does the assignment target the global object
                // property (a `var`, or a sloppy implicit global).
                if let Some(cell) = self.dynamic_binding_cell(name) {
                    cell.set_mutable_with_strict(v, strict)
                        .map_err(binding_error_value)?;
                    return Ok(Step::More);
                }
                let lexical_cell = self
                    .ctx
                    .realm
                    .borrow()
                    .global_lexical
                    .borrow()
                    .get(name)
                    .cloned();
                if let Some(cell) = lexical_cell {
                    cell.set_mutable_with_strict(v, strict)
                        .map_err(binding_error_value)?;
                } else {
                    // PutValue on a global object property: [[Set]] respects the
                    // property's attributes. A non-writable data property (the
                    // restricted globals NaN/Infinity/undefined, or any frozen/
                    // non-writable property) rejects the write —
                    // `set_property_checked` returns false. ECMA-262 6.2.6.2
                    // PutValue: in strict mode the rejection throws TypeError;
                    // in sloppy mode it silently no-ops (so `NaN = 1` leaves NaN
                    // as NaN). A previously-absent name creates a new sloppy
                    // implicit global property (returns true). NOTE: a strict
                    // unresolvable name still slips through here as an implicit
                    // global — that is the separate identifier-Reference timing
                    // fix (step 2), not the restricted-global descriptor.
                    let global = Value::object(self.ctx.realm.borrow().global_object.clone());
                    let wrote = set_property_string_checked(&global, name, v);
                    if !wrote && strict {
                        let message = format!("Cannot assign to read only property '{name}'");
                        return Err(InterpError::Throw(type_error(&message)));
                    }
                }
            }
            Opcode::SetGlobalObject => {
                let value = self.top().stack.pop();
                let name = match module.constants.get(ins.operand).data() {
                    ValueData::String(s) => s.as_str(),
                    _ => "",
                };
                let global_handle = self.ctx.realm.borrow().global_object.clone();
                let directly_written = {
                    let mut global = global_handle.borrow_mut();
                    match global.properties.get_mut(name) {
                        Some(PropertyDescriptor::Data { value: slot, attr }) if attr.writable => {
                            *slot = value.clone();
                            true
                        }
                        _ => false,
                    }
                };
                if !directly_written {
                    // Accessors, non-writable descriptors and a deleted eval
                    // binding retain ordinary [[Set]] semantics. A Script var
                    // cannot be deleted, so its steady state stays above.
                    let global = Value::object(global_handle);
                    let strict = {
                        let frame = self.top();
                        func_ref(module, frame.func_index).is_strict
                    } || module.is_module;
                    let written = self.set_property_value(
                        modules,
                        &global,
                        &Value::string(name),
                        value,
                        &global,
                    )?;
                    if !written && strict {
                        return Err(InterpError::Throw(type_error(&format!(
                            "Cannot assign to read only property '{name}'"
                        ))));
                    }
                }
            }
            Opcode::GetGlobalLexical => {
                let name = match module.constants.get(ins.operand).data() {
                    ValueData::String(s) => s.as_str(),
                    _ => "",
                };
                let cell = self
                    .ctx
                    .realm
                    .borrow()
                    .global_lexical
                    .borrow()
                    .get(name)
                    .cloned();
                let cell = cell.ok_or_else(|| {
                    InterpError::Throw(crate::builtins::error_ctor(
                        &Value::undefined(),
                        &[Value::string(format!("{name} is not defined"))],
                        "ReferenceError",
                    ))
                })?;
                let v = cell.get().map_err(binding_error_value)?;
                self.top().stack.push(v);
            }
            Opcode::SetGlobalLexical => {
                let value = self.top().stack.pop();
                let name = match module.constants.get(ins.operand).data() {
                    ValueData::String(s) => s.as_str(),
                    _ => "",
                };
                let cell = self
                    .ctx
                    .realm
                    .borrow()
                    .global_lexical
                    .borrow()
                    .get(name)
                    .cloned();
                let cell = cell.ok_or_else(|| {
                    InterpError::Throw(crate::builtins::error_ctor(
                        &Value::undefined(),
                        &[Value::string(format!("{name} is not defined"))],
                        "ReferenceError",
                    ))
                })?;
                // SetMutableBinding: `let` accepts, `const`/TDZ reject through
                // the cell's own rules.
                let strict = {
                    let frame = self.top();
                    func_ref(module, frame.func_index).is_strict
                } || module.is_module;
                cell.set_mutable_with_strict(value, strict)
                    .map_err(binding_error_value)?;
            }
            Opcode::InitGlobalLexical => {
                let value = self.top().stack.pop();
                let name = match module.constants.get(ins.operand).data() {
                    ValueData::String(s) => s.as_str(),
                    _ => "",
                };
                let cell = self
                    .ctx
                    .realm
                    .borrow()
                    .global_lexical
                    .borrow()
                    .get(name)
                    .cloned();
                let cell = cell.ok_or_else(|| {
                    InterpError::Throw(crate::builtins::error_ctor(
                        &Value::undefined(),
                        &[Value::string(format!("{name} is not defined"))],
                        "ReferenceError",
                    ))
                })?;
                // InitializeBinding: the one-shot write that finalizes a
                // `let`/`const`/`class` initializer. `const` accepts exactly one.
                cell.initialize(value).map_err(binding_error_value)?;
            }
            Opcode::EnterWith => {
                let value = self.top().stack.pop();
                let object = self.to_object(&value)?;
                self.top().with_environments.push(object);
            }
            Opcode::LeaveWith => {
                self.top().with_environments.pop().ok_or_else(|| {
                    InterpError::Internal("unbalanced object Environment Record".into())
                })?;
            }
            Opcode::GetName | Opcode::TypeofName => {
                let name = constant_string(module, ins.operand);
                let value = if let Some(object) = self.with_binding_object(modules, &name)? {
                    let strict = {
                        let frame = self.frames.last().expect("active frame");
                        func_ref(module, frame.func_index).is_strict || module.is_module
                    };
                    self.get_binding_reference_value(
                        modules,
                        &BindingReference::Object {
                            base: object,
                            name: name.clone(),
                            strict,
                        },
                    )?
                } else {
                    match self.static_name_value(module, &name) {
                        Ok(value) => value,
                        Err(error) if ins.op == Opcode::TypeofName => {
                            let _ = error;
                            Value::undefined()
                        }
                        Err(error) => return Err(error),
                    }
                };
                self.top().stack.push(if ins.op == Opcode::TypeofName {
                    typeof_(value)
                } else {
                    value
                });
            }
            Opcode::GetNameForCall => {
                let name = constant_string(module, ins.operand);
                let (this_value, function) = self.resolve_name_for_call(modules, module, name)?;
                self.top().stack.push(this_value);
                self.top().stack.push(function);
            }
            Opcode::SetName | Opcode::SetNameStrict => {
                let value = self.top().stack.pop();
                let name = constant_string(module, ins.operand);
                let force_strict = ins.op == Opcode::SetNameStrict;
                if let Some(object) = self.with_binding_object(modules, &name)? {
                    let strict = {
                        let frame = self.frames.last().expect("active frame");
                        force_strict
                            || func_ref(module, frame.func_index).is_strict
                            || module.is_module
                    };
                    self.put_binding_reference_value(
                        modules,
                        BindingReference::Object {
                            base: object,
                            name,
                            strict,
                        },
                        value,
                    )?;
                } else {
                    self.set_static_name(module, &name, value, force_strict)?;
                }
            }
            Opcode::PrepareNameRef | Opcode::PrepareNameRefStrict => {
                let name = match self.top().stack.pop().data() {
                    ValueData::String(name) => name.as_str().to_string(),
                    _ => {
                        return Err(InterpError::Internal(
                            "PrepareNameRef expected a string constant".into(),
                        ))
                    }
                };
                let reference = self.resolve_binding_reference(
                    modules,
                    module,
                    &name,
                    ins.op == Opcode::PrepareNameRefStrict,
                )?;
                self.top().binding_references.insert(ins.operand, reference);
            }
            Opcode::GetNameRef => {
                let reference = self
                    .top()
                    .binding_references
                    .get(&ins.operand)
                    .cloned()
                    .ok_or_else(|| {
                        InterpError::Internal("prepared identifier Reference is missing".into())
                    })?;
                let value = self.get_binding_reference_value(modules, &reference)?;
                self.top().stack.push(value);
            }
            Opcode::PutNameRef => {
                let value = self.top().stack.pop();
                let reference = self
                    .top()
                    .binding_references
                    .remove(&ins.operand)
                    .ok_or_else(|| {
                        InterpError::Internal("prepared identifier Reference is missing".into())
                    })?;
                self.put_binding_reference_value(modules, reference, value)?;
            }
            Opcode::DeleteName => {
                let name = constant_string(module, ins.operand);
                let deleted = if let Some(object) = self.with_binding_object(modules, &name)? {
                    delete_property(&object, &Value::string(name.as_str()))
                } else {
                    self.delete_static_name(module, &name)
                };
                self.top().stack.push(Value::boolean(deleted));
            }
            Opcode::DeleteGlobal => {
                let name = match module.constants.get(ins.operand).data() {
                    ValueData::String(s) => s.as_str().to_string(),
                    _ => String::new(),
                };
                if let Some(deleted) = self.delete_dynamic_binding(&name) {
                    self.top().stack.push(Value::boolean(deleted));
                    return Ok(Step::More);
                }
                let deleted = self.delete_global_object_binding(&name);
                self.top().stack.push(Value::boolean(deleted));
            }

            // ---- control flow ----
            Opcode::Jump => {
                self.top().pc = ins.operand as usize;
            }
            Opcode::AbruptJump => {
                let spec =
                    func_ref(module, self.top().func_index).abrupt_jumps[ins.operand as usize];
                // An abrupt completion originating inside a finally replaces
                // the completion that entered that finally.
                self.top().completion = None;
                self.continue_abrupt_jump(spec.target_pc as usize, spec.handler_count)?;
            }
            Opcode::JumpIfTrue => {
                let v = self.top().stack.pop();
                if is_truthy(&v) {
                    self.top().pc = ins.operand as usize;
                }
            }
            Opcode::JumpIfFalse => {
                let v = self.top().stack.pop();
                if is_falsy(&v) {
                    self.top().pc = ins.operand as usize;
                }
            }
            Opcode::JumpIfNullish => {
                let value = self.top().stack.pop();
                if value.is_nullish() {
                    self.top().pc = ins.operand as usize;
                }
            }
            Opcode::Return => {
                let ret = self.frames.last_mut().unwrap().stack.pop();
                // If this return crosses an active `finally`, defer completion:
                // pop the handler (its obligation is now satisfied), install a
                // Return completion and jump to the finally block. The finally's
                // `FinallyEnd` re-runs this logic for any remaining (outer)
                // finally. A `return` inside a `catch` clause is already past
                // the matching `TryEnd`, so only finally handlers still on the
                // stack intercept it (ECMA-262 §14.1.1). Popping the handler
                // here is what lets nested finallies unwind one per block
                // instead of looping on the same one.
                let finally_pc = self
                    .frames
                    .last()
                    .and_then(|f| f.try_stack.last())
                    .and_then(|h| h.finally_pc);
                if let Some(finally_pc) = finally_pc {
                    let frame = self.frames.last_mut().unwrap();
                    frame.try_stack.pop();
                    frame.completion = Some(Completion::Return(ret));
                    frame.pc = finally_pc as usize;
                } else {
                    return self.complete_return(modules, ret);
                }
            }
            Opcode::Throw => {
                let v = self.top().stack.pop();
                return Err(InterpError::Throw(v));
            }
            Opcode::ThrowCallTarget => {
                return Err(InterpError::Throw(
                    crate::builtins::reference_error_value(
                        "Invalid left-hand side in assignment",
                    ),
                ));
            }
            Opcode::TryBegin => {
                let idx = self.top().func_index;
                let spec = func_ref(module, idx).handlers[ins.operand as usize];
                self.top().try_stack.push(crate::frame::ActiveTry {
                    catch_pc: spec.catch_pc,
                    finally_pc: spec.finally_pc,
                });
            }
            Opcode::TryEnd => {
                self.top().try_stack.pop();
            }
            Opcode::FinallyEnd => {
                // Consume the pending completion. An abrupt `throw` (or uncaught
                // exception that crossed the finally) re-raises; an abrupt
                // `return` completes the return, visiting any remaining outer
                // finally first (popping its handler as we enter, exactly as
                // `Opcode::Return` does). With no pending completion the block
                // fell through normally.
                match self.top().completion.take() {
                    Some(Completion::Throw(v)) => return Err(InterpError::Throw(v)),
                    Some(Completion::Return(v)) => {
                        let finally_pc = self
                            .frames
                            .last()
                            .and_then(|f| f.try_stack.last())
                            .and_then(|h| h.finally_pc);
                        if let Some(finally_pc) = finally_pc {
                            let frame = self.frames.last_mut().unwrap();
                            frame.try_stack.pop();
                            frame.completion = Some(Completion::Return(v));
                            frame.pc = finally_pc as usize;
                        } else {
                            return self.complete_return(modules, v);
                        }
                    }
                    Some(Completion::Jump {
                        target_pc,
                        remaining_handlers,
                    }) => {
                        self.continue_abrupt_jump(target_pc, remaining_handlers)?;
                    }
                    None => {}
                }
            }
            Opcode::Yield => {
                let yielded = self.frames.last_mut().unwrap().stack.pop();
                let is_async = self
                    .frames
                    .last()
                    .and_then(|f| f.generator.clone())
                    .is_some_and(|g| g.borrow().is_async);
                if is_async {
                    // AsyncGeneratorYield: await the value. The reaction
                    // completes the active request on fulfillment; the body
                    // stays suspended at the yield until the next request.
                    return self.suspend_generator(
                        modules,
                        yielded,
                        false,
                        SuspendYield::AsyncAwait(
                            js_runtime::value::AsyncGeneratorAwaitSite::YieldValue,
                        ),
                    );
                }
                return self.suspend_generator(modules, yielded, false, SuspendYield::Sync);
            }
            Opcode::YieldStar => return self.step_yield_star(modules),
            Opcode::Await => {
                let awaited = self.top().stack.pop();
                return self.suspend_async_await(modules, awaited, true, AsyncAwaitSite::Plain);
            }
            Opcode::AsyncGeneratorAwaitReturn => {
                let awaited = self.top().stack.pop();
                return self.suspend_generator(
                    modules,
                    awaited,
                    false,
                    SuspendYield::AsyncAwait(
                        js_runtime::value::AsyncGeneratorAwaitSite::ReturnExpression,
                    ),
                );
            }

            // ---- calls ----
            Opcode::Call => {
                let (callee, args) = pop_args(self, ins.operand);
                self.invoke(modules, callee, args, Value::undefined(), false, None)?;
            }
            Opcode::CallWithArgumentList | Opcode::CallDirectEvalWithArgumentList => {
                let arguments = self.top().stack.pop();
                let args = argument_list_values(&arguments)?;
                let callee = self.top().stack.pop();
                let intrinsic_eval = ins.op == Opcode::CallDirectEvalWithArgumentList
                    && self.is_current_realm_eval(&callee);
                if intrinsic_eval {
                    let input = args.into_iter().next().unwrap_or_else(Value::undefined);
                    let site_pc = self.top().pc.saturating_sub(1) as u32;
                    let value = self.eval_value(modules, input, true, Some(site_pc))?;
                    self.top().stack.push(value);
                } else {
                    self.invoke(modules, callee, args, Value::undefined(), false, None)?;
                }
            }
            Opcode::CallDirectEval => {
                let (callee, args) = pop_args(self, ins.operand);
                let intrinsic_eval = self.is_current_realm_eval(&callee);
                if intrinsic_eval {
                    let input = args.into_iter().next().unwrap_or_else(Value::undefined);
                    let site_pc = self.top().pc.saturating_sub(1) as u32;
                    let value = self.eval_value(modules, input, true, Some(site_pc))?;
                    self.top().stack.push(value);
                } else {
                    self.invoke(modules, callee, args, Value::undefined(), false, None)?;
                }
            }
            Opcode::CallMethod => {
                // Stack: [obj, fn, args...]
                let (args, this, callee) = {
                    let n = ins.operand as usize;
                    let frame = self.frames.last_mut().unwrap();
                    let mut a: Vec<Value> = (0..n).map(|_| frame.stack.pop()).collect();
                    a.reverse();
                    let mut callee = frame.stack.pop();
                    let this = frame.stack.pop();
                    // 先在 Ref 存活期间把 receiver 的类上下文 clone 出来再
                    // RefMut callee:`X.call.call(...)` 中 this 与 callee 可以
                    // 是同一个函数,同时持有 Ref + RefMut 会 panic。
                    let receiver_ctx = this.as_function().map(|receiver| {
                        (
                            receiver.private_brands.clone(),
                            receiver.class_field_keys.clone(),
                            receiver.superclass.clone(),
                        )
                    });
                    if let (Some((brands, keys, superclass)), Some(mut target)) =
                        (receiver_ctx, callee.as_function_mut())
                    {
                        for (&class_id, &brand) in &brands {
                            target.private_brands.insert(class_id, brand);
                        }
                        target.class_field_keys = keys;
                        target.superclass = superclass;
                        if matches!(
                            target.name.as_str(),
                            "<class-static-initializer>" | "<class-static-block>"
                        ) {
                            target.home_object = Some(Box::new(this.clone()));
                        }
                    }
                    (a, this, callee)
                };
                self.invoke(modules, callee, args, this, false, None)?;
            }
            Opcode::CallMethodWithArgumentList => {
                let arguments = self.top().stack.pop();
                let args = argument_list_values(&arguments)?;
                let mut callee = self.top().stack.pop();
                let this = self.top().stack.pop();
                inherit_method_context(&this, &mut callee);
                self.invoke(modules, callee, args, this, false, None)?;
            }
            Opcode::PrepareSuperCall => {
                let frame = self.frames.last().expect("active constructor frame");
                let new_target = frame.new_target.clone().ok_or_else(|| {
                    InterpError::Throw(crate::builtins::error_ctor(
                        &Value::undefined(),
                        &[Value::string(
                            "super() called outside a constructor invocation",
                        )],
                        "ReferenceError",
                    ))
                })?;
                let superclass = frame
                    .constructor
                    .as_ref()
                    .and_then(obj_as_object)
                    .and_then(|constructor| constructor.borrow().proto.clone())
                    .unwrap_or_else(Value::null);
                self.top().stack.push(new_target);
                self.top().stack.push(superclass);
            }
            Opcode::CallSuper | Opcode::CallSuperWithArgumentList => {
                let args = if ins.op == Opcode::CallSuperWithArgumentList {
                    let arguments = self.top().stack.pop();
                    argument_list_values(&arguments)?
                } else if ins.operand == u16::MAX {
                    self.frames.last().unwrap().arguments.clone()
                } else {
                    let count = ins.operand as usize;
                    let mut args: Vec<_> = (0..count).map(|_| self.top().stack.pop()).collect();
                    args.reverse();
                    args
                };
                let superclass = self.top().stack.pop();
                let new_target = self.top().stack.pop();
                let derived_constructor = self
                    .frames
                    .last()
                    .and_then(|frame| frame.constructor.clone());
                let super_base = get_property(&superclass, &Value::string("prototype"));
                let result = self.construct_value(modules, superclass, args, new_target)?;
                let effective_this = result.clone();
                // Evaluate `super()` in spec order: Construct may run even on
                // a repeated call, but BindThisValue is one-shot and MUST
                // precede InitializeInstanceElements. Consequently a second
                // `super()` throws before fields run again, while field
                // initializers and arrows invoked from them already observe
                // the initialized derived-constructor `this` binding.
                let this_binding = {
                    let frame = self.frames.last().unwrap();
                    frame
                        .captured_this
                        .as_ref()
                        .unwrap_or(&frame.this_binding)
                        .clone()
                };
                this_binding
                    .initialize(effective_this.clone())
                    .map_err(|_| {
                        InterpError::Throw(crate::builtins::error_ctor(
                            &Value::undefined(),
                            &[Value::string("this binding is already initialized")],
                            "ReferenceError",
                        ))
                    })?;
                {
                    let frame = self.frames.last_mut().unwrap();
                    frame.super_base = Some(super_base);
                    frame.this = effective_this.clone();
                }
                if let Some(constructor) = derived_constructor {
                    self.initialize_instance_elements(modules, &constructor, &effective_this)?;
                }
                let frame = self.frames.last_mut().unwrap();
                frame.stack.push(result);
            }
            Opcode::SetSuperProp => {
                let key = self.top().stack.pop();
                let receiver = self.top().stack.pop();
                let base = self.top().stack.pop();
                let value = self.top().stack.pop();
                // GetValue/PutValue perform ToObject(base) before converting a
                // raw [[ReferencedName]]. A null super base therefore throws
                // before any observable key conversion.
                if base.is_nullish() {
                    return Err(InterpError::Throw(type_error(
                        "cannot set a property through a null super base",
                    )));
                }
                let key = self.to_property_key_value(modules, key)?;
                let wrote = self.set_property_value(modules, &base, &key, value, &receiver)?;
                let strict = {
                    let frame = self.top();
                    func_ref(module, frame.func_index).is_strict
                } || module.is_module;
                if !wrote && strict {
                    return Err(InterpError::Throw(type_error(
                        "super property assignment failed",
                    )));
                }
            }
            Opcode::GetSuperProp => {
                let key = self.top().stack.pop();
                let receiver = self.top().stack.pop();
                let base = self.top().stack.pop();
                if base.is_nullish() {
                    return Err(InterpError::Throw(type_error(
                        "cannot read a property through a null super base",
                    )));
                }
                let converted = self.to_property_key_value(modules, key)?;
                let value = self.get_property_value(modules, &base, &converted, &receiver)?;
                self.top().locals[ins.operand as usize]
                    .set_mutable(converted)
                    .map_err(binding_error_value)?;
                self.top().stack.push(value);
            }
            Opcode::NewObject => {
                let o = js_runtime::object::ObjectData::new_handle();
                o.borrow_mut().proto = self.object_prototype();
                self.top().stack.push(Value::object(o));
            }
            Opcode::NewRegex => {
                // Constant holds exact UTF-16
                // "<pattern-code-unit-length>:<pattern><flags>".
                let combined = match module.constants.get(ins.operand).data() {
                    ValueData::String(s) => s.clone(),
                    _ => js_runtime::value::JsString::default(),
                };
                let colon = combined
                    .code_units()
                    .iter()
                    .position(|unit| *unit == ':' as u16)
                    .ok_or_else(|| {
                        InterpError::Internal("malformed RegExp bytecode constant".into())
                    })?;
                let length = String::from_utf16(&combined.code_units()[..colon]).map_err(|_| {
                    InterpError::Internal("malformed RegExp bytecode length".into())
                })?;
                let pattern_len = length.parse::<usize>().map_err(|_| {
                    InterpError::Internal("malformed RegExp bytecode length".into())
                })?;
                let payload = &combined.code_units()[colon + 1..];
                if pattern_len > payload.len() {
                    return Err(InterpError::Internal(
                        "RegExp bytecode length is out of bounds".into(),
                    ));
                }
                let (pattern, flags) = payload.split_at(pattern_len);
                let value = crate::builtins::regexp_object(
                    js_runtime::value::JsString::from_code_units(pattern.to_vec()),
                    String::from_utf16_lossy(flags),
                    self.regexp_prototype(),
                )?;
                self.top().stack.push(value);
            }
            Opcode::NewArray => {
                let n = ins.operand as usize;
                let mut args: Vec<Value> = (0..n).map(|_| self.top().stack.pop()).collect();
                args.reverse();
                let o = js_runtime::object::ObjectData::new_handle();
                {
                    let mut obj = o.borrow_mut();
                    obj.class = "Array";
                    obj.is_exotic_array = true;
                    obj.proto = self.array_prototype();
                    for (i, v) in args.iter().enumerate() {
                        obj.properties.insert(
                            i.to_string(),
                            js_runtime::object::PropertyDescriptor::data(v.clone()),
                        );
                    }
                    obj.properties.insert(
                        "length".to_string(),
                        js_runtime::object::PropertyDescriptor::data_with(
                            Value::integer(n as i32),
                            // Array `length` is non-enumerable, non-configurable.
                            js_runtime::object::Attribute {
                                writable: true,
                                enumerable: false,
                                configurable: false,
                            },
                        ),
                    );
                }
                self.top().stack.push(Value::object(o));
            }
            Opcode::GetTemplateObject => {
                // The template cache lives in the engine-wide
                // `PersistentVmState`, keyed by
                // `(RealmId, CodeId, function_id, site)`: the same ParseNode
                // executed repeatedly in the SAME realm (a Script run twice, a
                // function called twice) MUST return the same frozen template
                // object (ECMA-262 13.2.8.5 — a per-realm, per-site cache). Two
                // `eval` compilations get distinct `CodeId`s; two modules in a
                // graph get distinct `CodeId`s (each module's bytecode is
                // registered separately at graph load) — so templates never
                // collide across compilations or modules. Two realms sharing
                // the SAME `CodeId` are split by `RealmId`, so a template
                // object never leaks across realms. `function_id` is widened to
                // `u32`: a `u16` slot would truncate past 65 535 functions and
                // collide function N with function N mod 65536.
                let (code_id, func_index) = {
                    let frame = self.top();
                    (frame.code_id(), frame.func_index)
                };
                let key = (self.realm_id, code_id, func_index as u32, ins.operand);
                // Bind the cache lookup to a local so the persistent `Ref` is
                // dropped at the end of this statement — otherwise NLL keeps it
                // alive across the `else`/`None` branch and the subsequent
                // `borrow_mut` trips "RefCell already borrowed".
                let cached = self.persistent.borrow().get_template(key);
                let value = match cached {
                    Some(value) => value,
                    None => {
                        let site =
                            &func_ref(module, func_index).template_sites[ins.operand as usize];
                        let value = create_template_object(site);
                        self.persistent
                            .borrow_mut()
                            .insert_template(key, value.clone());
                        value
                    }
                };
                self.top().stack.push(value);
            }
            Opcode::GetImportMeta => {
                let value = self.get_import_meta_value()?;
                self.top().stack.push(value);
            }
            Opcode::GetProp => {
                let key = self.top().stack.pop();
                let obj = self.top().stack.pop();
                // A null/undefined base raises TypeError BEFORE ToPropertyKey
                // (the member-access ToObject check precedes property-key
                // conversion), so `null[{ toString(){ throw 'x' } }]` throws
                // TypeError, not the conversion throw.
                if obj.is_nullish() {
                    return Err(InterpError::Throw(type_error(
                        "Cannot read properties of null or undefined (reading property)",
                    )));
                }
                let key = self.to_property_key_value(modules, key)?;
                let value = self.get_property_value(modules, &obj, &key, &obj)?;
                self.top().stack.push(value);
            }
            Opcode::SetProp | Opcode::SetPropStrict => {
                // Stack: [..., value, obj, key] (key on top). Pops key, obj,
                // value; the compiler keeps the assignment result via a
                // preceding `Dup` of the value.
                let key = self.top().stack.pop();
                let obj = self.top().stack.pop();
                let value = self.top().stack.pop();
                // A null/undefined base throws TypeError BEFORE ToPropertyKey
                // (the reference's null-base check precedes key conversion), so
                // `null[k] = v` throws regardless of strictness and never
                // observes the key's conversion.
                if obj.is_nullish() {
                    return Err(InterpError::Throw(type_error(
                        "Cannot set properties of null or undefined (setting property)",
                    )));
                }
                let key = self.to_property_key_value(modules, key)?;
                // A failed property write throws TypeError ONLY in strict mode;
                // sloppy assignment silently no-ops (ECMA-262 6.2.4.5 PutValue:
                // strict → [[Set]] false throws, sloppy → returns false).
                let strict = ins.op == Opcode::SetPropStrict
                    || {
                        let frame = self.top();
                        let f = func_ref(module, frame.func_index);
                        f.is_strict
                    }
                    || module.is_module;
                // PutValue on a primitive-base Reference performs [[Set]] on
                // ToObject(base), but preserves the original primitive as the
                // receiver. This lets inherited setters / Proxy traps observe
                // the write while preventing creation of a property on the
                // ephemeral wrapper itself.
                let target = self.to_object(&obj)?;
                if !self.set_property_value(modules, &target, &key, value, &obj)? && strict {
                    return Err(InterpError::Throw(type_error("property assignment failed")));
                }
            }
            Opcode::GetMemberRef => {
                // Compound member read: null-check the base, ToPropertyKey the
                // key ONCE (stashing the converted key back into the operand
                // local), then read. The matching write is a later `SetProp`
                // that reloads this key; ToPropertyKey is idempotent on an
                // already-converted key, so the user conversion runs once.
                let key = self.top().stack.pop();
                let obj = self.top().stack.pop();
                if obj.is_nullish() {
                    return Err(InterpError::Throw(type_error(
                        "Cannot read properties of null or undefined (reading property)",
                    )));
                }
                let converted = self.to_property_key_value(modules, key)?;
                let value = self.get_property_value(modules, &obj, &converted, &obj)?;
                self.top().locals[ins.operand as usize]
                    .set_mutable(converted)
                    .map_err(binding_error_value)?;
                self.top().stack.push(value);
            }
            Opcode::PrepareMemberRef => {
                // Resolve a member Reference's key ahead of a later Get/Set:
                // pop the key, null-check the base (left on the stack below it),
                // ToPropertyKey the key ONCE into the operand local. The base
                // stays on the stack; a later `SetProp` reuses the stashed key
                // (ToPropertyKey is idempotent on an already-converted key, so
                // the user conversion runs exactly once, here).
                let key = self.top().stack.pop();
                let base = self.top().stack.peek().clone();
                if base.is_nullish() {
                    return Err(InterpError::Throw(type_error(
                        "Cannot read properties of null or undefined (preparing property key)",
                    )));
                }
                let converted = self.to_property_key_value(modules, key)?;
                self.top().locals[ins.operand as usize]
                    .set_mutable(converted)
                    .map_err(binding_error_value)?;
            }
            Opcode::DefineDataProperty
            | Opcode::DefineObjectPropertyNamed
            | Opcode::DefineMethod
            | Opcode::DefineObjectMethod => {
                let key = self.top().stack.pop();
                let key = self.to_property_key_value(modules, key)?;
                let object = self.top().stack.pop();
                let mut value = self.top().stack.pop();
                self.ensure_deferred_namespace_for_key(modules, &object, &key)?;
                let handle = obj_as_object(&object).cloned().ok_or_else(|| {
                    InterpError::Throw(type_error("class element base is not an object"))
                })?;
                if matches!(ins.op, Opcode::DefineMethod | Opcode::DefineObjectMethod) {
                    if let Some(mut function) = value.as_function_mut() {
                        function.home_object = Some(Box::new(object.clone()));
                    }
                }
                // MethodDefinition's SetFunctionName with the runtime key: a
                // computed method key names the closure after the computed
                // key, even a Symbol (`[namedSym]() {}` -> `"[test262]"`).
                if matches!(ins.op, Opcode::DefineMethod | Opcode::DefineObjectMethod)
                    && value
                        .as_function()
                        .map(|f| f.name.is_empty())
                        .unwrap_or(false)
                {
                    set_function_name_from_key(&mut value, &key);
                }
                // Object-literal property values: an anonymous function value
                // under a computed key is named after the key at runtime.
                if ins.op == Opcode::DefineObjectPropertyNamed
                    && value
                        .as_function()
                        .map(|f| f.name.is_empty())
                        .unwrap_or(false)
                {
                    set_function_name_from_key(&mut value, &key);
                }
                let descriptor = PropertyDescriptor::Data {
                    value,
                    attr: js_runtime::object::Attribute {
                        writable: true,
                        enumerable: matches!(
                            ins.op,
                            Opcode::DefineDataProperty
                                | Opcode::DefineObjectPropertyNamed
                                | Opcode::DefineObjectMethod
                        ),
                        configurable: true,
                    },
                };
                let proxy = self.active_proxy(&object)?;
                let defined = if let Some(proxy) = proxy {
                    let trap = self.get_property_value(
                        modules,
                        &proxy.handler,
                        &Value::string("defineProperty"),
                        &proxy.handler,
                    )?;
                    if trap.is_nullish() {
                        let target = obj_as_object(&proxy.target).cloned().ok_or_else(|| {
                            InterpError::Internal("Proxy target is not an object".into())
                        })?;
                        define_own_property(&target, &key, descriptor)
                    } else if trap.is_function() {
                        let descriptor_value = property_descriptor_value(&descriptor);
                        is_truthy(&self.call_value(
                            modules,
                            trap,
                            vec![proxy.target, key.clone(), descriptor_value],
                            proxy.handler,
                        )?)
                    } else {
                        return Err(InterpError::Throw(type_error(
                            "Proxy defineProperty trap is not callable",
                        )));
                    }
                } else {
                    define_own_property(&handle, &key, descriptor)
                };
                if !defined {
                    return Err(InterpError::Throw(type_error(
                        "class element property cannot be defined",
                    )));
                }
            }
            Opcode::SetObjectPrototype => {
                let prototype = self.top().stack.pop();
                let object = self.top().stack.pop();
                if prototype.is_null() || obj_as_object(&prototype).is_some() {
                    let handle = obj_as_object(&object).ok_or_else(|| {
                        InterpError::Internal("SetObjectPrototype target is not an object".into())
                    })?;
                    handle.borrow_mut().proto = Some(prototype);
                }
            }
            Opcode::DefineGetter
            | Opcode::DefineSetter
            | Opcode::DefineObjectGetter
            | Opcode::DefineObjectSetter => {
                let key = self.top().stack.pop();
                let key = self.to_property_key_value(modules, key)?;
                let object = self.top().stack.pop();
                let mut function = self.top().stack.pop();
                if let Some(mut callable) = function.as_function_mut() {
                    callable.home_object = Some(Box::new(object.clone()));
                }
                let getter = matches!(ins.op, Opcode::DefineGetter | Opcode::DefineObjectGetter);
                let enumerable = matches!(
                    ins.op,
                    Opcode::DefineObjectGetter | Opcode::DefineObjectSetter
                );
                // Accessor MethodDefinition assigns the "get "/"set " prefix +
                // runtime key as the closure name (computed accessor keys).
                if function
                    .as_function()
                    .map(|f| f.name.is_empty())
                    .unwrap_or(false)
                {
                    let prefix = if getter { "get " } else { "set " };
                    set_class_element_name(&mut function, &key, prefix);
                }
                if !define_accessor(&object, &key, function, getter, enumerable) {
                    return Err(InterpError::Throw(type_error(
                        "accessor property cannot be defined",
                    )));
                }
            }
            Opcode::GetPrivate => {
                let object = self.top().stack.pop();
                let private_name = self.private_name(module, ins.operand)?;
                let descriptor = obj_as_object(&object)
                    .and_then(|object| object.borrow().private_elements.get(&private_name).cloned())
                    .ok_or_else(|| {
                        InterpError::Throw(type_error(
                            "private member is not declared on this object",
                        ))
                    })?;
                let value = match descriptor {
                    PropertyDescriptor::Data { value, .. } => value,
                    PropertyDescriptor::Accessor { get, .. } => match get {
                        Some(getter) => {
                            self.call_value(modules, getter, Vec::new(), object.clone())?
                        }
                        None => {
                            return Err(InterpError::Throw(type_error(
                                "private accessor has no getter",
                            )))
                        }
                    },
                };
                self.top().stack.push(value);
            }
            Opcode::SetPrivate => {
                let object = self.top().stack.pop();
                let value = self.top().stack.pop();
                let private_name = self.private_name(module, ins.operand)?;
                let handle = obj_as_object(&object).cloned().ok_or_else(|| {
                    InterpError::Throw(type_error("private member base is not an object"))
                })?;
                let descriptor = handle
                    .borrow()
                    .private_elements
                    .get(&private_name)
                    .cloned()
                    .ok_or_else(|| {
                        InterpError::Throw(type_error(
                            "private member is not declared on this object",
                        ))
                    })?;
                match descriptor {
                    PropertyDescriptor::Data { attr, .. } if attr.writable => {
                        handle
                            .borrow_mut()
                            .private_elements
                            .insert(private_name, PropertyDescriptor::Data { value, attr });
                    }
                    PropertyDescriptor::Accessor {
                        set: Some(setter), ..
                    } => {
                        self.call_value(modules, setter, vec![value], object)?;
                    }
                    _ => {
                        return Err(InterpError::Throw(type_error(
                            "private member is not writable",
                        )))
                    }
                }
            }
            Opcode::DefinePrivate
            | Opcode::DefinePrivateMethod
            | Opcode::DefinePrivateGetter
            | Opcode::DefinePrivateSetter
            | Opcode::DefinePrivateMethodTemplate
            | Opcode::DefinePrivateGetterTemplate
            | Opcode::DefinePrivateSetterTemplate => {
                let object = self.top().stack.pop();
                let mut value = self.top().stack.pop();
                let private_name = self.private_name(module, ins.operand)?;
                if ins.op != Opcode::DefinePrivate {
                    let home_object = if matches!(
                        ins.op,
                        Opcode::DefinePrivateMethodTemplate
                            | Opcode::DefinePrivateGetterTemplate
                            | Opcode::DefinePrivateSetterTemplate
                    ) {
                        get_property(&object, &Value::string("prototype"))
                    } else {
                        object.clone()
                    };
                    if let Some(mut function) = value.as_function_mut() {
                        function.home_object = Some(Box::new(home_object));
                    }
                }
                define_private_element(&object, private_name, value, ins.op)?;
            }
            Opcode::PrivateIn => {
                let object = self.top().stack.pop();
                let private_name = self.private_name(module, ins.operand)?;
                let handle = obj_as_object(&object).ok_or_else(|| {
                    InterpError::Throw(type_error(
                        "right-hand side of private `in` is not an object",
                    ))
                })?;
                let present = handle.borrow().private_elements.contains_key(&private_name);
                self.top().stack.push(Value::boolean(present));
            }
            Opcode::CopyDataProperties => {
                // Frozen contract: `[target, source, excluded] -> [target]`.
                // `excluded` is an Array of already-selected Property Keys
                // (object-rest) or an empty Array (object spread). The
                // implementation lives on the Interpreter itself so it can route
                // Get/[[GetOwnProperty]]/[[OwnPropertyKeys]] through the
                // observable property pipeline (accessor getters + Proxy traps).
                let excluded_array = self.top().stack.pop();
                let source = self.top().stack.pop();
                let target = self.top().stack.pop();
                let excluded = argument_list_values(&excluded_array).map_err(|mut e| {
                    // argument_list_values surfaces an Internal error; keep the
                    // shape but the caller is responsible for producing a real
                    // Array, so downgrade only the message clarity.
                    if matches!(e, InterpError::Internal(_)) {
                        e = InterpError::Internal(
                            "CopyDataProperties exclusion operand is not an Array".into(),
                        );
                    }
                    e
                })?;
                self.copy_data_properties(modules, &target, &source, &excluded)?;
                self.top().stack.push(target);
            }
            Opcode::DeleteProp | Opcode::DeletePropStrict => {
                let key = self.top().stack.pop();
                let object = self.top().stack.pop();
                // A null/undefined base throws TypeError BEFORE ToPropertyKey
                // (the reference's null-base check precedes key conversion), so
                // `delete null[k]` throws and never converts the key.
                if object.is_nullish() {
                    return Err(InterpError::Throw(type_error(
                        "Cannot delete properties of null or undefined (deleting property)",
                    )));
                }
                let key = self.to_property_key_value(modules, key)?;
                self.ensure_deferred_namespace_for_key(modules, &object, &key)?;
                // Strict delete semantics are driven by the CURRENT function's
                // strictness (a `"use strict"` directive may appear in a sloppy
                // module's function body), not by the module's strictness alone.
                let strict = ins.op == Opcode::DeletePropStrict
                    || {
                        let frame = self.top();
                        let f = func_ref(module, frame.func_index);
                        f.is_strict
                    }
                    || module.is_module;
                let deleted = self.delete_property_value(modules, &object, &key)?;
                if strict && !deleted {
                    return Err(InterpError::Throw(type_error(
                        "Cannot delete property: property is non-configurable",
                    )));
                }
                self.top().stack.push(Value::boolean(deleted));
            }
            Opcode::DeleteSuperProp => {
                let _key = self.top().stack.pop();
                let _receiver = self.top().stack.pop();
                let _base = self.top().stack.pop();
                return Err(InterpError::Throw(crate::builtins::error_ctor(
                    &Value::undefined(),
                    &[Value::string("cannot delete a super property")],
                    "ReferenceError",
                )));
            }
            Opcode::New | Opcode::NewWithArgumentList => {
                let (callee, args) = if ins.op == Opcode::NewWithArgumentList {
                    let arguments = self.top().stack.pop();
                    let args = argument_list_values(&arguments)?;
                    let callee = self.top().stack.pop();
                    (callee, args)
                } else {
                    pop_args(self, ins.operand)
                };
                let value = self.construct_value(modules, callee.clone(), args, callee)?;
                self.top().stack.push(value);
            }
            Opcode::DynamicImport | Opcode::DynamicImportSource | Opcode::DynamicImportDefer => {
                // The source expression was evaluated for side effects; its
                // value (the runtime specifier) is popped only to keep the stack
                // balanced. Resolution uses the request INDEX carried by the
                // opcode, which encodes the full ModuleRequest (specifier +
                // phase + attributes) — so two imports of the same specifier
                // with different attributes resolve to distinct records. A
                // sentinel index (`u16::MAX`, non-literal source) or an index
                // with no host resolution yields "unresolved".
                let options = self.top().stack.pop();
                let source = self.top().stack.pop();
                let promise = crate::builtins::promise_pending(self);
                let specifier = match self
                    .to_primitive(modules, source, ToPrimitiveHint::String)
                    .and_then(|primitive| to_string_of_primitive(&primitive))
                {
                    Ok(specifier) => specifier,
                    Err(InterpError::Throw(reason)) => {
                        crate::builtins::reject_promise(self, promise.clone(), reason);
                        self.top().stack.push(Value::object(promise));
                        return Ok(Step::More);
                    }
                    Err(error @ InterpError::Internal(_)) => return Err(error),
                };
                let attributes = match self.dynamic_import_attributes(modules, options) {
                    Ok(attributes) => attributes,
                    Err(InterpError::Throw(reason)) => {
                        crate::builtins::reject_promise(self, promise.clone(), reason);
                        self.top().stack.push(Value::object(promise));
                        return Ok(Step::More);
                    }
                    Err(error @ InterpError::Internal(_)) => return Err(error),
                };
                let phase = match ins.op {
                    Opcode::DynamicImport => js_syntax::ImportPhase::Eval,
                    Opcode::DynamicImportSource => js_syntax::ImportPhase::Source,
                    Opcode::DynamicImportDefer => js_syntax::ImportPhase::Defer,
                    _ => unreachable!(),
                };
                let request_index = ins.operand as usize;
                // Dynamic import needs the active host graph to look up the
                // request's resolution. A frame with `graph_slot = None`
                // (Script/eval, or a module function that escaped its graph and
                // is now invoked with that graph gone) has no host graph to
                // query — reject the import explicitly rather than aliasing
                // another graph's slot 0.
                let resolution = match self.top().graph_slot {
                    Some(module_index) => self
                        .dynamic_imports
                        .as_ref()
                        .and_then(|modules| modules.get(module_index))
                        .and_then(|requests| requests.get(request_index))
                        .cloned()
                        .map(Some)
                        .unwrap_or(None),
                    None => self
                        .script_dynamic_imports
                        .as_ref()
                        .and_then(|requests| requests.get(request_index))
                        .cloned()
                        .map(Some)
                        .unwrap_or(None),
                };
                let referrer = self.top().graph_slot;
                self.dynamic_import_requests
                    .push_back(DynamicImportRequest {
                        resolution,
                        specifier,
                        phase,
                        attributes,
                        referrer,
                        promise: promise.clone(),
                    });
                self.top().stack.push(Value::object(promise));
            }

            Opcode::LogicalAnd | Opcode::LogicalOr | Opcode::NullishCoal => {
                return Err(InterpError::Internal(format!(
                    "opcode {:?} not implemented yet (lowered to runtime calls)",
                    ins.op
                )));
            }
        }
        Ok(Step::More)
    }

    /// Short-hand for the currently executing frame.
    fn top(&mut self) -> &mut CallFrame {
        self.frames.last_mut().unwrap()
    }

    /// ECMA-262 9.1.4.3 AddDisposableResource. Records the value on top of the
    /// stack as a disposable resource in the innermost
    /// [`DisposableScope`](js_runtime::value::DisposableScope), reading its
    /// dispose method via GetDisposeMethod.
    ///
    /// - `using x = null/undefined` (sync): records nothing — the binding is a
    ///   no-op, no dispose method is read (`using-allows-null-initializer`).
    /// - `await using x = null/undefined` (async): STILL records a resource
    ///   with `method: None` so scope exit performs `Await(undefined)`
    ///   (`await-using-implies-await-if-evaluated`).
    /// - Otherwise: read `@@asyncDispose` (async) with fallback `@@dispose`
    ///   (async when `@@asyncDispose` is null/undefined), or `@@dispose`
    ///   (sync); a non-callable method throws TypeError.
    ///
    /// Returns `None` for a no-op sync null/undefined; otherwise the record
    /// (with `method: None` for the async-null case).
    fn add_disposable_resource(
        &mut self,
        modules: &BytecodeGraph<'_>,
        resource: &Value,
        kind: js_runtime::value::DisposeKind,
    ) -> Result<Option<js_runtime::value::DisposableResourceRecord>, InterpError> {
        if resource.is_nullish() && matches!(kind, js_runtime::value::DisposeKind::Sync) {
            return Ok(None);
        }
        let is_async_null = resource.is_nullish();
        if is_async_null {
            // `await using x = null/undefined`: record an async resource with no
            // method and NO property read — scope exit still performs
            // `Await(undefined)`. Reading `null`'s @@asyncDispose would throw.
            return Ok(Some(js_runtime::value::DisposableResourceRecord {
                resource: Value::undefined(),
                method: None,
                kind,
            }));
        }
        let dispose = Value::symbol(js_runtime::value::JsSymbol::dispose());
        let async_dispose = Value::symbol(js_runtime::value::JsSymbol::async_dispose());
        let mut method = Value::undefined();
        // An async `await using` that found only a SYNCHRONOUS `@@dispose` (no
        // `@@asyncDispose`). Per GetDisposeMethod such a disposer is called but
        // its return value is NOT awaited; a synchronous throw still rejects the
        // async disposal state machine. The method is wrapped in an internal
        // native (`SYNC_DISPOSE_FALLBACK`) so `dispose_scope` can distinguish
        // it from a genuine `@@asyncDispose` and apply the no-await semantics.
        let mut sync_fallback = false;
        if matches!(kind, js_runtime::value::DisposeKind::Async) {
            // `await using` reads @@asyncDispose first, then falls back to
            // @@dispose when it is absent or null.
            method = self.get_property_value(modules, resource, &async_dispose, resource)?;
        }
        if method.is_nullish() {
            method = self.get_property_value(modules, resource, &dispose, resource)?;
            if !method.is_nullish() && matches!(kind, js_runtime::value::DisposeKind::Async) {
                sync_fallback = true;
            }
        }
        // CreateDisposableResource: a non-null resource whose dispose method
        // resolves to `undefined` throws TypeError (`throws-if-initializer-
        // missing-Symbol.dispose`). The ONLY record allowed a missing method is
        // the async null/undefined case (`await using x = null` still performs
        // `Await(undefined)` at scope exit).
        let method = if method.is_nullish() {
            if is_async_null {
                None
            } else {
                return Err(InterpError::Throw(type_error(
                    "object lacks a disposable capability (Symbol.dispose / Symbol.asyncDispose)",
                )));
            }
        } else {
            if method.as_function().is_none() {
                return Err(InterpError::Throw(type_error(
                    "dispose method is not callable",
                )));
            }
            if sync_fallback {
                // Wrap the sync disposer so disposal calls it without awaiting
                // its return value (see SYNC_DISPOSE_FALLBACK). The disposer is
                // carried as the wrapper's single bound argument.
                let mut wrapper =
                    js_runtime::value::JsFunction::new("<sync-dispose-fallback>", 0, 0);
                wrapper.native = Some(crate::builtins::id::SYNC_DISPOSE_FALLBACK);
                wrapper.bound_args = vec![method];
                Some(Value::function(wrapper))
            } else {
                Some(method)
            }
        };
        Ok(Some(js_runtime::value::DisposableResourceRecord {
            resource: if is_async_null {
                Value::undefined()
            } else {
                resource.clone()
            },
            method,
            kind,
        }))
    }

    /// ECMA-262 9.1.4.2 DisposeResources (scope exit). Pops and releases the
    /// innermost disposable scope in LIFO order. A `kind: Async` resource
    /// performs `Await(result)` before the next disposer (suspending the frame
    /// if the result is pending — handled via the shared async continuation
    /// machinery). Any pending completion (`return`/`throw`/`break`/`continue`)
    /// recorded in [`CallFrame::pending_control`] is applied after the
    /// disposers run; a disposer error while one is pending aggregates into
    /// `%SuppressedError%` (7B-5).
    fn dispose_scope(&mut self, modules: &BytecodeGraph<'_>) -> Result<Step, InterpError> {
        // 7B.1 frozen entry contract: a normal fall-through (no pending abrupt
        // completion) is a `fallthrough` disposal; `return`/`throw`/`break`/
        // `continue` arrive with `pending_control` set by the compiler. The
        // pending completion is captured ONCE here so a suspended async
        // disposer can carry it across the continuation.
        let mut pending_fallthrough = self.top().pending_control.take().is_none();
        // A resumed disposal carries its in-flight state (remaining records,
        // aggregation chain, pending completion) on the frame — consume it
        // instead of starting fresh, so no resource is lost across an async
        // disposer suspension.
        let mut accumulated: Option<Value>;
        let mut resources: Vec<js_runtime::value::DisposableResourceRecord>;
        if let Some(cont) = self.top().dispose_continuation.take() {
            accumulated = cont.accumulated;
            resources = cont.remaining;
            // The continuation captured the true pending completion and
            // fallthrough at suspension time. Restore them so a SECOND async
            // disposer suspension re-captures the same pending state (the
            // replayed entry above saw `pending_control == None` because the
            // first suspension consumed it).
            pending_fallthrough = cont.fallthrough;
            if let Some(pending) = cont.pending {
                self.top().pending_control = Some(pending);
            }
            // A rejected async disposer left its reason in `completion` (set by
            // `resume_async_continuation`). Seed the aggregation chain with it
            // if no prior error is accumulated yet, so the sequence "throws"
            // exactly once even when earlier disposers all succeeded. A pending
            // `return` completion is left in place for `FinallyEnd` to complete
            // once the disposers finish (Round 7B.1.1: explicit `return` must
            // survive a disposable scope, including across an async-disposer
            // suspension).
            match self.top().completion.take() {
                Some(js_runtime::value::Completion::Throw(v)) => {
                    accumulated = match accumulated {
                        Some(prev) => Some(crate::builtins::make_suppressed_error(v, prev)),
                        None => Some(v),
                    };
                }
                Some(other) => {
                    self.top().completion = Some(other);
                }
                None => {}
            }
        } else {
            let scope = self
                .top()
                .disposable_scopes
                .pop()
                .expect("DisposeResources outside a DisposableScope");
            if scope.resources.is_empty() {
                // No resources to dispose. A pending `throw` (e.g. a rejected
                // async disposer that left its reason in `completion`) surfaces
                // immediately; a pending `return` MUST be preserved on the
                // frame so the trailing `FinallyEnd` completes it — taking the
                // completion and only matching `Throw` would silently swallow
                // `using x = null; return v;` (Round 7B.1.2). Neither pending
                // control nor disposer error is set, so `resume_after_disposal`
                // just continues.
                match self.top().completion.take() {
                    Some(js_runtime::value::Completion::Throw(v)) => {
                        return Err(InterpError::Throw(v));
                    }
                    Some(other) => {
                        self.top().completion = Some(other);
                    }
                    None => {}
                }
                return self.resume_after_disposal(modules, None);
            }
            resources = scope.resources;
            // A pending `throw` crossing this scope (from the finally mechanism)
            // seeds the aggregation chain — the newest disposer error wraps it.
            // A pending `return` is preserved on the frame so `FinallyEnd`
            // completes it after the disposers run; consuming it here would
            // silently swallow an explicit `return` inside a `using` scope.
            accumulated = match self.top().completion.take() {
                Some(js_runtime::value::Completion::Throw(prev)) => Some(prev),
                Some(other) => {
                    self.top().completion = Some(other);
                    None
                }
                None => None,
            };
        }
        while let Some(record) = resources.pop() {
            // An async resource must `Await` its disposer result BEFORE the
            // next resource disposes. A `kind: Async` resource with no method
            // (async `using x = null`) still awaits `undefined`.
            if matches!(record.kind, js_runtime::value::DisposeKind::Async) {
                // A disposer that throws SYNCHRONOUSLY must not abort the
                // remaining resources (ECMA-262 DisposeResources): the error is
                // aggregated into the chain and the next resource still
                // disposes. Mirror the sync branch — catch the throw, seed
                // `accumulated`, and CONTINUE the loop (the `?` would have
                // dropped the not-yet-released remainder).
                let value = match &record.method {
                    Some(method) => {
                        let result = self.call_value(
                            modules,
                            method.clone(),
                            Vec::new(),
                            record.resource.clone(),
                        );
                        match result {
                            Ok(value) => value,
                            Err(InterpError::Throw(v)) => {
                                accumulated = Some(match accumulated.take() {
                                    Some(prev) => crate::builtins::make_suppressed_error(v, prev),
                                    None => v,
                                });
                                continue;
                            }
                            Err(other) => return Err(other),
                        }
                    }
                    None => Value::undefined(),
                };
                // Await the disposer's result before the next resource. The
                // not-yet-released remainder is carried in the continuation
                // (`DisposeContinuation::remaining`); the resumed `dispose_scope`
                // consumes it directly.
                let awaited = crate::builtins::promise_resolved(self, modules, value)?;
                if self.frames.len() == 1 && self.top().func_index == 0 {
                    // Top-level await (module body): suspend the whole module.
                    // Carry the in-flight disposal state on the frame and rewind
                    // the pc so the resumed `DisposeResources` continues the
                    // sequence (aggregating rejections into `%SuppressedError%`)
                    // rather than skipping the remaining resources. The frame
                    // survives module suspension intact, so `dispose_continuation`
                    // is preserved until the replayed entry consumes it.
                    self.top().pc = self.top().pc.saturating_sub(1);
                    self.top().dispose_continuation = Some(DisposeContinuation {
                        remaining: std::mem::take(&mut resources),
                        accumulated,
                        pending: self.top().pending_control.take(),
                        fallthrough: pending_fallthrough,
                        awaiting: true,
                    });
                    return Ok(Step::Suspend(AwaitSuspend {
                        awaited,
                        push_result: false,
                        site: AsyncAwaitSite::Plain,
                    }));
                }
                // Await inside an async function: register a reaction and let
                // the shared continuation resume the frame when the promise
                // settles. The caller must observe the async function's promise
                // (exactly like `Opcode::Await`), so it can `.then` it.
                let result_promise = self
                    .top()
                    .async_generator_promise
                    .clone()
                    .or_else(|| self.top().async_promise.clone())
                    .ok_or_else(|| {
                        InterpError::Internal("await using outside an async function".into())
                    })?;
                let await_id = self.next_async_continuation;
                self.next_async_continuation += 1;
                // Replay the `DisposeResources` instruction on resume (the step
                // loop already advanced the pc past it), so the pushed-back
                // remainder scope is disposed.
                self.top().pc = self.top().pc.saturating_sub(1);
                let mut frame = self.frames.pop().expect("async disposer frame");
                let pending = frame.pending_control.take();
                self.suspended_async.insert(
                    await_id,
                    AsyncContinuation {
                        frame,
                        push_result: false,
                        dispose: Some(DisposeContinuation {
                            remaining: std::mem::take(&mut resources),
                            accumulated,
                            pending,
                            fallthrough: pending_fallthrough,
                            awaiting: true,
                        }),
                        site: AsyncAwaitSite::Plain,
                    },
                );
                crate::builtins::register_await_reaction(self, &awaited, await_id)?;
                if let Some(caller) = self.frames.last_mut() {
                    caller.stack.push(Value::object(result_promise));
                }
                return Ok(Step::More);
            }
            let Some(method) = record.method else {
                continue;
            };
            // A disposer throwing does NOT stop the loop (ECMA-262
            // DisposeResources): the remaining resources are still disposed and
            // each new error is aggregated over the current one as
            // `%SuppressedError% { error: new, suppressed: current }`.
            let result = self.call_value(modules, method, Vec::new(), record.resource.clone());
            let Err(e) = result else {
                continue;
            };
            let v = match e {
                InterpError::Throw(v) => v,
                other => return Err(other),
            };
            // This disposer threw: wrap the accumulated error (the pending throw
            // or an earlier disposer error) as `suppressed`.
            accumulated = Some(match accumulated.take() {
                Some(prev) => crate::builtins::make_suppressed_error(v, prev),
                None => v,
            });
        }
        self.resume_after_disposal(modules, accumulated)
    }

    /// Apply any pending control-flow after a scope's disposers ran (or after
    /// an async disposer error), then continue dispatch. A disposer error
    /// becomes the thrown value (or, when a pending completion already exists,
    /// the base of a `%SuppressedError%` — aggregated in 7B-5).
    fn resume_after_disposal(
        &mut self,
        _modules: &BytecodeGraph<'_>,
        disposer_error: Option<Value>,
    ) -> Result<Step, InterpError> {
        let pending = self.top().pending_control.take();
        // An abrupt completion crossing MORE than one scope must keep disposing
        // the outer scopes before finally completing/escaping.
        if pending.is_some() && !self.top().disposable_scopes.is_empty() {
            self.top().pending_control = pending;
            return self.dispose_scope(_modules);
        }
        match (pending, disposer_error) {
            // Normal flow, no error: keep running.
            (None, None) => Ok(Step::More),
            (None, Some(v)) => {
                // A disposer threw with no `pending_control`, but a throw
                // crossing the scope may be pending in the finally mechanism
                // (`frame.completion`). Aggregate it into `%SuppressedError%`
                // so the original throw is preserved as `suppressed`.
                if let Some(js_runtime::value::Completion::Throw(prev)) =
                    self.top().completion.take()
                {
                    let suppressed = crate::builtins::make_suppressed_error(v, prev);
                    Err(InterpError::Throw(suppressed))
                } else {
                    Err(InterpError::Throw(v))
                }
            }
            (Some(pending), None) => match pending {
                js_runtime::value::PendingControl::Return(v) => self.complete_return(_modules, v),
                js_runtime::value::PendingControl::Throw(v) => Err(InterpError::Throw(v)),
                js_runtime::value::PendingControl::Jump { target_pc } => {
                    self.top().pc = target_pc;
                    Ok(Step::More)
                }
            },
            (Some(pending), Some(v)) => {
                // A disposer threw while a completion was pending: aggregate
                // into `%SuppressedError%` (ECMA-262 DisposeResources step 1.b.i).
                // The new disposer error is `error`; the pending completion is
                // `suppressed` (itself possibly a SuppressedError, chaining).
                match pending {
                    js_runtime::value::PendingControl::Throw(prev) => {
                        let suppressed = crate::builtins::make_suppressed_error(v, prev);
                        Err(InterpError::Throw(suppressed))
                    }
                    // A pending return/break is superseded by the disposer error.
                    _ => Err(InterpError::Throw(v)),
                }
            }
        }
    }

    /// Finish a `return ret;` whose value is already off the stack: pop the
    /// frame and route the result back to the caller. Handles every flavour of
    /// frame — generator body (wrap in `{value, done:true}`), async function
    /// (resolve its promise), `new` (substitute `this` for non-object results),
    /// and plain script/function (push to caller or top-level Done).
    ///
    /// Continue a break/continue completion across exactly the protected
    /// regions recorded by the compiler. Catch-only handlers are discarded;
    /// the first finally is entered and carries the remaining count. When the
    /// count reaches zero the jump lands without disturbing outer handlers.
    fn continue_abrupt_jump(
        &mut self,
        target_pc: usize,
        mut remaining_handlers: u16,
    ) -> Result<(), InterpError> {
        while remaining_handlers > 0 {
            let handler = self.top().try_stack.pop().ok_or_else(|| {
                InterpError::Internal("abrupt jump crosses more handlers than are active".into())
            })?;
            remaining_handlers -= 1;
            if let Some(finally_pc) = handler.finally_pc {
                let frame = self.top();
                frame.completion = Some(Completion::Jump {
                    target_pc,
                    remaining_handlers,
                });
                frame.pc = finally_pc as usize;
                return Ok(());
            }
        }
        let frame = self.top();
        frame.completion = None;
        frame.pc = target_pc;
        Ok(())
    }

    /// This is shared by `Opcode::Return` and the `Return` arm of `FinallyEnd`
    /// so an abrupt return that crosses a `finally` produces the same effects
    /// as a direct return.
    fn complete_return(
        &mut self,
        modules: &BytecodeGraph<'_>,
        ret: Value,
    ) -> Result<Step, InterpError> {
        let (
            was_construct,
            was_derived_construct,
            this_obj,
            this_binding,
            gen,
            async_generator_promise,
            async_promise,
        ) = {
            let f = self.frames.last().expect("frame returning");
            (
                f.is_construct,
                f.is_construct && f.superclass.is_some(),
                f.this.clone(),
                f.this_binding.clone(),
                f.generator.clone(),
                f.async_generator_promise.clone(),
                f.async_promise.clone(),
            )
        };
        // A generator body completing: mark done, return {value, done:true}.
        if let Some(g) = gen {
            {
                let mut state = g.borrow_mut();
                state.done = true;
                state.executing = false;
            }
            self.frames.pop();
            if let Some(promise) = async_generator_promise {
                crate::builtins::fulfill_promise(self, promise.clone(), iter_result(ret, true));
                self.take_active_request(&g);
                self.finish_async_generator_request(g);
                if self.frames.is_empty() {
                    return Ok(Step::Done(Value::object(promise)));
                }
                self.top().stack.push(Value::object(promise));
                return Ok(Step::More);
            }
            if self.frames.is_empty() {
                return Ok(Step::Done(Value::undefined()));
            }
            self.top().stack.push(iter_result(ret, true));
            return Ok(Step::More);
        }
        if self.frames.len() == 1 {
            // Drain pending PromiseJobs when the TOP-LEVEL frame returns — but
            // ONLY for a classic Script/eval frame (no Module Record). A module
            // top-level return is handled by the engine evaluation driver: it
            // transitions the module to `Evaluated` (`complete_module`) and THEN
            // drains jobs in its own loop, so a reaction queued during the
            // module body (e.g. by a promise a deferred namespace read observes)
            // sees the module as `Evaluated`. Draining here for a module would
            // run those reactions before the `Evaluated` transition, leaking an
            // `EvaluatingAsync` status to spec code that must see `Evaluated`.
            let is_script_top_level = self
                .frames
                .last()
                .map_or(true, |frame| frame.module_instance.is_none());
            if is_script_top_level {
                self.drain_jobs(modules)?;
            }
        }
        self.frames.pop();
        let ret = if was_derived_construct && !ret.is_object() {
            if ret.is_undefined() {
                this_binding.get().map_err(binding_error_value)?
            } else {
                return Err(InterpError::Throw(type_error(
                    "derived constructor returned a non-object value",
                )));
            }
        } else if was_construct && !ret.is_object() {
            this_obj
        } else if let Some(promise) = async_promise {
            crate::builtins::resolve_promise(self, modules, promise.clone(), ret)?;
            Value::object(promise)
        } else {
            ret
        };
        if self.frames.is_empty() {
            return Ok(Step::Done(ret));
        }
        self.top().stack.push(ret);
        Ok(Step::More)
    }

    /// Clear the active request (draining its promise from `active_request`)
    /// and, if another request is queued, start it. Returns the drained
    /// promise (the one that is being settled by the caller).
    fn take_active_request(
        &mut self,
        generator: &Gc<GeneratorState>,
    ) -> Option<js_runtime::object::JsObject> {
        let mut state = generator.borrow_mut();
        let async_state = state.async_state.as_mut().expect("async generator state");
        async_state.active_request.take().map(|r| r.promise)
    }

    fn complete_generator_request(&mut self, value: Value) -> Result<Step, InterpError> {
        let (generator, promise) = {
            let frame = self.frames.last().expect("generator frame");
            (
                frame.generator.clone().expect("generator frame owner"),
                frame.async_generator_promise.clone(),
            )
        };
        {
            let mut state = generator.borrow_mut();
            state.done = true;
            state.executing = false;
            state.delegate = None;
        }
        self.frames.pop();
        if let Some(promise) = promise {
            crate::builtins::fulfill_promise(self, promise.clone(), iter_result(value, true));
            self.take_active_request(&generator);
            self.finish_async_generator_request(generator);
            let result = Value::object(promise);
            if self.frames.is_empty() {
                Ok(Step::Done(result))
            } else {
                self.top().stack.push(result);
                Ok(Step::More)
            }
        } else if self.frames.is_empty() {
            Ok(Step::Done(Value::undefined()))
        } else {
            self.top().stack.push(iter_result(value, true));
            Ok(Step::More)
        }
    }

    /// Checkin a frame that just finished a generator's parameter prologue
    /// back into a suspended-start state: copy the initialized locals / `this`
    /// / upvalues into `gen`, set `pc` to `prologue_end` (the body entry), and
    /// pop the frame. Unlike [`Self::suspend_generator`] this does NOT await
    /// (there is no yield value) and leaves `started` false so the first
    /// `.next()` runs the body from `prologue_end`.
    fn checkin_generator_start(&mut self, gen: Gc<GeneratorState>, prologue_end: usize) {
        let frame = self.frames.pop().expect("generator prologue frame");
        let mut state = gen.borrow_mut();
        state.pc = prologue_end;
        state.locals = frame.locals;
        state.stack = Vec::new();
        state.upvalues = frame.upvalues;
        state.dynamic_environment = frame.dynamic_environment;
        state.outer_dynamic_environments = frame.outer_dynamic_environments;
        state.with_environments = frame.with_environments;
        state.binding_references = frame.binding_references;
        state.statement_completion = frame.statement_completion;
        state.private_brands = frame.private_brands;
        state.private_environment_stack = frame.private_environment_stack;
        state.this = frame.this;
        state.captured_this = frame.captured_this;
        state.home_object = frame.home_object;
        state.reject_eval_arguments = frame.reject_eval_arguments;
        state.try_stack = Vec::new();
        state.pending_completion = None;
        state.done = false;
        state.executing = false;
        state.started = false;
    }

    fn suspend_generator(
        &mut self,
        modules: &BytecodeGraph<'_>,
        yielded: Value,
        repeat_current_instruction: bool,
        suspend: SuspendYield,
    ) -> Result<Step, InterpError> {
        let (
            generator,
            promise,
            pc,
            locals,
            stack,
            upvalues,
            dynamic_environment,
            outer_dynamic_environments,
            with_environments,
            binding_references,
            statement_completion,
            private_brands,
            private_environment_stack,
            this,
            captured_this,
            try_stack,
            pending_completion,
            disposable_scopes,
            pending_control,
        ) = {
            let frame = self.frames.last_mut().expect("generator frame");
            let generator = frame.generator.clone().expect("generator frame owner");
            if repeat_current_instruction {
                frame.pc = frame.pc.saturating_sub(1);
            }
            let depth = frame.stack.depth();
            let mut stack: Vec<Value> = (0..depth).map(|_| frame.stack.pop()).collect();
            stack.reverse();
            (
                generator,
                frame.async_generator_promise.clone(),
                frame.pc,
                std::mem::take(&mut frame.locals),
                stack,
                std::mem::take(&mut frame.upvalues),
                frame.dynamic_environment.clone(),
                std::mem::take(&mut frame.outer_dynamic_environments),
                std::mem::take(&mut frame.with_environments),
                std::mem::take(&mut frame.binding_references),
                frame.statement_completion.take(),
                std::mem::take(&mut frame.private_brands),
                std::mem::take(&mut frame.private_environment_stack),
                frame.this.clone(),
                frame.captured_this.take(),
                std::mem::take(&mut frame.try_stack),
                frame.completion.take(),
                std::mem::take(&mut frame.disposable_scopes),
                frame.pending_control.take(),
            )
        };
        {
            let mut state = generator.borrow_mut();
            state.pc = pc;
            state.locals = locals;
            state.stack = stack;
            state.upvalues = upvalues;
            state.dynamic_environment = dynamic_environment;
            state.outer_dynamic_environments = outer_dynamic_environments;
            state.with_environments = with_environments;
            state.binding_references = binding_references;
            state.statement_completion = statement_completion;
            state.private_brands = private_brands;
            state.private_environment_stack = private_environment_stack;
            state.this = this;
            state.captured_this = captured_this;
            state.try_stack = try_stack
                .into_iter()
                .map(|handler| GeneratorTryState {
                    catch_pc: handler.catch_pc,
                    finally_pc: handler.finally_pc,
                })
                .collect();
            state.pending_completion = pending_completion;
            state.disposable_scopes = disposable_scopes;
            state.pending_control = pending_control;
            state.done = false;
            state.executing = false;
        }
        self.frames.pop();
        match suspend {
            SuspendYield::Sync => {
                if self.frames.is_empty() {
                    return Ok(Step::Done(Value::undefined()));
                }
                self.top().stack.push(iter_result(yielded, false));
                Ok(Step::More)
            }
            SuspendYield::SyncDelegate => {
                if self.frames.is_empty() {
                    return Ok(Step::Done(Value::undefined()));
                }
                self.top().stack.push(yielded);
                Ok(Step::More)
            }
            SuspendYield::AsyncForward => {
                // Async `yield*` value forward: resolve the active request with
                // `{value, done:false}` VERBATIM (never awaited). The request
                // promise is owned by `active_request`; drain it, settle, and
                // finish.
                let promise = promise.expect("async generator forward without request promise");
                crate::builtins::fulfill_promise(
                    self,
                    promise.clone(),
                    iter_result(yielded, false),
                );
                self.take_active_request(&generator);
                self.finish_async_generator_request(generator);
                if let Some(caller) = self.frames.last_mut() {
                    caller.stack.push(Value::object(promise));
                    return Ok(Step::More);
                }
                Ok(Step::Done(Value::object(promise)))
            }
            SuspendYield::AsyncAwait(site) => {
                let promise = promise.expect("async generator await without request promise");
                // Wrap the awaited value in a Promise (AsyncGeneratorYield step
                // 8 Await) and register a reaction. `promise_resolved` settles a
                // non-promise value synchronously, in which case the reaction is
                // enqueued and will fire through the microtask queue — ALL
                // awaits go through a Promise job, never a synchronous fallback.
                let awaited = crate::builtins::promise_resolved(self, modules, yielded)?;
                let await_id = self.next_async_continuation;
                self.next_async_continuation += 1;
                {
                    let mut state = generator.borrow_mut();
                    let async_state = state
                        .async_state
                        .as_mut()
                        .expect("async generator suspend without state");
                    debug_assert!(
                        async_state.active_request.is_some(),
                        "async generator suspends with no active request"
                    );
                    debug_assert!(
                        async_state.await_site.is_none(),
                        "async generator suspended twice without resuming"
                    );
                    async_state.await_site = Some(site);
                }
                self.suspended_async_generators.insert(
                    await_id,
                    AsyncGeneratorAwaitContinuation {
                        generator: generator.clone(),
                    },
                );
                crate::builtins::register_await_reaction(self, &awaited, await_id)?;
                // Leave the active request promise pending — the reaction
                // completes it. Push the request promise to the caller.
                if let Some(caller) = self.frames.last_mut() {
                    caller.stack.push(Value::object(promise));
                }
                Ok(Step::More)
            }
        }
    }

    /// Enter (or re-enter) the `yield*` state machine. For an async generator,
    /// delegate `next()` results and async-from-sync `.value`s are AWAITED:
    /// when the promise is pending the generator suspends at the await-site and
    /// the reaction resumes it (no re-calling the delegate method).
    fn step_yield_star(&mut self, modules: &BytecodeGraph<'_>) -> Result<Step, InterpError> {
        let generator = self
            .frames
            .last()
            .and_then(|frame| frame.generator.clone())
            .expect("`yield*` outside a generator frame");
        let is_async = generator.borrow().is_async;

        if generator.borrow().delegate.is_none() {
            let iterable = self.top().stack.pop();
            let delegate = self.get_iterator_record(modules, iterable, is_async)?;
            generator.borrow_mut().delegate = Some(delegate);
        }

        // Re-entry after a suspended async await: `await_site` records where we
        // stopped, and the settled value/reason was injected by the reaction
        // (for a `DelegateResult`/`DelegateValue` it is in `yield_star_value`).
        if let Some(site) = self.take_yield_star_site(&generator) {
            return self.resume_yield_star_site(modules, generator, site);
        }

        let (kind, received) = self
            .top()
            .generator_resume
            .take()
            .unwrap_or((GeneratorResumeKind::Next, Value::undefined()));
        // NOTE: do not `await received` here. For an async generator the
        // `.return(v)` / `.throw(v)` argument is already awaited by
        // GeneratorStart before this resume reaches the body; awaiting it again
        // yields a pending Promise with no host continuation (test262 marks
        // those INCOMPLETE).

        let delegate = generator
            .borrow()
            .delegate
            .clone()
            .expect("yield* iterator record");
        let result = match kind {
            GeneratorResumeKind::Next => self.call_iterator_method(
                modules,
                &delegate.iterator,
                delegate.next_method.clone(),
                received,
            )?,
            GeneratorResumeKind::Throw => {
                let method =
                    self.get_optional_method(modules, &delegate.iterator, Value::string("throw"))?;
                let Some(method) = method else {
                    if let Some(return_method) = self.get_optional_method(
                        modules,
                        &delegate.iterator,
                        Value::string("return"),
                    )? {
                        let close_result = self.call_value(
                            modules,
                            return_method,
                            Vec::new(),
                            delegate.iterator.clone(),
                        )?;
                        // ECMA-262 yield* step 13: await the close result
                        // (it may be a Promise for an async iterator). ALL
                        // awaits go through a Promise job — even an
                        // already-settled result is resumed by a reaction, never
                        // read synchronously in the current call stack. The
                        // CloseResult site makes the resume validate the result
                        // and continue the no-throw-method error path.
                        if is_async {
                            return self.suspend_yield_star_await(
                                modules,
                                close_result,
                                js_runtime::value::AsyncGeneratorAwaitSite::CloseResult {
                                    resume_kind: kind,
                                },
                            );
                        }
                        if !close_result.is_object() {
                            return Err(InterpError::Throw(type_error(
                                "iterator return result is not an object",
                            )));
                        }
                    }
                    return Err(InterpError::Throw(type_error(
                        "iterator does not provide a throw method",
                    )));
                };
                self.call_iterator_method(modules, &delegate.iterator, method, received)?
            }
            GeneratorResumeKind::Return => {
                let method =
                    self.get_optional_method(modules, &delegate.iterator, Value::string("return"))?;
                let Some(method) = method else {
                    // ECMA-262 yield* step 7.c.iii: with no `return` method, an
                    // async generator first AWAITS the received value, then
                    // completes with it (yield-star-return-missing-value-is-awaited).
                    // The await goes through a Promise job unconditionally; the
                    // ReturnValue site makes the resume complete the generator.
                    if is_async {
                        return self.suspend_yield_star_await(
                            modules,
                            received,
                            js_runtime::value::AsyncGeneratorAwaitSite::ReturnValue,
                        );
                    }
                    generator.borrow_mut().delegate = None;
                    return self.route_generator_return(received);
                };
                self.call_iterator_method(modules, &delegate.iterator, method, received)?
            }
        };

        // Await the delegate's `next()`/`throw()`/`return()` result for an
        // async (non-async-from-sync) delegate (ECMA-262 yield* step 6.a.ii).
        // The await ALWAYS goes through a Promise job — even an already-settled
        // result is resumed by a reaction, so the `done`/`value` getters fire
        // in a microtask, never synchronously in the current call stack. The
        // `DelegateResult` site makes the resume re-read the result WITHOUT
        // re-calling the delegate method.
        if is_async && !delegate.async_from_sync {
            return self.suspend_yield_star_await(
                modules,
                result,
                js_runtime::value::AsyncGeneratorAwaitSite::DelegateResult { resume_kind: kind },
            );
        }
        if !result.is_object() {
            return Err(InterpError::Throw(type_error(
                "iterator result is not an object",
            )));
        }
        let done = self.get_property_value(modules, &result, &Value::string("done"), &result)?;
        let done = is_truthy(&done);
        if !done && !is_async {
            return self.suspend_generator(modules, result, true, SuspendYield::SyncDelegate);
        }
        let value = self.get_property_value(modules, &result, &Value::string("value"), &result)?;
        if is_async && delegate.async_from_sync {
            // ECMA-262 yield* step 6.a.iv.2.b (done) / the received-completion
            // path (not done): the async-from-sync VALUE is awaited — ALWAYS
            // through a Promise job, even when it is a plain value or an
            // already-settled promise. The `DelegateValue` site carries `done`
            // so the resume knows whether to complete (done) or forward.
            return self.suspend_yield_star_await(
                modules,
                value,
                js_runtime::value::AsyncGeneratorAwaitSite::DelegateValue {
                    done,
                    resume_kind: kind,
                },
            );
        }

        if done {
            generator.borrow_mut().delegate = None;
            if kind == GeneratorResumeKind::Return {
                self.route_generator_return(value)
            } else {
                self.top().stack.push(value);
                Ok(Step::More)
            }
        } else {
            // `yield*` forwards the inner result's value VERBATIM (no await):
            // sync generators push it to the caller; async generators resolve
            // the active request with it.
            if is_async {
                return self.suspend_generator(modules, value, true, SuspendYield::AsyncForward);
            }
            self.suspend_generator(modules, value, true, SuspendYield::Sync)
        }
    }

    /// Apply a Return completion delivered to a suspended generator. Catch-only
    /// records do not intercept return; the first enclosing finally does. Its
    /// `FinallyEnd` will continue the same completion through any outer finally
    /// before the generator is completed.
    fn route_generator_return(&mut self, value: Value) -> Result<Step, InterpError> {
        while let Some(handler) = self.top().try_stack.pop() {
            if let Some(finally_pc) = handler.finally_pc {
                let frame = self.top();
                frame.completion = Some(Completion::Return(value));
                frame.pc = finally_pc as usize;
                return Ok(Step::More);
            }
        }
        self.complete_generator_request(value)
    }

    /// Take the suspended yield* await-site off the generator, along with the
    /// settled value the reaction injected.
    /// Take the suspended yield* await-site off the generator, if it is a
    /// delegate/close site (a plain `yield` await-site, `YieldValue`, never
    /// reaches `step_yield_star` — the consumer resumes past the `Yield`
    /// opcode). Non-delegate sites are restored untouched.
    fn take_yield_star_site(
        &mut self,
        generator: &Gc<GeneratorState>,
    ) -> Option<js_runtime::value::AsyncGeneratorAwaitSite> {
        let mut state = generator.borrow_mut();
        let async_state = state.async_state.as_mut()?;
        let site = async_state.await_site.take()?;
        match &site {
            js_runtime::value::AsyncGeneratorAwaitSite::DelegateResult { .. }
            | js_runtime::value::AsyncGeneratorAwaitSite::DelegateValue { .. }
            | js_runtime::value::AsyncGeneratorAwaitSite::CloseResult { .. } => Some(site),
            _ => {
                async_state.await_site = Some(site);
                None
            }
        }
    }

    /// Suspend an async generator `yield*` at an await-site. `value` is the
    /// await target (NOT yet a promise — `suspend_generator`'s `AsyncAwait`
    /// wraps it via `PromiseResolve`, which is exactly ECMA-262 Await on a
    /// value: a plain value resolves to an already-fulfilled promise whose
    /// reaction is enqueued). `site` records where the body stopped.
    /// `repeat = true` rewinds pc to the `YieldStar` instruction so the
    /// reaction resume re-enters `step_yield_star`, which consumes the site
    /// (the delegate method is NOT re-called). The active request promise stays
    /// pending — the reaction completes it.
    fn suspend_yield_star_await(
        &mut self,
        modules: &BytecodeGraph<'_>,
        value: Value,
        site: js_runtime::value::AsyncGeneratorAwaitSite,
    ) -> Result<Step, InterpError> {
        self.suspend_generator(modules, value, true, SuspendYield::AsyncAwait(site))
    }

    /// Resume a `yield*` after a delegate-await reaction. The await-site tells
    /// us where the body stopped; the settled value was pushed onto the frame
    /// stack by the reaction resume. No re-await happens here — the value is
    /// ALREADY settled (that is why the reaction fired). The delegate method is
    /// never re-called.
    fn resume_yield_star_site(
        &mut self,
        modules: &BytecodeGraph<'_>,
        generator: Gc<GeneratorState>,
        site: js_runtime::value::AsyncGeneratorAwaitSite,
    ) -> Result<Step, InterpError> {
        let kind = match &site {
            js_runtime::value::AsyncGeneratorAwaitSite::DelegateResult { resume_kind }
            | js_runtime::value::AsyncGeneratorAwaitSite::DelegateValue { resume_kind, .. }
            | js_runtime::value::AsyncGeneratorAwaitSite::CloseResult { resume_kind } => {
                *resume_kind
            }
            _ => {
                return Err(InterpError::Internal(
                    "unexpected yield* resume site".into(),
                ))
            }
        };
        let value = self.top().stack.pop();
        let is_async = generator.borrow().is_async;
        match site {
            js_runtime::value::AsyncGeneratorAwaitSite::DelegateResult { .. } => {
                // The awaited delegate `next()` result. Read `done`/`value`
                // now (this IS the microtask — the getters fire here, not in
                // the caller's call stack).
                if !value.is_object() {
                    return Err(InterpError::Throw(type_error(
                        "iterator result is not an object",
                    )));
                }
                let done =
                    self.get_property_value(modules, &value, &Value::string("done"), &value)?;
                let done = is_truthy(&done);
                let val =
                    self.get_property_value(modules, &value, &Value::string("value"), &value)?;
                if done {
                    generator.borrow_mut().delegate = None;
                    if kind == GeneratorResumeKind::Return {
                        return self.complete_generator_request(val);
                    }
                    self.top().stack.push(val);
                    Ok(Step::More)
                } else {
                    // Forward the value verbatim (no await).
                    if is_async {
                        return self.suspend_generator(
                            modules,
                            val,
                            true,
                            SuspendYield::AsyncForward,
                        );
                    }
                    self.suspend_generator(modules, val, true, SuspendYield::Sync)
                }
            }
            js_runtime::value::AsyncGeneratorAwaitSite::DelegateValue { done, .. } => {
                // The awaited async-from-sync value is already settled. `done`
                // (carried from the sync result) tells us whether the delegate
                // is exhausted — it is the AUTHORITATIVE completion signal,
                // independent of the resume kind:
                //   - `done`: the `yield*` expression produces this value and
                //     the BODY resumes after it. For a `Return` resume the
                //     generator completes with the value; for a normal `Next`
                //     the value is pushed onto the frame stack so the body
                //     continues.
                //   - not done: the value is yielded verbatim (even for a
                //     `.return(v)` whose return-result reports done:false — the
                //     yield* loop keeps running) and the loop continues on the
                //     next request; the delegate is KEPT so the next request's
                //     `step_yield_star` calls `next` again.
                if done {
                    generator.borrow_mut().delegate = None;
                    if kind == GeneratorResumeKind::Return {
                        return self.complete_generator_request(value);
                    }
                    self.top().stack.push(value);
                    return Ok(Step::More);
                }
                if is_async {
                    return self.suspend_generator(
                        modules,
                        value,
                        true,
                        SuspendYield::AsyncForward,
                    );
                }
                self.suspend_generator(modules, value, true, SuspendYield::Sync)
            }
            js_runtime::value::AsyncGeneratorAwaitSite::CloseResult { .. } => {
                // Awaited the close (return()) result during a `.throw()` with
                // no throw method. Validate it is an object, then continue the
                // original "iterator does not provide a throw method" error.
                if !value.is_object() {
                    return Err(InterpError::Throw(type_error(
                        "iterator return result is not an object",
                    )));
                }
                Err(InterpError::Throw(type_error(
                    "iterator does not provide a throw method",
                )))
            }
            _ => unreachable!(),
        }
    }

    pub(crate) fn get_iterator_record(
        &mut self,
        modules: &BytecodeGraph<'_>,
        iterable: Value,
        is_async: bool,
    ) -> Result<IteratorRecord, InterpError> {
        // ECMA-262 GetIterator / GetIteratorFromMethod. The `Symbol.iterator`
        // (or `Symbol.asyncIterator`) lookup is fully observable: there is no
        // intrinsic fast path keyed on the value being an Array or String. A
        // user override on the value or its prototype chain is honoured; an
        // absent or non-callable method yields a TypeError ("not iterable").
        // Realm bootstrap installs `%ArrayPrototype%[@@iterator]` /
        // `%StringPrototype%[@@iterator]` so ordinary arrays and strings remain
        // iterable; deleting that builtin makes them correctly non-iterable.
        if let ValueData::Generator(inner, _) = iterable.data() {
            let inner_is_async = inner.borrow().is_async;
            if !is_async && inner_is_async {
                return Err(InterpError::Throw(type_error(
                    "value is not synchronously iterable",
                )));
            }
            // A generator object is its own iterator (its `next`/`return`/
            // `throw` are exposed as bound native methods), so we do not call
            // `Symbol.iterator` on it.
            let iterator = iterable.clone();
            let next_method =
                self.get_property_value(modules, &iterator, &Value::string("next"), &iterator)?;
            return Ok(IteratorRecord {
                iterator,
                next_method,
                done: false,
                async_from_sync: is_async && !inner_is_async,
            });
        }

        // null/undefined are not iterable: raise the spec-shaped TypeError.
        // A primitive STRING is boxed via ToObject and its wrapper is then
        // linked to the realm's `%StringPrototype%`, so `Symbol.iterator`
        // resolves through the proper prototype chain (the @@iterator builtin
        // lives on `%StringPrototype%`, not `%ObjectPrototype%`) and the string
        // iterator combines valid surrogate pairs while preserving lone
        // surrogates. Other primitives (number/boolean/symbol/
        // bigint) are left unboxed: they have no `@@iterator`, so the method
        // lookup raises "not iterable" directly (a catchable TypeError, matching
        // `assert.throws(TypeError, () => [,] = true)`).
        if matches!(iterable.data(), ValueData::Null | ValueData::Undefined) {
            return Err(InterpError::Throw(type_error("value is not iterable")));
        }
        let iterable = match iterable.data() {
            ValueData::Object(_) | ValueData::Function(..) | ValueData::Generator(_, _) => iterable,
            ValueData::String(_) => {
                // `to_object` boxes the string and links it to
                // `%StringPrototype%` (its wrapper `[[Prototype]]`).
                crate::builtins::to_object(&iterable, &self.ctx.realm.borrow())?
            }
            _ => iterable,
        };

        let (method, async_from_sync) = if is_async {
            match self.get_optional_method(
                modules,
                &iterable,
                Value::symbol(js_runtime::value::JsSymbol::async_iterator()),
            )? {
                Some(method) => (method, false),
                None => (
                    self.get_required_method(
                        modules,
                        &iterable,
                        Value::symbol(js_runtime::value::JsSymbol::iterator()),
                    )?,
                    true,
                ),
            }
        } else {
            (
                self.get_required_method(
                    modules,
                    &iterable,
                    Value::symbol(js_runtime::value::JsSymbol::iterator()),
                )?,
                false,
            )
        };
        let iterator = self.call_value(modules, method, Vec::new(), iterable)?;
        if !iterator.is_object() {
            return Err(InterpError::Throw(type_error(
                "iterator method returned a non-object",
            )));
        }
        let next_method =
            self.get_property_value(modules, &iterator, &Value::string("next"), &iterator)?;
        Ok(IteratorRecord {
            iterator,
            next_method,
            done: false,
            async_from_sync,
        })
    }

    /// Collect a synchronous iterable when `@@iterator` is present, otherwise
    /// return `None` so callers can perform their spec-defined array-like
    /// fallback. Iterator acquisition and every `next`/`done`/`value` read are
    /// observable; an abrupt value read closes the iterator before propagating.
    pub(crate) fn iterable_to_list_if_present(
        &mut self,
        modules: &BytecodeGraph<'_>,
        iterable: Value,
    ) -> Result<Option<Vec<Value>>, InterpError> {
        self.iterable_to_mapped_list_if_present(modules, iterable, None)
    }

    /// Array.from's iterable path. Mapping is deliberately interleaved with
    /// IteratorStep/IteratorValue so an abrupt mapper closes even an infinite
    /// iterator immediately; collecting first would never reach the mapper.
    pub(crate) fn iterable_to_mapped_list_if_present(
        &mut self,
        modules: &BytecodeGraph<'_>,
        iterable: Value,
        mapping: Option<(Value, Value)>,
    ) -> Result<Option<Vec<Value>>, InterpError> {
        let Some(method) = self.get_optional_method(
            modules,
            &iterable,
            Value::symbol(js_runtime::value::JsSymbol::iterator()),
        )?
        else {
            return Ok(None);
        };
        let iterator = self.call_value(modules, method, Vec::new(), iterable)?;
        if !iterator.is_object() {
            return Err(InterpError::Throw(type_error(
                "iterator method returned a non-object",
            )));
        }
        let next_method =
            self.get_property_value(modules, &iterator, &Value::string("next"), &iterator)?;
        let record = iterator_record_value(IteratorRecord {
            iterator,
            next_method,
            done: false,
            async_from_sync: false,
        });
        let mut values = Vec::new();
        loop {
            let result = match self.iterator_step(modules, &record) {
                Ok(Some(result)) => result,
                Ok(None) => return Ok(Some(values)),
                Err(error) => {
                    self.iterator_close_on_abrupt(modules, &record);
                    return Err(error);
                }
            };
            let mut value = match self.iterator_value(modules, &result) {
                Ok(value) => value,
                Err(error) => {
                    self.iterator_close_on_abrupt(modules, &record);
                    return Err(error);
                }
            };
            if let Some((mapper, this_arg)) = &mapping {
                value = match self.call_value(
                    modules,
                    mapper.clone(),
                    vec![value, Value::number(values.len() as f64)],
                    this_arg.clone(),
                ) {
                    Ok(value) => value,
                    Err(error) => {
                        self.iterator_close_on_abrupt(modules, &record);
                        return Err(error);
                    }
                };
            }
            values.push(value);
        }
    }

    /// ECMA-262 IteratorToList for a required synchronous iterable. Unlike the
    /// optional array-like helper above, an absent `@@iterator` is a TypeError.
    /// Every abrupt completion after iterator acquisition closes the iterator
    /// while preserving the original completion.
    pub(crate) fn iterable_to_list(
        &mut self,
        modules: &BytecodeGraph<'_>,
        iterable: Value,
    ) -> Result<Vec<Value>, InterpError> {
        let record = self.get_iterator_record(modules, iterable, false)?;
        let record = iterator_record_value(record);
        let mut values = Vec::new();
        loop {
            let result = match self.iterator_step(modules, &record) {
                Ok(Some(result)) => result,
                Ok(None) => return Ok(values),
                Err(error) => {
                    self.iterator_close_on_abrupt(modules, &record);
                    return Err(error);
                }
            };
            match self.iterator_value(modules, &result) {
                Ok(value) => values.push(value),
                Err(error) => {
                    self.iterator_close_on_abrupt(modules, &record);
                    return Err(error);
                }
            }
        }
    }

    /// ECMA-262 PerformPromiseAll for the intrinsic `%Promise%` constructor.
    /// Iteration, PromiseResolve and reaction registration are interleaved in
    /// source order; any abrupt completion after iterator acquisition closes
    /// the iterator and rejects the already-created result capability.
    pub(crate) fn perform_promise_all(
        &mut self,
        modules: &BytecodeGraph<'_>,
        constructor: Value,
        iterable: Value,
    ) -> Result<Value, InterpError> {
        use js_runtime::object::{PromiseAllResolveElement, PromiseAllResolveState};

        let (result, capability_resolve, capability_reject) =
            crate::builtins::new_promise_capability(self, modules, &constructor)?;
        let promise_resolve = match self.get_property_value(
            modules,
            &constructor,
            &Value::string("resolve"),
            &constructor,
        ) {
            Ok(resolve) if self.is_callable_value(&resolve)? => resolve,
            Ok(_) => {
                let reason = type_error("Promise constructor resolve is not callable");
                self.call_value(modules, capability_reject, vec![reason], Value::undefined())?;
                return Ok(result);
            }
            Err(InterpError::Throw(reason)) => {
                self.call_value(modules, capability_reject, vec![reason], Value::undefined())?;
                return Ok(result);
            }
            Err(error) => return Err(error),
        };
        let iterator = match self.get_iterator_record(modules, iterable, false) {
            Ok(iterator) => iterator_record_value(iterator),
            Err(InterpError::Throw(reason)) => {
                self.call_value(modules, capability_reject, vec![reason], Value::undefined())?;
                return Ok(result);
            }
            Err(error) => return Err(error),
        };
        let aggregate = Rc::new(RefCell::new(PromiseAllResolveState {
            values: Vec::new(),
            already_called: Vec::new(),
            remaining: 1,
            resolve: capability_resolve,
        }));

        let reject_abrupt = |this: &mut Self, reason: Value| -> Result<Value, InterpError> {
            this.iterator_close_on_abrupt(modules, &iterator);
            this.call_value(
                modules,
                capability_reject.clone(),
                vec![reason],
                Value::undefined(),
            )?;
            Ok(result.clone())
        };

        loop {
            let next = match self.iterator_step(modules, &iterator) {
                Ok(next) => next,
                Err(InterpError::Throw(reason)) => {
                    return reject_abrupt(self, reason);
                }
                Err(error) => return Err(error),
            };
            let Some(next) = next else {
                let completed = {
                    let mut state = aggregate.borrow_mut();
                    state.remaining = state.remaining.checked_sub(1).ok_or_else(|| {
                        InterpError::Internal("Promise.all remaining count underflowed".into())
                    })?;
                    (state.remaining == 0).then(|| state.values.clone())
                };
                if let Some(values) = completed {
                    let array = make_array(values, self.array_prototype());
                    if let Err(error) = self.call_value(
                        modules,
                        aggregate.borrow().resolve.clone(),
                        vec![array],
                        Value::undefined(),
                    ) {
                        match error {
                            InterpError::Throw(reason) => {
                                self.call_value(
                                    modules,
                                    capability_reject.clone(),
                                    vec![reason],
                                    Value::undefined(),
                                )?;
                            }
                            error => return Err(error),
                        }
                    }
                }
                return Ok(result);
            };
            let value = match self.iterator_value(modules, &next) {
                Ok(value) => value,
                Err(InterpError::Throw(reason)) => {
                    // IteratorValue abrupt: mark [[Done]] so the enclosing
                    // cleanup skips `return()` (spec Promise.any/all/allSettled/
                    // race: "If nextValue is an abrupt completion, set
                    // iteratorRecord.[[Done]] to true"). Matches the pinned
                    // Test262 iter-*-err-no-close close-skip semantics.
                    self.mark_iter_done(&iterator);
                    return reject_abrupt(self, reason);
                }
                Err(error) => return Err(error),
            };
            let next_promise = match self.call_value(
                modules,
                promise_resolve.clone(),
                vec![value],
                constructor.clone(),
            ) {
                Ok(promise) => promise,
                Err(InterpError::Throw(reason)) => {
                    return reject_abrupt(self, reason);
                }
                Err(error) => return Err(error),
            };
            let index = {
                let mut state = aggregate.borrow_mut();
                let index = state.values.len();
                state.values.push(Value::undefined());
                state.already_called.push(false);
                state.remaining = state.remaining.checked_add(1).ok_or_else(|| {
                    InterpError::Internal("Promise.all remaining count overflowed".into())
                })?;
                index
            };
            let mut resolve_element = JsFunction::new("", 0, 1);
            resolve_element.native = Some(crate::builtins::id::PROMISE_ALL_RESOLVE_ELEMENT);
            resolve_element
                .object
                .borrow_mut()
                .remove_string_property("prototype");
            resolve_element.object.borrow_mut().proto = self.function_prototype();
            resolve_element.promise_all_resolve = Some(PromiseAllResolveElement {
                state: aggregate.clone(),
                index,
            });
            let then = match self.get_property_value(
                modules,
                &next_promise,
                &Value::string("then"),
                &next_promise,
            ) {
                Ok(then) if self.is_callable_value(&then)? => then,
                Ok(_) => return reject_abrupt(self, type_error("Promise then is not callable")),
                Err(InterpError::Throw(reason)) => return reject_abrupt(self, reason),
                Err(error) => return Err(error),
            };
            if let Err(error) = self.call_value(
                modules,
                then,
                vec![Value::function(resolve_element), capability_reject.clone()],
                next_promise,
            ) {
                match error {
                    InterpError::Throw(reason) => return reject_abrupt(self, reason),
                    error => return Err(error),
                }
            }
        }
    }

    pub(crate) fn perform_promise_all_settled(
        &mut self,
        modules: &BytecodeGraph<'_>,
        constructor: Value,
        iterable: Value,
    ) -> Result<Value, InterpError> {
        use js_runtime::object::{PromiseAllSettledElement, PromiseAllSettledState};

        let (result, capability_resolve, capability_reject) =
            crate::builtins::new_promise_capability(self, modules, &constructor)?;
        let promise_resolve = match self.get_property_value(
            modules,
            &constructor,
            &Value::string("resolve"),
            &constructor,
        ) {
            Ok(resolve) if self.is_callable_value(&resolve)? => resolve,
            Ok(_) => {
                let reason = type_error("Promise constructor resolve is not callable");
                self.call_value(modules, capability_reject, vec![reason], Value::undefined())?;
                return Ok(result);
            }
            Err(InterpError::Throw(reason)) => {
                self.call_value(modules, capability_reject, vec![reason], Value::undefined())?;
                return Ok(result);
            }
            Err(error) => return Err(error),
        };
        let iterator = match self.get_iterator_record(modules, iterable, false) {
            Ok(iterator) => iterator_record_value(iterator),
            Err(InterpError::Throw(reason)) => {
                self.call_value(modules, capability_reject, vec![reason], Value::undefined())?;
                return Ok(result);
            }
            Err(error) => return Err(error),
        };
        let aggregate = Rc::new(RefCell::new(PromiseAllSettledState {
            values: Vec::new(),
            already_called: Vec::new(),
            remaining: 1,
            resolve: capability_resolve,
        }));

        let reject_abrupt = |this: &mut Self, reason: Value| -> Result<Value, InterpError> {
            this.iterator_close_on_abrupt(modules, &iterator);
            this.call_value(
                modules,
                capability_reject.clone(),
                vec![reason],
                Value::undefined(),
            )?;
            Ok(result.clone())
        };

        loop {
            let next = match self.iterator_step(modules, &iterator) {
                Ok(next) => next,
                Err(InterpError::Throw(reason)) => {
                    return reject_abrupt(self, reason);
                }
                Err(error) => return Err(error),
            };
            let Some(next) = next else {
                let completed = {
                    let mut state = aggregate.borrow_mut();
                    state.remaining = state.remaining.checked_sub(1).ok_or_else(|| {
                        InterpError::Internal("Promise.allSettled remaining underflowed".into())
                    })?;
                    (state.remaining == 0).then(|| state.values.clone())
                };
                if let Some(values) = completed {
                    let array = make_array(values, self.array_prototype());
                    if let Err(error) = self.call_value(
                        modules,
                        aggregate.borrow().resolve.clone(),
                        vec![array],
                        Value::undefined(),
                    ) {
                        match error {
                            InterpError::Throw(reason) => {
                                self.call_value(
                                    modules,
                                    capability_reject.clone(),
                                    vec![reason],
                                    Value::undefined(),
                                )?;
                            }
                            error => return Err(error),
                        }
                    }
                }
                return Ok(result);
            };
            let value = match self.iterator_value(modules, &next) {
                Ok(value) => value,
                Err(InterpError::Throw(reason)) => {
                    // IteratorValue abrupt: mark [[Done]] so the enclosing
                    // cleanup skips `return()` (spec Promise.any/all/allSettled/
                    // race: "If nextValue is an abrupt completion, set
                    // iteratorRecord.[[Done]] to true"). Matches the pinned
                    // Test262 iter-*-err-no-close close-skip semantics.
                    self.mark_iter_done(&iterator);
                    return reject_abrupt(self, reason);
                }
                Err(error) => return Err(error),
            };
            let next_promise = match self.call_value(
                modules,
                promise_resolve.clone(),
                vec![value],
                constructor.clone(),
            ) {
                Ok(promise) => promise,
                Err(InterpError::Throw(reason)) => {
                    return reject_abrupt(self, reason);
                }
                Err(error) => return Err(error),
            };
            let index = {
                let mut state = aggregate.borrow_mut();
                let index = state.values.len();
                state.values.push(Value::undefined());
                state.already_called.push(false);
                state.remaining = state.remaining.checked_add(1).ok_or_else(|| {
                    InterpError::Internal("Promise.allSettled remaining overflowed".into())
                })?;
                index
            };
            // Both the resolve AND reject elements settle the shared values list
            // with a {status, value|reason} record; allSettled NEVER rejects early
            // on an element rejection.
            let mut all_settled_resolve = JsFunction::new("", 0, 1);
            all_settled_resolve.native =
                Some(crate::builtins::id::PROMISE_ALL_SETTLED_RESOLVE_ELEMENT);
            all_settled_resolve
                .object
                .borrow_mut()
                .remove_string_property("prototype");
            all_settled_resolve.object.borrow_mut().proto = self.function_prototype();
            all_settled_resolve.promise_all_settled = Some(PromiseAllSettledElement {
                state: aggregate.clone(),
                index,
            });
            let mut reject_element = JsFunction::new("", 0, 1);
            reject_element.native = Some(crate::builtins::id::PROMISE_ALL_SETTLED_REJECT_ELEMENT);
            reject_element
                .object
                .borrow_mut()
                .remove_string_property("prototype");
            reject_element.object.borrow_mut().proto = self.function_prototype();
            reject_element.promise_all_settled = Some(PromiseAllSettledElement {
                state: aggregate.clone(),
                index,
            });
            let then = match self.get_property_value(
                modules,
                &next_promise,
                &Value::string("then"),
                &next_promise,
            ) {
                Ok(then) if self.is_callable_value(&then)? => then,
                Ok(_) => return reject_abrupt(self, type_error("Promise then is not callable")),
                Err(InterpError::Throw(reason)) => return reject_abrupt(self, reason),
                Err(error) => return Err(error),
            };
            if let Err(error) = self.call_value(
                modules,
                then,
                vec![
                    Value::function(all_settled_resolve),
                    Value::function(reject_element),
                ],
                next_promise,
            ) {
                match error {
                    InterpError::Throw(reason) => return reject_abrupt(self, reason),
                    error => return Err(error),
                }
            }
        }
    }

    pub(crate) fn perform_promise_race(
        &mut self,
        modules: &BytecodeGraph<'_>,
        constructor: Value,
        iterable: Value,
    ) -> Result<Value, InterpError> {
        let (result, capability_resolve, capability_reject) =
            crate::builtins::new_promise_capability(self, modules, &constructor)?;
        let promise_resolve = match self.get_property_value(
            modules,
            &constructor,
            &Value::string("resolve"),
            &constructor,
        ) {
            Ok(resolve) if self.is_callable_value(&resolve)? => resolve,
            Ok(_) => {
                let reason = type_error("Promise constructor resolve is not callable");
                self.call_value(modules, capability_reject, vec![reason], Value::undefined())?;
                return Ok(result);
            }
            Err(InterpError::Throw(reason)) => {
                self.call_value(modules, capability_reject, vec![reason], Value::undefined())?;
                return Ok(result);
            }
            Err(error) => return Err(error),
        };
        let iterator = match self.get_iterator_record(modules, iterable, false) {
            Ok(iterator) => iterator_record_value(iterator),
            Err(InterpError::Throw(reason)) => {
                self.call_value(modules, capability_reject, vec![reason], Value::undefined())?;
                return Ok(result);
            }
            Err(error) => return Err(error),
        };
        let reject_abrupt = |this: &mut Self, reason: Value| -> Result<Value, InterpError> {
            this.iterator_close_on_abrupt(modules, &iterator);
            this.call_value(
                modules,
                capability_reject.clone(),
                vec![reason],
                Value::undefined(),
            )?;
            Ok(result.clone())
        };
        loop {
            let next = match self.iterator_step(modules, &iterator) {
                Ok(next) => next,
                Err(InterpError::Throw(reason)) => {
                    return reject_abrupt(self, reason);
                }
                Err(error) => return Err(error),
            };
            let Some(next) = next else {
                return Ok(result);
            };
            let value = match self.iterator_value(modules, &next) {
                Ok(value) => value,
                Err(InterpError::Throw(reason)) => {
                    // IteratorValue abrupt: mark [[Done]] so the enclosing
                    // cleanup skips `return()` (spec Promise.any/all/allSettled/
                    // race: "If nextValue is an abrupt completion, set
                    // iteratorRecord.[[Done]] to true"). Matches the pinned
                    // Test262 iter-*-err-no-close close-skip semantics.
                    self.mark_iter_done(&iterator);
                    return reject_abrupt(self, reason);
                }
                Err(error) => return Err(error),
            };
            let next_promise = match self.call_value(
                modules,
                promise_resolve.clone(),
                vec![value],
                constructor.clone(),
            ) {
                Ok(promise) => promise,
                Err(InterpError::Throw(reason)) => {
                    return reject_abrupt(self, reason);
                }
                Err(error) => return Err(error),
            };
            let then = match self.get_property_value(
                modules,
                &next_promise,
                &Value::string("then"),
                &next_promise,
            ) {
                Ok(then) if self.is_callable_value(&then)? => then,
                Ok(_) => return reject_abrupt(self, type_error("Promise then is not callable")),
                Err(InterpError::Throw(reason)) => return reject_abrupt(self, reason),
                Err(error) => return Err(error),
            };
            if let Err(error) = self.call_value(
                modules,
                then,
                vec![capability_resolve.clone(), capability_reject.clone()],
                next_promise,
            ) {
                match error {
                    InterpError::Throw(reason) => return reject_abrupt(self, reason),
                    error => return Err(error),
                }
            }
        }
    }

    /// PerformPromiseAllKeyed (await-dictionary): the keyed counterpart of
    /// `Promise.all`/`allSettled`. Instead of an iterator, the enumerable own
    /// keys of `promises` (in `[[OwnPropertyKeys]]` order) each get one entry;
    /// the fulfilled result is a null-prototype object mapping key → settled
    /// value (or `{status, value|reason}` for the settled variant). For the
    /// `all` variant the capability reject is passed as the onRejected handler
    /// directly (first rejection wins); the settled variant mints a reject
    /// element so every element settles.
    pub(crate) fn perform_promise_all_keyed(
        &mut self,
        modules: &BytecodeGraph<'_>,
        constructor: Value,
        promises: Value,
        settled_variant: bool,
    ) -> Result<Value, InterpError> {
        use js_runtime::object::{PromiseAllKeyedElement, PromiseAllKeyedState};

        let (result, capability_resolve, capability_reject) =
            crate::builtins::new_promise_capability(self, modules, &constructor)?;
        let promise_resolve = match self.get_property_value(
            modules,
            &constructor,
            &Value::string("resolve"),
            &constructor,
        ) {
            Ok(resolve) if self.is_callable_value(&resolve)? => resolve,
            Ok(_) => {
                let reason = type_error("Promise constructor resolve is not callable");
                self.call_value(modules, capability_reject, vec![reason], Value::undefined())?;
                return Ok(result);
            }
            Err(InterpError::Throw(reason)) => {
                self.call_value(modules, capability_reject, vec![reason], Value::undefined())?;
                return Ok(result);
            }
            Err(error) => return Err(error),
        };
        if !promises.is_object() {
            let reason = type_error("Promise.allKeyed requires an object argument");
            self.call_value(modules, capability_reject, vec![reason], Value::undefined())?;
            return Ok(result);
        }
        let capability_resolve = Rc::new(capability_resolve);
        let capability_reject = Rc::new(capability_reject);
        let aggregate = Rc::new(RefCell::new(PromiseAllKeyedState {
            keys: Vec::new(),
            values: Vec::new(),
            already_called: Vec::new(),
            remaining: 1,
            resolve: (*capability_resolve).clone(),
            settled_variant,
        }));

        let reject_abrupt = |this: &mut Self, reason: Value| -> Result<Value, InterpError> {
            this.call_value(
                modules,
                (*capability_reject).clone(),
                vec![reason],
                Value::undefined(),
            )?;
            Ok(result.clone())
        };

        let all_keys = match self.own_property_keys(modules, &promises) {
            Ok(keys) => keys,
            Err(InterpError::Throw(reason)) => return reject_abrupt(self, reason),
            Err(error) => return Err(error),
        };
        for key in all_keys {
            // [[GetOwnProperty]] + enumerability: absent and non-enumerable
            // own keys are skipped, but both internal-method calls stay
            // observable (Proxy traps).
            let Some(descriptor) = (match self.get_own_property(modules, &promises, &key) {
                Ok(descriptor) => descriptor,
                Err(InterpError::Throw(reason)) => return reject_abrupt(self, reason),
                Err(error) => return Err(error),
            }) else {
                continue;
            };
            let enumerable = match &descriptor {
                js_runtime::object::PropertyDescriptor::Data { attr, .. } => attr.enumerable,
                js_runtime::object::PropertyDescriptor::Accessor { attr, .. } => attr.enumerable,
            };
            if !enumerable {
                continue;
            }
            let key_value = key.to_value();
            let property_value =
                match self.get_property_value(modules, &promises, &key_value, &promises) {
                    Ok(value) => value,
                    Err(InterpError::Throw(reason)) => return reject_abrupt(self, reason),
                    Err(error) => return Err(error),
                };
            let next_promise = match self.call_value(
                modules,
                promise_resolve.clone(),
                vec![property_value],
                constructor.clone(),
            ) {
                Ok(promise) => promise,
                Err(InterpError::Throw(reason)) => return reject_abrupt(self, reason),
                Err(error) => return Err(error),
            };
            let index = {
                let mut state = aggregate.borrow_mut();
                let index = state.values.len();
                state.keys.push(key_value);
                state.values.push(Value::undefined());
                state.already_called.push(false);
                state.remaining = state.remaining.checked_add(1).ok_or_else(|| {
                    InterpError::Internal("Promise.allKeyed remaining count overflowed".into())
                })?;
                index
            };
            let make_element = |rejected: bool| {
                let mut element = JsFunction::new("", 0, 1);
                element.native = Some(if rejected {
                    crate::builtins::id::PROMISE_ALL_KEYED_REJECTED
                } else {
                    crate::builtins::id::PROMISE_ALL_KEYED_FULFILLED
                });
                element
                    .object
                    .borrow_mut()
                    .remove_string_property("prototype");
                element.object.borrow_mut().proto = self.function_prototype();
                element.promise_all_keyed = Some(PromiseAllKeyedElement {
                    state: aggregate.clone(),
                    index,
                    rejected,
                });
                Value::function(element)
            };
            let on_fulfilled = make_element(false);
            let on_rejected = if settled_variant {
                make_element(true)
            } else {
                (*capability_reject).clone()
            };
            let then = match self.get_property_value(
                modules,
                &next_promise,
                &Value::string("then"),
                &next_promise,
            ) {
                Ok(then) if self.is_callable_value(&then)? => then,
                Ok(_) => {
                    return reject_abrupt(self, type_error("Promise then is not callable"))
                }
                Err(InterpError::Throw(reason)) => return reject_abrupt(self, reason),
                Err(error) => return Err(error),
            };
            if let Err(error) = self.call_value(
                modules,
                then,
                vec![on_fulfilled, on_rejected],
                next_promise,
            ) {
                match error {
                    InterpError::Throw(reason) => return reject_abrupt(self, reason),
                    error => return Err(error),
                }
            }
        }
        let completed = {
            let mut state = aggregate.borrow_mut();
            state.remaining = state.remaining.checked_sub(1).ok_or_else(|| {
                InterpError::Internal("Promise.allKeyed remaining count underflowed".into())
            })?;
            (state.remaining == 0)
                .then(|| (state.keys.clone(), state.values.clone()))
        };
        if let Some((keys, values)) = completed {
            let entries = keys.into_iter().zip(values).collect();
            let keyed_result = crate::builtins::make_keyed_result_object(entries);
            if let Err(error) = self.call_value(
                modules,
                (*capability_resolve).clone(),
                vec![keyed_result],
                Value::undefined(),
            ) {
                match error {
                    InterpError::Throw(reason) => {
                        self.call_value(
                            modules,
                            (*capability_reject).clone(),
                            vec![reason],
                            Value::undefined(),
                        )?;
                    }
                    error => return Err(error),
                }
            }
        }
        Ok(result)
    }

    pub(crate) fn perform_promise_any(
        &mut self,
        modules: &BytecodeGraph<'_>,
        constructor: Value,
        iterable: Value,
    ) -> Result<Value, InterpError> {
        use js_runtime::object::{PromiseAnyElement, PromiseAnyState};

        let (result, capability_resolve, capability_reject) =
            crate::builtins::new_promise_capability(self, modules, &constructor)?;
        let promise_resolve = match self.get_property_value(
            modules,
            &constructor,
            &Value::string("resolve"),
            &constructor,
        ) {
            Ok(resolve) if self.is_callable_value(&resolve)? => resolve,
            Ok(_) => {
                let reason = type_error("Promise constructor resolve is not callable");
                self.call_value(modules, capability_reject, vec![reason], Value::undefined())?;
                return Ok(result);
            }
            Err(InterpError::Throw(reason)) => {
                self.call_value(modules, capability_reject, vec![reason], Value::undefined())?;
                return Ok(result);
            }
            Err(error) => return Err(error),
        };
        let iterator = match self.get_iterator_record(modules, iterable, false) {
            Ok(iterator) => iterator_record_value(iterator),
            Err(InterpError::Throw(reason)) => {
                self.call_value(modules, capability_reject, vec![reason], Value::undefined())?;
                return Ok(result);
            }
            Err(error) => return Err(error),
        };
        let aggregate = Rc::new(RefCell::new(PromiseAnyState {
            errors: Vec::new(),
            already_called: Vec::new(),
            remaining: 1,
            reject: capability_reject.clone(),
            resolve: capability_resolve.clone(),
            result: obj_as_object(&result)
                .cloned()
                .ok_or_else(|| InterpError::Internal("Promise.any result not an object".into()))?,
        }));

        let reject_abrupt = |this: &mut Self, reason: Value| -> Result<Value, InterpError> {
            this.iterator_close_on_abrupt(modules, &iterator);
            this.call_value(
                modules,
                capability_reject.clone(),
                vec![reason],
                Value::undefined(),
            )?;
            Ok(result.clone())
        };

        loop {
            let next = match self.iterator_step(modules, &iterator) {
                Ok(next) => next,
                Err(InterpError::Throw(reason)) => {
                    return reject_abrupt(self, reason);
                }
                Err(error) => return Err(error),
            };
            let Some(next) = next else {
                let completed = {
                    let mut state = aggregate.borrow_mut();
                    state.remaining = state.remaining.checked_sub(1).ok_or_else(|| {
                        InterpError::Internal("Promise.any remaining underflowed".into())
                    })?;
                    (state.remaining == 0).then(|| state.errors.clone())
                };
                if let Some(errors) = completed {
                    let aggregate_error = crate::builtins::aggregate_error_create(
                        self,
                        modules,
                        &[make_array(errors, self.array_prototype())],
                        crate::builtins::active_error_prototype("AggregateError"),
                    )?;
                    if let Err(error) = self.call_value(
                        modules,
                        aggregate.borrow().reject.clone(),
                        vec![aggregate_error],
                        Value::undefined(),
                    ) {
                        match error {
                            InterpError::Throw(reason) => {
                                // Already rejecting — ignore a second throw.
                                let _ = reason;
                            }
                            error => return Err(error),
                        }
                    }
                }
                return Ok(result);
            };
            let value = match self.iterator_value(modules, &next) {
                Ok(value) => value,
                Err(InterpError::Throw(reason)) => {
                    // IteratorValue abrupt: mark [[Done]] so the enclosing
                    // cleanup skips `return()` (spec Promise.any/all/allSettled/
                    // race: "If nextValue is an abrupt completion, set
                    // iteratorRecord.[[Done]] to true"). Matches the pinned
                    // Test262 iter-*-err-no-close close-skip semantics.
                    self.mark_iter_done(&iterator);
                    return reject_abrupt(self, reason);
                }
                Err(error) => return Err(error),
            };
            let next_promise = match self.call_value(
                modules,
                promise_resolve.clone(),
                vec![value],
                constructor.clone(),
            ) {
                Ok(promise) => promise,
                Err(InterpError::Throw(reason)) => {
                    return reject_abrupt(self, reason);
                }
                Err(error) => return Err(error),
            };
            let index = {
                let mut state = aggregate.borrow_mut();
                let index = state.errors.len();
                state.errors.push(Value::undefined());
                state.already_called.push(false);
                state.remaining = state.remaining.checked_add(1).ok_or_else(|| {
                    InterpError::Internal("Promise.any remaining overflowed".into())
                })?;
                index
            };
            // `any` resolve element: first fulfillment wins. Per spec
            // PerformPromiseAny step q the onFulfilled handler IS the
            // The resolve element (spec CreatePromiseAnyResolveElementFunction):
            // the first fulfillment wins by calling the capability resolve, and
            // an abrupt completion from it is forwarded to the capability
            // reject. The reject element is a fresh [[AlreadyCalled]]-guarded
            // accumulator.
            let mut resolve_element = JsFunction::new("", 0, 1);
            resolve_element.native = Some(crate::builtins::id::PROMISE_ANY_RESOLVE_ELEMENT);
            resolve_element
                .object
                .borrow_mut()
                .remove_string_property("prototype");
            resolve_element.object.borrow_mut().proto = self.function_prototype();
            resolve_element.promise_any = Some(PromiseAnyElement {
                state: aggregate.clone(),
                index,
            });
            let mut reject_element = JsFunction::new("", 0, 1);
            reject_element.native = Some(crate::builtins::id::PROMISE_ANY_REJECT_ELEMENT);
            reject_element
                .object
                .borrow_mut()
                .remove_string_property("prototype");
            reject_element.object.borrow_mut().proto = self.function_prototype();
            reject_element.promise_any = Some(PromiseAnyElement {
                state: aggregate.clone(),
                index,
            });
            let then = match self.get_property_value(
                modules,
                &next_promise,
                &Value::string("then"),
                &next_promise,
            ) {
                Ok(then) if self.is_callable_value(&then)? => then,
                Ok(_) => return reject_abrupt(self, type_error("Promise then is not callable")),
                Err(InterpError::Throw(reason)) => return reject_abrupt(self, reason),
                Err(error) => return Err(error),
            };
            if let Err(error) = self.call_value(
                modules,
                then,
                vec![
                    Value::function(resolve_element),
                    Value::function(reject_element),
                ],
                next_promise,
            ) {
                match error {
                    InterpError::Throw(reason) => return reject_abrupt(self, reason),
                    error => return Err(error),
                }
            }
        }
    }

    pub(crate) fn perform_promise_try(
        &mut self,
        modules: &BytecodeGraph<'_>,
        constructor: Value,
        args: Vec<Value>,
    ) -> Result<Value, InterpError> {
        // Promise.try(callback, ...args): NewPromiseCapability(C), then
        // Call(callback, undefined, « ...args »); a returned Promise is awaited,
        // an abrupt completion is rejected, and the resolved value fulfills.
        let mut args = args.into_iter();
        let callback = args.next().unwrap_or_else(Value::undefined);
        let extra: Vec<Value> = args.collect();
        let (result, _resolve, _reject) =
            crate::builtins::new_promise_capability(self, modules, &constructor)?;
        let result_handle = obj_as_object(&result)
            .cloned()
            .ok_or_else(|| InterpError::Internal("Promise.try result not an object".into()))?;
        match self.call_value(modules, callback, extra, Value::undefined()) {
            Ok(value) => crate::builtins::resolve_promise(self, modules, result_handle, value)?,
            Err(InterpError::Throw(reason)) => {
                crate::builtins::reject_promise(self, result_handle, reason)
            }
            Err(error) => return Err(error),
        }
        Ok(result)
    }

    /// Wrap a sync `IteratorRecord` (the `Symbol.iterator` fallback of a `for
    /// await` iterable, or a sync generator iterated by `for await`) into an
    /// Async-from-Sync iterator so the loop body observes a uniform async
    /// iterator whose `.next()` returns the continuation Promise. Returns a
    /// fresh OUTER record whose `iterator`/`next_method` point at the wrapper;
    /// `async_from_sync` is false on the outer record because the wrapper — not
    /// a flag — now owns the value-unwrap (no `AwaitIfAsyncFromSync` needed).
    fn wrap_async_from_sync(
        &mut self,
        modules: &BytecodeGraph<'_>,
        sync_record: IteratorRecord,
    ) -> Result<IteratorRecord, InterpError> {
        let proto = self.async_from_sync_prototype().ok_or_else(|| {
            InterpError::Internal("%AsyncFromSyncIteratorPrototype% not bootstrapped".into())
        })?;
        let wrapper = crate::builtins::make_async_from_sync_iterator(proto, sync_record);
        let next_method =
            self.get_property_value(modules, &wrapper, &Value::string("next"), &wrapper)?;
        Ok(IteratorRecord {
            iterator: wrapper,
            next_method,
            done: false,
            async_from_sync: false,
        })
    }

    // ---- IteratorRecord primitives (ECMA-262 §7.4) --------------------------
    //
    // The bytecode iterator opcodes (`IterStep`, `IterValue`, `IterCollect`,
    // `IterClose`) and the legacy `IterNext` share these helpers. They operate
    // on an *opaque* `IteratorRecord` Value: an object whose
    // `data.iterator_record` slot holds the canonical record. Mutations to the
    // record's `done` flag are visible to every holder of the same Value,
    // because the underlying `JsObject` is a shared `Rc<RefCell<ObjectData>>`.
    //
    // The record object is created by [`iterator_record_value`] and pushed by
    // `GetIterator`; it is never copied across opcodes.

    /// Read a snapshot of the `IteratorRecord` stored inside an opaque
    /// iterRecord Value. The record is `Clone` (plain `Value`s plus flags), so
    /// cloning is cheap and avoids holding a `RefCell` borrow across further
    /// interpreter calls (which may mutate the same object).
    pub(crate) fn iter_record_snapshot(
        &self,
        record_value: &Value,
    ) -> Result<js_runtime::value::IteratorRecord, InterpError> {
        let handle = obj_as_object(record_value)
            .ok_or_else(|| InterpError::Internal("iterRecord value is not an object".into()))?;
        let b = handle
            .try_borrow()
            .map_err(|_| InterpError::Internal("iterRecord borrowed recursively".into()))?;
        b.iterator_record.clone().ok_or_else(|| {
            InterpError::Internal("iterRecord value has no Iterator Record slot".into())
        })
    }

    /// IteratorComplete: observe `result.done` via an ordinary Get. Spec does
    /// not require ToBoolean here — the caller does.
    fn iterator_complete(
        &mut self,
        modules: &BytecodeGraph<'_>,
        result: &Value,
    ) -> Result<Value, InterpError> {
        self.get_property_value(modules, result, &Value::string("done"), result)
    }

    /// IteratorValue: observe `result.value` via an ordinary Get.
    pub(crate) fn iterator_value(
        &mut self,
        modules: &BytecodeGraph<'_>,
        result: &Value,
    ) -> Result<Value, InterpError> {
        self.get_property_value(modules, result, &Value::string("value"), result)
    }

    /// Drive `record.nextMethod(record.iterator)` and validate the result is an
    /// object (IteratorNext). On a non-object result the record is marked done
    /// (so no further `next` is issued) and a TypeError is raised, matching the
    /// spec's IfAbruptCloseIterator-ish handling baked into IteratorStep.
    fn iterator_call_next(
        &mut self,
        modules: &BytecodeGraph<'_>,
        record_value: &Value,
    ) -> Result<Value, InterpError> {
        let (iterator, next_method, done) = {
            let record = self.iter_record_snapshot(record_value)?;
            (
                record.iterator.clone(),
                record.next_method.clone(),
                record.done,
            )
        };
        if done {
            // Spec: once [[Done]] is true no further next is issued. Return a
            // synthesized done result for callers that still want an object.
            return Ok(iter_result(Value::undefined(), true));
        }
        if !next_method.is_function() {
            // Mark done so we stop calling next, then raise.
            self.mark_iter_done(record_value);
            return Err(InterpError::Throw(type_error(
                "iterator.next is not callable",
            )));
        }
        let result = match self.call_value(modules, next_method, Vec::new(), iterator) {
            Ok(r) => r,
            // An abrupt completion from `next()` marks the iterator [[Done]]
            // before propagating. The enclosing destructuring / for-of cleanup
            // (`IteratorClose`) is then a no-op, so `return` is NOT invoked —
            // matching the pinned Test262 "close-skip" semantics where an abrupt
            // iteration completion does not call `return`.
            Err(e) => {
                self.mark_iter_done(record_value);
                return Err(e);
            }
        };
        if !result.is_object() {
            self.mark_iter_done(record_value);
            return Err(InterpError::Throw(type_error(
                "iterator result is not an object",
            )));
        }
        Ok(result)
    }

    /// Mark the iterRecord's `[[Done]]` flag true. Used on exhaustion and on
    /// the abrupt paths where the spec forbids any further `next` call.
    fn mark_iter_done(&self, record_value: &Value) {
        if let Some(handle) = obj_as_object(record_value) {
            if let Some(record) = handle.borrow_mut().iterator_record.as_mut() {
                record.done = true;
            }
        }
    }

    /// IteratorStep (the opcode body). Returns `Some(result)` for a live result
    /// object, or `None` when the iterator is exhausted (push `false`).
    pub(crate) fn iterator_step(
        &mut self,
        modules: &BytecodeGraph<'_>,
        record_value: &Value,
    ) -> Result<Option<Value>, InterpError> {
        // Fast path: [[Done]] already true → do not call next.
        if self.iter_record_snapshot(record_value)?.done {
            return Ok(None);
        }
        let result = self.iterator_call_next(modules, record_value)?;
        // iterator_call_next may have synthesized a done result for a record
        // already marked done; treat it as exhausted.
        let done_val = match self.iterator_complete(modules, &result) {
            Ok(done) => done,
            // An abrupt completion from reading `next().done` marks the record
            // [[Done]] (spec IteratorStep step b: "If next is an abrupt
            // completion, set iteratorRecord.[[Done]] to true"). The enclosing
            // cleanup then skips `return()` — matching the pinned Test262
            // "close-skip" semantics (iter-step-err-no-close).
            Err(error) => {
                self.mark_iter_done(record_value);
                return Err(error);
            }
        };
        if is_truthy(&done_val) {
            self.mark_iter_done(record_value);
            Ok(None)
        } else {
            Ok(Some(result))
        }
    }

    /// IteratorClose (ECMA-262 §7.4.6), with completion precedence.
    ///
    /// * `completion` — when `Some(Throw(_))`, the frame is already unwinding
    ///   from an abrupt `throw` completion. If `return()` itself raises, the
    ///   *original* throw wins and the new error is suppressed (per spec). A
    ///   `Return` or `None` (normal) completion does NOT suppress: the spec
    ///   still calls `return()` for a return completion, but lets any error
    ///   from it propagate, and a normal close reports the not-an-object error.
    ///
    /// * `from_normal` — hints whether this close is on the normal-completion
    ///   path; the spec calls `return` with the normal value. We currently pass
    ///   the value to `return()` only on the explicit-return path (used by
    ///   `yield*` Return completion); plain `IterClose` passes no argument.
    ///
    /// When `[[Done]]` is already true this is a no-op. When the iterator has
    /// no `return` method (absent, null, or undefined), nothing is called.
    pub(crate) fn iterator_close(
        &mut self,
        modules: &BytecodeGraph<'_>,
        record_value: &Value,
        pass_value: bool,
        close_value: Value,
    ) -> Result<(), InterpError> {
        let snapshot = self.iter_record_snapshot(record_value)?;
        if snapshot.done {
            return Ok(());
        }
        // Mark done unconditionally: IteratorClose forbids any further `next`.
        self.mark_iter_done(record_value);
        let iterator = snapshot.iterator;
        // When the frame is already unwinding (an abrupt `throw` completion is
        // pending), the *original* completion always wins: any error raised by
        // retrieving or calling `return` is suppressed (IteratorClose §6: "If
        // completion.[[Type]] is throw, return Completion(completion)").
        let unwinding = matches!(
            self.top_opt().and_then(|f| f.completion.as_ref()),
            Some(Completion::Throw(_))
        );
        let return_method =
            match self.get_optional_method(modules, &iterator, Value::string("return")) {
                Ok(m) => m,
                Err(_) if unwinding => return Ok(()),
                Err(e) => return Err(e),
            };
        let Some(return_method) = return_method else {
            // No usable return method → close is a no-op for the iterator.
            return Ok(());
        };
        let result = match if pass_value {
            self.call_value(modules, return_method, vec![close_value], iterator.clone())
        } else {
            self.call_value(modules, return_method, Vec::new(), iterator.clone())
        } {
            Ok(r) => r,
            Err(_) if unwinding => return Ok(()),
            Err(e) => return Err(e),
        };
        if unwinding {
            return Ok(());
        }
        if !result.is_object() {
            return Err(InterpError::Throw(type_error(
                "iterator return result is not an object",
            )));
        }
        Ok(())
    }

    /// Suspend the active frame awaiting `value` through the Promise job queue,
    /// exactly like the `Await` opcode: `value` is wrapped via
    /// `PromiseResolve` (which observes `value.constructor`), the frame is
    /// parked under `await_id`, and a reaction is registered that resumes it.
    /// On fulfil the resolved value is pushed back when `push_result`; a
    /// rejection is injected per `site` (a throw at the await site for
    /// [`AsyncAwaitSite::Plain`]; completion-precedence routing for
    /// [`AsyncAwaitSite::AsyncIterClose`]). Every `for await` await — even of
    /// an already-settled Promise — goes through a microtask. Top-level
    /// (`func_index == 0`, single frame) await suspends the whole module.
    fn suspend_async_await(
        &mut self,
        modules: &BytecodeGraph<'_>,
        value: Value,
        push_result: bool,
        site: AsyncAwaitSite,
    ) -> Result<Step, InterpError> {
        let awaited = crate::builtins::promise_resolved(self, modules, value)?;
        if self.frames.len() == 1 && self.top().func_index == 0 {
            // Top-level await (module body): suspend the whole module, carrying
            // the await-site + push_result so `resume_module_in_graph` routes
            // the settled result through the shared completion router (an
            // AsyncIterClose enforces "original Throw wins" here too).
            return Ok(Step::Suspend(AwaitSuspend {
                awaited,
                push_result,
                site,
            }));
        }
        let result_promise = self
            .top()
            .async_generator_promise
            .clone()
            .or_else(|| self.top().async_promise.clone())
            .ok_or_else(|| {
                InterpError::Internal("await executed outside an async function".into())
            })?;
        let await_id = self.next_async_continuation;
        self.next_async_continuation += 1;
        let frame = self.frames.pop().expect("awaiting frame");
        self.suspended_async.insert(
            await_id,
            AsyncContinuation {
                frame,
                push_result,
                dispose: None,
                site,
            },
        );
        crate::builtins::register_await_reaction(self, &awaited, await_id)?;
        if let Some(caller) = self.frames.last_mut() {
            caller.stack.push(Value::object(result_promise));
        }
        Ok(Step::More)
    }

    /// `for await` next — like `iterator_call_next` but WITHOUT object
    /// validation: the caller awaits the raw result first, then
    /// `AsyncIterComplete` validates the resolved value. A synchronous throw
    /// from `next()` still marks `[[Done]]` and propagates (close-skip), and a
    /// `[[Done]]` record yields a synthesized done result.
    fn iterator_call_next_raw(
        &mut self,
        modules: &BytecodeGraph<'_>,
        record_value: &Value,
    ) -> Result<Value, InterpError> {
        let (iterator, next_method, done) = {
            let record = self.iter_record_snapshot(record_value)?;
            (
                record.iterator.clone(),
                record.next_method.clone(),
                record.done,
            )
        };
        if done {
            return Ok(iter_result(Value::undefined(), true));
        }
        if !next_method.is_function() {
            self.mark_iter_done(record_value);
            return Err(InterpError::Throw(type_error(
                "iterator.next is not callable",
            )));
        }
        match self.call_value(modules, next_method, Vec::new(), iterator) {
            Ok(r) => Ok(r),
            Err(e) => {
                self.mark_iter_done(record_value);
                Err(e)
            }
        }
    }

    /// `for await` AsyncIteratorClose (`AsyncIterClose` opcode). First-entry
    /// only: marks `[[Done]]`, looks up `return()`, and — when present — calls
    /// it and suspends awaiting the result, carrying the ORIGINAL completion
    /// (None/Return/Throw crossing the close) in the [`AsyncAwaitSite`] so the
    /// resume path in `resume_async_continuation` can enforce completion
    /// precedence (a body `throw` always wins over a close rejection / non-object
    /// / getter-or-call abrupt; a `break`/`return`/normal close lets the close
    /// error propagate). A missing/non-callable `return`, and any abrupt from the
    /// `return` getter/call when the original completion is a Throw, are no-ops.
    /// There is no pc rewind and no frame bool — the post-await validation runs
    /// in `resume_async_continuation`, not by re-entering this opcode.
    fn async_iter_close(&mut self, modules: &BytecodeGraph<'_>) -> Result<Step, InterpError> {
        let record_value = self.top().stack.pop();
        let snapshot = self.iter_record_snapshot(&record_value)?;
        if snapshot.done {
            return Ok(Step::More);
        }
        self.mark_iter_done(&record_value);
        let iterator = snapshot.iterator;
        // The original completion crossing the close: None (break/normal),
        // Some(Return) (return), or Some(Throw) (body throw). A Throw always
        // wins — any error from the close is suppressed.
        let completion = self.top_opt().and_then(|f| f.completion.clone());
        let is_throw = matches!(completion, Some(Completion::Throw(_)));
        let return_method =
            match self.get_optional_method(modules, &iterator, Value::string("return")) {
                Ok(m) => m,
                Err(_) if is_throw => return Ok(Step::More),
                Err(e) => return Err(e),
            };
        let Some(return_method) = return_method else {
            return Ok(Step::More);
        };
        let raw = match self.call_value(modules, return_method, Vec::new(), iterator.clone()) {
            Ok(r) => r,
            Err(_) if is_throw => return Ok(Step::More),
            Err(e) => return Err(e),
        };
        // Await the return() result. `push_result = false` (the resume path
        // validates the result inline); the site carries the original completion.
        self.suspend_async_await(
            modules,
            raw,
            false,
            AsyncAwaitSite::AsyncIterClose { completion },
        )
    }

    /// IfAbruptCloseIterator for opcodes that own their record across an
    /// internal loop (`IterCollect`). Closes the iterator unconditionally and
    /// *suppresses* any error raised by `return()`: the caller is about to
    /// re-raise the original abrupt completion, which always wins.
    pub(crate) fn iterator_close_on_abrupt(&mut self, modules: &BytecodeGraph<'_>, record_value: &Value) {
        let snapshot = match self.iter_record_snapshot(record_value) {
            Ok(s) => s,
            Err(_) => return,
        };
        if snapshot.done {
            return;
        }
        self.mark_iter_done(record_value);
        let iterator = snapshot.iterator;
        let return_method =
            match self.get_optional_method(modules, &iterator, Value::string("return")) {
                Ok(Some(m)) => m,
                _ => return,
            };
        // Call return(); ignore its result entirely (the original throw wins).
        let _ = self.call_value(modules, return_method, Vec::new(), iterator);
    }

    /// Reference to the topmost frame, if any (the dispatcher may have popped
    /// the frame during exception unwinding — used defensively by close).
    fn top_opt(&self) -> Option<&CallFrame> {
        self.frames.last()
    }

    /// IteratorClose with a NormalCompletion — the cleanup path used by
    /// %AsyncFromSyncIteratorPrototype%.throw when the sync iterator has no
    /// `throw` (ECMA-262 27.1.5.2.3 step 8c). Calls `return()` if present; an
    /// abrupt `return` getter or call propagates; a non-object `return()` result
    /// throws TypeError. The result value is discarded (cleanup only).
    pub(crate) fn close_sync_iterator_normal(
        &mut self,
        modules: &BytecodeGraph<'_>,
        record: js_runtime::value::IteratorRecord,
    ) -> Result<(), InterpError> {
        let return_method =
            self.get_optional_method(modules, &record.iterator, Value::string("return"))?;
        let Some(return_method) = return_method else {
            return Ok(());
        };
        let result = self.call_value(modules, return_method, Vec::new(), record.iterator)?;
        if !result.is_object() {
            return Err(InterpError::Throw(type_error(
                "iterator return result is not an object",
            )));
        }
        Ok(())
    }

    fn get_required_method(
        &mut self,
        modules: &BytecodeGraph<'_>,
        object: &Value,
        key: Value,
    ) -> Result<Value, InterpError> {
        self.get_optional_method(modules, object, key)?
            .ok_or_else(|| InterpError::Throw(type_error("value is not iterable")))
    }

    pub(crate) fn get_optional_method(
        &mut self,
        modules: &BytecodeGraph<'_>,
        object: &Value,
        key: Value,
    ) -> Result<Option<Value>, InterpError> {
        let method = self.get_property_value(modules, object, &key, object)?;
        if method.is_nullish() {
            Ok(None)
        } else if method.is_function() {
            Ok(Some(method))
        } else {
            Err(InterpError::Throw(type_error(
                "iterator method is not callable",
            )))
        }
    }

    fn call_iterator_method(
        &mut self,
        modules: &BytecodeGraph<'_>,
        iterator: &Value,
        method: Value,
        argument: Value,
    ) -> Result<Value, InterpError> {
        if !method.is_function() {
            return Err(InterpError::Throw(type_error(
                "iterator method is not callable",
            )));
        }
        self.call_value(modules, method, vec![argument], iterator.clone())
    }

    /// Read a Proxy's shared internal slots. Revocation is checked at every
    /// exotic-object entry point so property access, calls and construction
    /// cannot diverge after the revoke function flips the slot.
    pub(crate) fn active_proxy(
        &self,
        value: &Value,
    ) -> Result<Option<js_runtime::object::ProxyData>, InterpError> {
        let proxy = obj_as_object(value).and_then(|object| object.borrow().proxy.clone());
        match proxy {
            Some(proxy) if proxy.revoked => Err(InterpError::Throw(type_error(
                "operation on a revoked Proxy",
            ))),
            proxy => Ok(proxy),
        }
    }

    /// ECMAScript IsCallable, including callable Proxy exotic objects.  Native
    /// built-ins use this before entering loops so an empty collection still
    /// rejects a non-callable callback at the algorithm's specified point.
    pub(crate) fn is_callable_value(&self, value: &Value) -> Result<bool, InterpError> {
        let mut current = value.clone();
        loop {
            // IsCallable observes whether the Proxy exotic object has a
            // [[Call]] internal method; revocation does not remove [[Call]].
            // The revoked-handler TypeError is raised only if invocation is
            // actually attempted. IsArray differs and intentionally routes
            // through active_proxy below because its algorithm checks the
            // revoked slot immediately.
            let proxy = obj_as_object(&current).and_then(|object| object.borrow().proxy.clone());
            let Some(proxy) = proxy else {
                return Ok(current.is_function());
            };
            current = proxy.target;
        }
    }

    /// ECMAScript IsArray, recursively unwrapping Proxy exotic objects and
    /// preserving the revoked-Proxy TypeError.
    pub(crate) fn is_array_value(&self, value: &Value) -> Result<bool, InterpError> {
        let mut current = value.clone();
        loop {
            let Some(proxy) = self.active_proxy(&current)? else {
                return Ok(
                    obj_as_object(&current).is_some_and(|object| object.borrow().is_exotic_array)
                );
            };
            current = proxy.target;
        }
    }

    /// ECMAScript `[[IsExtensible]]`, including the Proxy result invariant.
    /// A proxy trap may observe the operation, but it may not report a result
    /// different from its target's actual extensibility.
    pub(crate) fn is_extensible_value(
        &mut self,
        modules: &BytecodeGraph<'_>,
        value: &Value,
    ) -> Result<bool, InterpError> {
        if let Some(proxy) = self.active_proxy(value)? {
            let trap = self.get_property_value(
                modules,
                &proxy.handler,
                &Value::string("isExtensible"),
                &proxy.handler,
            )?;
            if trap.is_nullish() {
                return self.is_extensible_value(modules, &proxy.target);
            }
            if !trap.is_function() {
                return Err(InterpError::Throw(type_error(
                    "Proxy isExtensible trap is not callable",
                )));
            }
            let trap_result = self
                .call_value(modules, trap, vec![proxy.target.clone()], proxy.handler)?
                .to_boolean();
            let target_result = self.is_extensible_value(modules, &proxy.target)?;
            if trap_result != target_result {
                return Err(InterpError::Throw(type_error(
                    "Proxy isExtensible trap result does not match its target",
                )));
            }
            return Ok(trap_result);
        }
        let object = obj_as_object(value)
            .ok_or_else(|| InterpError::Throw(type_error("IsExtensible on a non-object")))?;
        Ok(!object.borrow().non_extensible)
    }

    /// ECMAScript object `[[GetPrototypeOf]]`, including the Proxy invariant
    /// for non-extensible targets.
    pub(crate) fn get_prototype_of_value(
        &mut self,
        modules: &BytecodeGraph<'_>,
        value: &Value,
    ) -> Result<Value, InterpError> {
        if let Some(proxy) = self.active_proxy(value)? {
            let trap = self.get_property_value(
                modules,
                &proxy.handler,
                &Value::string("getPrototypeOf"),
                &proxy.handler,
            )?;
            if trap.is_nullish() {
                return self.get_prototype_of_value(modules, &proxy.target);
            }
            if !trap.is_function() {
                return Err(InterpError::Throw(type_error(
                    "Proxy getPrototypeOf trap is not callable",
                )));
            }
            let result =
                self.call_value(modules, trap, vec![proxy.target.clone()], proxy.handler)?;
            if !result.is_null() && obj_as_object(&result).is_none() {
                return Err(InterpError::Throw(type_error(
                    "Proxy getPrototypeOf trap must return an object or null",
                )));
            }
            if self.is_extensible_value(modules, &proxy.target)? {
                return Ok(result);
            }
            let target_proto = self.get_prototype_of_value(modules, &proxy.target)?;
            if !same_value_runtime(&result, &target_proto) {
                return Err(InterpError::Throw(type_error(
                    "Proxy getPrototypeOf trap returned an inconsistent prototype",
                )));
            }
            return Ok(result);
        }
        let object = obj_as_object(value)
            .ok_or_else(|| InterpError::Throw(type_error("GetPrototypeOf on a non-object")))?;
        Ok(object.borrow().proto.clone().unwrap_or_else(Value::null))
    }

    /// ECMAScript object `[[SetPrototypeOf]]`. Ordinary objects reject cycles;
    /// proxies call their trap and enforce the non-extensible-target invariant.
    pub(crate) fn set_prototype_of_value(
        &mut self,
        modules: &BytecodeGraph<'_>,
        value: &Value,
        prototype: Value,
    ) -> Result<bool, InterpError> {
        if let Some(proxy) = self.active_proxy(value)? {
            let trap = self.get_property_value(
                modules,
                &proxy.handler,
                &Value::string("setPrototypeOf"),
                &proxy.handler,
            )?;
            if trap.is_nullish() {
                return self.set_prototype_of_value(modules, &proxy.target, prototype);
            }
            if !trap.is_function() {
                return Err(InterpError::Throw(type_error(
                    "Proxy setPrototypeOf trap is not callable",
                )));
            }
            let accepted = self
                .call_value(
                    modules,
                    trap,
                    vec![proxy.target.clone(), prototype.clone()],
                    proxy.handler,
                )?
                .to_boolean();
            if !accepted {
                return Ok(false);
            }
            if self.is_extensible_value(modules, &proxy.target)? {
                return Ok(true);
            }
            let target_proto = self.get_prototype_of_value(modules, &proxy.target)?;
            if !same_value_runtime(&prototype, &target_proto) {
                return Err(InterpError::Throw(type_error(
                    "Proxy setPrototypeOf trap violated the target invariant",
                )));
            }
            return Ok(true);
        }

        let object = obj_as_object(value)
            .ok_or_else(|| InterpError::Throw(type_error("SetPrototypeOf on a non-object")))?
            .clone();
        let current = object.borrow().proto.clone().unwrap_or_else(Value::null);
        if same_value_runtime(&current, &prototype) {
            return Ok(true);
        }
        if object.borrow().module_namespace.is_some() || object.borrow().non_extensible {
            return Ok(false);
        }

        // OrdinarySetPrototypeOf cycle check. Stop at a Proxy because its
        // [[GetPrototypeOf]] may be arbitrary and the ordinary algorithm does
        // not traverse through non-ordinary prototype objects.
        let mut candidate = prototype.clone();
        while !candidate.is_null() {
            if same_value_runtime(&candidate, value) {
                return Ok(false);
            }
            if self.active_proxy(&candidate)?.is_some() {
                break;
            }
            candidate = self.get_prototype_of_value(modules, &candidate)?;
        }
        object.borrow_mut().proto = (!prototype.is_null()).then_some(prototype);
        Ok(true)
    }

    /// ECMAScript object `[[PreventExtensions]]`, including the Proxy
    /// post-trap invariant that a successful report requires a closed target.
    pub(crate) fn prevent_extensions_value(
        &mut self,
        modules: &BytecodeGraph<'_>,
        value: &Value,
    ) -> Result<bool, InterpError> {
        if let Some(proxy) = self.active_proxy(value)? {
            let trap = self.get_property_value(
                modules,
                &proxy.handler,
                &Value::string("preventExtensions"),
                &proxy.handler,
            )?;
            if trap.is_nullish() {
                return self.prevent_extensions_value(modules, &proxy.target);
            }
            if !trap.is_function() {
                return Err(InterpError::Throw(type_error(
                    "Proxy preventExtensions trap is not callable",
                )));
            }
            let accepted = self
                .call_value(modules, trap, vec![proxy.target.clone()], proxy.handler)?
                .to_boolean();
            if accepted && self.is_extensible_value(modules, &proxy.target)? {
                return Err(InterpError::Throw(type_error(
                    "Proxy preventExtensions trap reported success for an extensible target",
                )));
            }
            return Ok(accepted);
        }
        let object = obj_as_object(value)
            .ok_or_else(|| InterpError::Throw(type_error("PreventExtensions on a non-object")))?;
        object.borrow_mut().non_extensible = true;
        Ok(true)
    }

    pub(crate) fn get_property_value(
        &mut self,
        modules: &BytecodeGraph<'_>,
        object: &Value,
        key: &Value,
        receiver: &Value,
    ) -> Result<Value, InterpError> {
        if let Some(proxy) = self.active_proxy(object)? {
            let trap = self.get_property_value(
                modules,
                &proxy.handler,
                &Value::string("get"),
                &proxy.handler,
            )?;
            if trap.is_nullish() {
                return self.get_property_value(modules, &proxy.target, key, receiver);
            }
            if !trap.is_function() {
                return Err(InterpError::Throw(type_error(
                    "Proxy get trap is not callable",
                )));
            }
            return self.call_value(
                modules,
                trap,
                vec![proxy.target, key.clone(), receiver.clone()],
                proxy.handler,
            );
        }
        // `native_static_value` already honours own properties first (it checks
        // `!properties.contains_key(name)` before consulting the RegExp internal
        // slot), so an own accessor installed with `Object.defineProperty` is
        // observable. Keep the fast path here for the unshadowed common case.
        if let ValueData::String(name) = key.data() {
            if let Some(value) = crate::builtins::native_static_value(object, name.as_str()) {
                return Ok(value);
            }
        }
        // Arguments Exotic Object: a live mapped numeric index must be answered
        // from the shared parameter cell (two-way binding with the formal), so
        // delegate to `get_property_checked` (which performs exactly that
        // forwarding). Everything else — `length`, `callee`/`caller` (real own
        // data / thrower accessor properties installed at call entry), and
        // indices that are not live-mapped (deleted, a duplicate param's earlier
        // occurrence, a missing arg, or one redefined to an accessor) — falls
        // through to the ordinary own/proto walk below, which invokes accessor
        // getters (e.g. `%ThrowTypeError%`) with the receiver.
        if obj_as_object(object).is_some_and(|h| {
            let d = h.borrow();
            d.arguments.as_ref().is_some_and(|args| {
                let index = match key.data() {
                    ValueData::String(name) => crate::interp::array_index(name.as_str()),
                    ValueData::Integer(i) => Some(*i as usize),
                    ValueData::Number(n) if n.fract() == 0.0 && *n >= 0.0 => Some(*n as usize),
                    _ => None,
                };
                index.is_some_and(|i| {
                    args.mapped
                        && i < args.parameter_cells.len()
                        && args.parameter_cells[i].is_some()
                        && !args.deleted.get(i).copied().unwrap_or(true)
                })
            })
        }) {
            return get_property_checked(object, key).map_err(binding_error_value);
        }
        let handle = if let Some(handle) = obj_as_object(object) {
            handle.clone()
        } else {
            // ECMA-262 GetV / GetPropertyValue: property access on null or
            // undefined throws a TypeError (ToObject step).
            if object.is_nullish() {
                return Err(InterpError::Throw(type_error(
                    "Cannot read properties of null or undefined (reading property)",
                )));
            }

            // A primitive string's virtual own `length` and indexed properties
            // precede `%StringPrototype%` in its boxed view.
            if matches!(object.data(), ValueData::String(_)) {
                let own_string_key = match key.data() {
                    ValueData::String(name) => {
                        name.as_str() == "length" || array_index(name.as_str()).is_some()
                    }
                    ValueData::Integer(index) => *index >= 0,
                    ValueData::Number(index) => index.fract() == 0.0 && *index >= 0.0,
                    _ => false,
                };
                if own_string_key {
                    return get_property_checked(object, key).map_err(binding_error_value);
                }
            }

            // GetV boxes every other primitive with the current realm's
            // family prototype. Start the ordinary descriptor walk there so
            // user-defined methods and symbol properties are observable; the
            // legacy virtual builtin table remains only the final fallback.
            let realm = self.ctx.realm.borrow();
            let prototype = match object.data() {
                ValueData::String(_) => realm.string_proto.clone(),
                ValueData::Integer(_) | ValueData::Number(_) => realm.number_proto.clone(),
                ValueData::Boolean(_) => realm.boolean_proto.clone(),
                ValueData::Symbol(_) => realm.symbol_proto.clone(),
                ValueData::BigInt(_) => realm.bigint_proto.clone(),
                _ => None,
            };
            drop(realm);
            let Some(prototype) = prototype else {
                return get_property_checked(object, key).map_err(binding_error_value);
            };
            prototype
        };
        let typed_array = {
            let data = handle.borrow();
            data.typed_array.clone()
        };
        if let Some(view) = typed_array {
            if !matches!(key.data(), ValueData::Symbol(_)) {
                match typed_array_index(&view, &prop_name(key)) {
                    TypedArrayIndex::Valid(index) => {
                        return Ok(view.get(index).unwrap_or_else(Value::undefined));
                    }
                    TypedArrayIndex::Invalid => return Ok(Value::undefined()),
                    TypedArrayIndex::Ordinary => {}
                }
            }
        }
        let mut current = Some(handle.clone());
        while let Some(candidate) = current {
            // A Proxy on the prototype chain must be read through its [[Get]]
            // trap, not by peering into its internal property tables. Peeking
            // would silently skip the `get` trap and, for nested chains, miss
            // e.g. `Symbol.toPrimitive` inherited through a Proxy. Delegate back
            // to `get_property_value` so the trap path (and revocation check)
            // runs with the original receiver.
            if obj_as_object(&Value::object(candidate.clone()))
                .is_some_and(|o| o.borrow().proxy.is_some())
            {
                return self.get_property_value(
                    modules,
                    &Value::object(candidate.clone()),
                    key,
                    receiver,
                );
            }
            self.ensure_deferred_namespace_for_key(
                modules,
                &Value::object(candidate.clone()),
                key,
            )?;
            let (descriptor, prototype) = {
                let data = candidate.borrow();
                if let ValueData::Symbol(symbol) = key.data() {
                    let descriptor = data.symbol_properties.get(&symbol.id).cloned();
                    let prototype = data.proto.clone();
                    drop(data);
                    if let Some(descriptor) = descriptor {
                        return match descriptor {
                            js_runtime::object::PropertyDescriptor::Data { value, .. } => Ok(value),
                            js_runtime::object::PropertyDescriptor::Accessor { get, .. } => {
                                match get {
                                    Some(getter) if getter.is_function() => self.call_value(
                                        modules,
                                        getter,
                                        Vec::new(),
                                        receiver.clone(),
                                    ),
                                    _ => Ok(Value::undefined()),
                                }
                            }
                        };
                    }
                    current = prototype.as_ref().and_then(obj_as_object).cloned();
                    continue;
                }
                let name = prop_name(key);
                if let Some(namespace) = &data.module_namespace {
                    return namespace
                        .get(&name)
                        .map_or_else(|| Ok(Value::undefined()), |cell| cell.get())
                        .map_err(binding_error_value);
                }
                (data.properties.get(&name).cloned(), data.proto.clone())
            };
            if let Some(descriptor) = descriptor {
                return match descriptor {
                    js_runtime::object::PropertyDescriptor::Data { value, .. } => Ok(value),
                    js_runtime::object::PropertyDescriptor::Accessor { get, .. } => match get {
                        Some(getter) if getter.is_function() => {
                            self.call_value(modules, getter, Vec::new(), receiver.clone())
                        }
                        _ => Ok(Value::undefined()),
                    },
                };
            }
            current = prototype.as_ref().and_then(obj_as_object).cloned();
        }
        // The prototype chain terminates at the realm's `%ObjectPrototype%`.
        // Objects whose `[[Prototype]]` is None — notably primitive wrappers
        // produced by `ToObject`, which carry no explicit proto — still resolve
        // inherited properties (the `Symbol.iterator` builtin lives here) by
        // consulting Object.prototype as the chain root. A DELIBERATE
        // null-proto object (`Object.create(null)`, `explicit_null_prototype`)
        // is exempt: it has no inherited properties, so its ToPrimitive must
        // throw rather than find `Object.prototype.valueOf`/`toString` here.
        let exempt_null_proto =
            obj_as_object(object).is_some_and(|o| o.borrow().explicit_null_prototype);
        if !exempt_null_proto {
            if let Some(op) = self
                .object_prototype()
                .as_ref()
                .and_then(obj_as_object)
                .cloned()
            {
                let desc = if let ValueData::Symbol(sym) = key.data() {
                    op.borrow().symbol_properties.get(&sym.id).cloned()
                } else {
                    op.borrow().properties.get(&prop_name(key)).cloned()
                };
                if let Some(js_runtime::object::PropertyDescriptor::Data { value, .. }) = desc {
                    return Ok(value);
                }
            }
        }
        get_property_checked(object, key).map_err(binding_error_value)
    }

    /// Convert an already evaluated exclusion-list entry into a property key.
    /// CopyDataProperties' exclusions are produced by the compiler's
    /// ToPropertyKey path, so this helper only needs to preserve those values.
    fn value_to_property_key(&self, value: &Value) -> Option<js_runtime::object::PropertyKey> {
        match value.data() {
            ValueData::String(s) => Some(js_runtime::object::PropertyKey::String(
                s.as_str().to_string(),
            )),
            ValueData::Integer(i) => Some(js_runtime::object::PropertyKey::String(i.to_string())),
            ValueData::Number(_) | ValueData::Boolean(_) | ValueData::BigInt(_) => {
                Some(js_runtime::object::PropertyKey::String(prop_name(value)))
            }
            ValueData::Symbol(symbol) => {
                Some(js_runtime::object::PropertyKey::Symbol(symbol.clone()))
            }
            // Invalid exclusion entries cannot be emitted by compiled object
            // rest patterns. Keep the helper defensive for VM-internal callers.
            _ => None,
        }
    }

    /// `[[OwnPropertyKeys]]` — observable. For a Proxy exotic object the
    /// `ownKeys` trap is invoked when present; otherwise the call delegates to
    /// the ordinary `OwnPropertyKeys` algorithm (`own_property_keys_ordered`).
    ///
    /// Ordinary objects return canonical property order. A Proxy must preserve
    /// its trap result order exactly; invalid or duplicate entries are abrupt
    /// completions, not values to normalise or discard.
    pub(crate) fn own_property_keys(
        &mut self,
        modules: &BytecodeGraph<'_>,
        source: &Value,
    ) -> Result<Vec<js_runtime::object::PropertyKey>, InterpError> {
        // Proxy exotic object: route through the `ownKeys` trap.
        if let Some(proxy) = self.active_proxy(source)? {
            let trap = self.get_property_value(
                modules,
                &proxy.handler,
                &Value::string("ownKeys"),
                &proxy.handler,
            )?;
            if trap.is_nullish() {
                return self.own_property_keys(modules, &proxy.target);
            }
            if !trap.is_function() {
                return Err(InterpError::Throw(type_error(
                    "Proxy ownKeys trap is not callable",
                )));
            }
            let trap_result =
                self.call_value(modules, trap, vec![proxy.target.clone()], proxy.handler)?;
            if obj_as_object(&trap_result).is_none() {
                return Err(InterpError::Throw(type_error(
                    "Proxy ownKeys trap must return an object",
                )));
            }
            // CreateListFromArrayLike(trapResult, « String, Symbol »).
            let length = self.get_property_value(
                modules,
                &trap_result,
                &Value::string("length"),
                &trap_result,
            )?;
            let n = self.to_length_value(modules, length)?;
            let mut keys: Vec<js_runtime::object::PropertyKey> = Vec::with_capacity(n);
            for i in 0..n {
                let element = self.get_property_value(
                    modules,
                    &trap_result,
                    &Value::string(i.to_string()),
                    &trap_result,
                )?;
                let key = match element.data() {
                    ValueData::String(value) => {
                        js_runtime::object::PropertyKey::String(value.as_str().to_string())
                    }
                    ValueData::Symbol(value) => {
                        js_runtime::object::PropertyKey::Symbol(value.clone())
                    }
                    _ => {
                        return Err(InterpError::Throw(type_error(
                            "Proxy ownKeys trap returned a non-property key",
                        )))
                    }
                };
                if keys.iter().any(|existing| existing.same_key(&key)) {
                    return Err(InterpError::Throw(type_error(
                        "Proxy ownKeys trap returned duplicate entries",
                    )));
                }
                keys.push(key);
            }

            // Proxy [[OwnPropertyKeys]] invariants. Every non-configurable
            // target key must be present. If the target is non-extensible the
            // trap result must contain exactly the target's keys, though its
            // order remains the trap's order.
            let target_keys = self.own_property_keys(modules, &proxy.target)?;
            let mut non_configurable = Vec::new();
            let mut configurable = Vec::new();
            for key in target_keys {
                match self.get_own_property(modules, &proxy.target, &key)? {
                    Some(descriptor) if !descriptor.configurable() => non_configurable.push(key),
                    Some(_) => configurable.push(key),
                    None => {}
                }
            }
            let extensible = self.is_extensible_value(modules, &proxy.target)?;
            let mut unchecked = keys.clone();
            for key in non_configurable {
                let Some(index) = unchecked.iter().position(|item| item.same_key(&key)) else {
                    return Err(InterpError::Throw(type_error(
                        "Proxy ownKeys trap omitted a non-configurable key",
                    )));
                };
                unchecked.remove(index);
            }
            if extensible {
                return Ok(keys);
            }
            for key in configurable {
                let Some(index) = unchecked.iter().position(|item| item.same_key(&key)) else {
                    return Err(InterpError::Throw(type_error(
                        "Proxy ownKeys trap omitted a key of a non-extensible target",
                    )));
                };
                unchecked.remove(index);
            }
            if !unchecked.is_empty() {
                return Err(InterpError::Throw(type_error(
                    "Proxy ownKeys trap added a key to a non-extensible target",
                )));
            }
            Ok(keys)
        } else {
            // Ordinary object (or primitive wrapper once ToObject lands).
            self.ensure_deferred_namespace(modules, source)?;
            let handle = obj_as_object(source)
                .ok_or_else(|| InterpError::Throw(type_error("OwnPropertyKeys on a non-object")))?
                .clone();
            let keys =
                {
                    let mut borrowed = handle.borrow_mut();
                    if let Some(namespace) = &borrowed.module_namespace {
                        let mut keys: Vec<_> = namespace
                            .keys()
                            .cloned()
                            .map(js_runtime::object::PropertyKey::String)
                            .collect();
                        keys.extend(borrowed.own_property_keys_ordered().into_iter().filter(
                            |key| matches!(key, js_runtime::object::PropertyKey::Symbol(_)),
                        ));
                        keys
                    } else {
                        borrowed.own_property_keys_ordered()
                    }
                };
            Ok(keys)
        }
    }

    /// Evaluate the already-computed second argument of `import(specifier,
    /// options)` into the normalized import-attributes list. All reflective
    /// operations are observable and any abrupt is returned to the opcode,
    /// which applies IfAbruptRejectPromise.
    fn dynamic_import_attributes(
        &mut self,
        modules: &BytecodeGraph<'_>,
        options: Value,
    ) -> Result<Vec<(String, String)>, InterpError> {
        if options.is_undefined() {
            return Ok(Vec::new());
        }
        if obj_as_object(&options).is_none() {
            return Err(InterpError::Throw(type_error(
                "dynamic import options must be an object",
            )));
        }
        let attributes =
            self.get_property_value(modules, &options, &Value::string("with"), &options)?;
        if attributes.is_undefined() {
            return Ok(Vec::new());
        }
        if obj_as_object(&attributes).is_none() {
            return Err(InterpError::Throw(type_error(
                "dynamic import attributes must be an object",
            )));
        }

        let mut normalized = Vec::new();
        for key in self.own_property_keys(modules, &attributes)? {
            let js_runtime::object::PropertyKey::String(name) = key else {
                continue;
            };
            let key = js_runtime::object::PropertyKey::String(name.clone());
            let Some(descriptor) = self.get_own_property(modules, &attributes, &key)? else {
                continue;
            };
            if !descriptor.enumerable() {
                continue;
            }
            let value = self.get_property_value(
                modules,
                &attributes,
                &Value::string(name.clone()),
                &attributes,
            )?;
            let ValueData::String(value) = value.data() else {
                return Err(InterpError::Throw(type_error(
                    "dynamic import attribute values must be strings",
                )));
            };
            normalized.push((name, value.as_str().to_string()));
        }
        normalized.sort();
        Ok(normalized)
    }

    /// `[[GetOwnProperty]]` — observable. For a Proxy exotic object the
    /// `getOwnPropertyDescriptor` trap is invoked when present; otherwise the
    /// ordinary lookup is used on the source's own property storage (string +
    /// symbol maps). Returns a cloned descriptor or `None` when the key is
    /// absent.
    pub(crate) fn get_own_property(
        &mut self,
        modules: &BytecodeGraph<'_>,
        source: &Value,
        key: &js_runtime::object::PropertyKey,
    ) -> Result<Option<PropertyDescriptor>, InterpError> {
        if let Some(proxy) = self.active_proxy(source)? {
            let trap = self.get_property_value(
                modules,
                &proxy.handler,
                &Value::string("getOwnPropertyDescriptor"),
                &proxy.handler,
            )?;
            if trap.is_nullish() {
                return self.get_own_property(modules, &proxy.target, key);
            }
            if !trap.is_function() {
                return Err(InterpError::Throw(type_error(
                    "Proxy getOwnPropertyDescriptor trap is not callable",
                )));
            }
            let key_value = key.to_value();
            let descriptor_obj = self.call_value(
                modules,
                trap,
                vec![proxy.target.clone(), key_value],
                proxy.handler,
            )?;
            if descriptor_obj.is_undefined() {
                let target_descriptor = self.get_own_property(modules, &proxy.target, key)?;
                if let Some(target_descriptor) = target_descriptor {
                    if !target_descriptor.configurable()
                        || !self.is_extensible_value(modules, &proxy.target)?
                    {
                        return Err(InterpError::Throw(type_error(
                            "Proxy getOwnPropertyDescriptor trap cannot hide target property",
                        )));
                    }
                }
                return Ok(None);
            }
            let record =
                crate::builtins::to_property_descriptor_record(self, modules, &descriptor_obj)?;
            let record = crate::builtins::complete_property_descriptor_record(record);
            let target_descriptor = self.get_own_property(modules, &proxy.target, key)?;
            let extensible = self.is_extensible_value(modules, &proxy.target)?;
            if !crate::builtins::is_compatible_property_descriptor(
                extensible,
                &record,
                target_descriptor.clone(),
            ) {
                return Err(InterpError::Throw(type_error(
                    "Proxy getOwnPropertyDescriptor trap returned an incompatible descriptor",
                )));
            }
            if !record.descriptor.configurable() {
                let Some(target_descriptor) = target_descriptor else {
                    return Err(InterpError::Throw(type_error(
                        "Proxy reported a new non-configurable property",
                    )));
                };
                if target_descriptor.configurable()
                    || (record.descriptor.is_data()
                        && !record.descriptor.writable()
                        && target_descriptor.is_data()
                        && target_descriptor.writable())
                {
                    return Err(InterpError::Throw(type_error(
                        "Proxy reported an invalid non-configurable property",
                    )));
                }
            }
            Ok(Some(record.descriptor))
        } else {
            self.ensure_deferred_namespace_for_key(modules, source, &key.to_value())?;
            let handle = obj_as_object(source)
                .ok_or_else(|| InterpError::Throw(type_error("GetOwnProperty on a non-object")))?
                .clone();
            let borrowed = handle.borrow();
            Ok(match key {
                js_runtime::object::PropertyKey::String(name) => {
                    if let Some(namespace) = &borrowed.module_namespace {
                        namespace
                            .get(name)
                            .map(|binding| {
                                binding.get().map(|value| PropertyDescriptor::Data {
                                    value,
                                    attr: js_runtime::object::Attribute {
                                        writable: true,
                                        enumerable: true,
                                        configurable: false,
                                    },
                                })
                            })
                            .transpose()
                            .map_err(binding_error_value)?
                    } else if let Some(view) = &borrowed.typed_array {
                        match typed_array_index(view, name) {
                            TypedArrayIndex::Valid(index) => {
                                view.get(index).map(|value| PropertyDescriptor::Data {
                                    value,
                                    attr: js_runtime::object::Attribute {
                                        writable: true,
                                        enumerable: true,
                                        configurable: true,
                                    },
                                })
                            }
                            TypedArrayIndex::Invalid => None,
                            TypedArrayIndex::Ordinary => borrowed.properties.get(name).cloned(),
                        }
                    } else {
                        let descriptor = borrowed.properties.get(name).cloned();
                        if let (Some(descriptor), Some(arguments), Some(index)) =
                            (&descriptor, &borrowed.arguments, array_index(name))
                        {
                            if arguments.mapped
                                && index < arguments.parameter_cells.len()
                                && arguments.parameter_cells[index].is_some()
                                && !arguments.deleted.get(index).copied().unwrap_or(true)
                            {
                                if let PropertyDescriptor::Data { attr, .. } = descriptor {
                                    let value = arguments.parameter_cells[index]
                                        .as_ref()
                                        .and_then(|cell| cell.get().ok())
                                        .unwrap_or_else(Value::undefined);
                                    return Ok(Some(PropertyDescriptor::Data {
                                        value,
                                        attr: *attr,
                                    }));
                                }
                            }
                        }
                        descriptor
                    }
                }
                js_runtime::object::PropertyKey::Symbol(symbol) => {
                    borrowed.symbol_properties.get(&symbol.id).cloned()
                }
            })
        }
    }

    /// `CreateDataPropertyOrThrow(target, key, value)` — installs a fresh
    /// writable/enumerable/configurable data property. Routes through
    /// `validate_and_apply_property_descriptor` so the target's
    /// `[[DefineOwnProperty]]` invariants are enforced (extensibility,
    /// non-configurable preservation, etc.). The target is assumed to be an
    /// ordinary object created by the caller.
    pub(crate) fn create_data_property(
        &mut self,
        modules: &BytecodeGraph<'_>,
        target: &Value,
        key: &js_runtime::object::PropertyKey,
        value: Value,
    ) -> Result<(), InterpError> {
        self.ensure_deferred_namespace_for_key(modules, target, &key.to_value())?;
        if let Some(proxy) = self.active_proxy(target)? {
            let trap = self.get_property_value(
                modules,
                &proxy.handler,
                &Value::string("defineProperty"),
                &proxy.handler,
            )?;
            if trap.is_nullish() {
                return self.create_data_property(modules, &proxy.target, key, value);
            }
            if !trap.is_function() {
                return Err(InterpError::Throw(type_error(
                    "Proxy defineProperty trap is not callable",
                )));
            }
            let descriptor = PropertyDescriptor::Data {
                value: value.clone(),
                attr: js_runtime::object::Attribute::writable(),
            };
            let accepted = self.call_value(
                modules,
                trap,
                vec![
                    proxy.target.clone(),
                    key.to_value(),
                    property_descriptor_value(&descriptor),
                ],
                proxy.handler,
            )?;
            if !is_truthy(&accepted) {
                return Err(InterpError::Throw(type_error(
                    "Proxy rejected CreateDataProperty",
                )));
            }
            let target_descriptor = self.get_own_property(modules, &proxy.target, key)?;
            let extensible = self.is_extensible_value(modules, &proxy.target)?;
            let record = crate::builtins::DescriptorRecord {
                descriptor,
                presence: crate::builtins::Presence {
                    value: true,
                    writable: true,
                    enumerable: true,
                    configurable: true,
                    ..crate::builtins::Presence::default()
                },
            };
            if !crate::builtins::proxy_define_property_is_valid(
                extensible,
                &record,
                target_descriptor,
            ) {
                return Err(InterpError::Throw(type_error(
                    "Proxy defineProperty trap violated the target invariant",
                )));
            }
            return Ok(());
        }
        let handle = obj_as_object(target)
            .ok_or_else(|| {
                InterpError::Internal("CreateDataProperty target is not an object".into())
            })?
            .clone();
        // ArraySetLength is part of an Array exotic object's
        // [[DefineOwnProperty]], not a convenience performed by callers.  A
        // successful definition of an index at or beyond the current length
        // grows `length`; a non-writable length rejects the definition before
        // mutating the indexed property.
        let array_length_after = if handle.borrow().is_exotic_array {
            let index = match key {
                js_runtime::object::PropertyKey::String(name) => array_index(name),
                js_runtime::object::PropertyKey::Symbol(_) => None,
            };
            if let Some(index) = index {
                let data = handle.borrow();
                let (old_length, writable) = data
                    .properties
                    .get("length")
                    .and_then(|descriptor| match descriptor {
                        PropertyDescriptor::Data { value, attr } => {
                            let length = match value.data() {
                                ValueData::Integer(length) => *length as u32,
                                ValueData::Number(length) => *length as u32,
                                _ => return None,
                            };
                            Some((length, attr.writable))
                        }
                        PropertyDescriptor::Accessor { .. } => None,
                    })
                    .ok_or_else(|| {
                        InterpError::Internal("Array exotic object lost its length".into())
                    })?;
                if index as u32 >= old_length {
                    if !writable {
                        return Err(InterpError::Throw(type_error(
                            "cannot define an array index with non-writable length",
                        )));
                    }
                    Some(index as u32 + 1)
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };
        let extensible = !handle.borrow().non_extensible;
        let descriptor = PropertyDescriptor::Data {
            value,
            attr: js_runtime::object::Attribute::writable(),
        };
        crate::builtins::validate_and_apply_property_descriptor(
            &handle,
            key.clone(),
            descriptor,
            crate::builtins::Presence {
                value: true,
                writable: true,
                enumerable: true,
                configurable: true,
                get: false,
                set: false,
            },
            extensible,
        )?;
        if let Some(length) = array_length_after {
            if !set_array_length(target, length) {
                return Err(InterpError::Internal(
                    "Array index definition could not update length".into(),
                ));
            }
        }
        Ok(())
    }

    /// ECMA-262 `CopyDataProperties ( target, source, excludedItems )`.
    ///
    /// Full observable implementation routed through the Interpreter's own
    /// property primitives:
    ///   - `ToObject(source)`; null/undefined → return Ok(()) immediately;
    ///   - `source.[[OwnPropertyKeys]]()` (Proxy `ownKeys` trap honoured);
    ///   - for each key not in `excluded` (SameValue property-key compare),
    ///     `source.[[GetOwnProperty]](key)` (Proxy `getOwnPropertyDescriptor`
    ///     trap honoured); skip if absent or non-enumerable;
    ///   - `Get(source, key)` — invokes accessor getters and the Proxy `get`
    ///     trap via `get_property_value`;
    ///   - `CreateDataProperty(target, key, value)` —
    ///     `validate_and_apply_property_descriptor`.
    ///
    /// `target` is a fresh current-realm ordinary object created by the caller.
    /// `excluded` is a slice of already-evaluated property keys (strings or
    /// symbols). Returns `Ok(())` on normal completion; any abrupt completion
    /// raised by an observed getter/trap propagates as `Err(Throw(...))`.
    pub(crate) fn copy_data_properties(
        &mut self,
        modules: &BytecodeGraph<'_>,
        target: &Value,
        source: &Value,
        excluded: &[Value],
    ) -> Result<(), InterpError> {
        // 1. If source is null or undefined, return normal.
        if matches!(source.data(), ValueData::Null | ValueData::Undefined) {
            return Ok(());
        }

        // 2. ToObject(source). Agent C provides boxing for primitives; for the
        //    milestone subset null/undefined are already rejected above and
        //    non-object primitives are boxed by `to_object` (Numbers/Strings/
        //    Booleans/Symbols) or rejected with TypeError.
        let source_obj = crate::builtins::to_object(source, &self.ctx.realm.borrow())?;

        // 3. Build the exclusion set as PropertyKey values once, comparing with
        //    SameValue-on-property-key semantics (string equality or symbol
        //    identity by `id`). Repeated/computed keys collapse by identity.
        let excluded_keys: Vec<js_runtime::object::PropertyKey> = excluded
            .iter()
            .filter_map(|v| self.value_to_property_key(v))
            .collect();

        // 4. source.[[OwnPropertyKeys]]() in observable order. Proxy trap order
        //    is preserved exactly.
        let keys = self.own_property_keys(modules, &source_obj)?;

        // 5. For each nextKey, in order:
        //    a. skip if excluded (SameValue property-key comparison);
        //    b. [[GetOwnProperty]] (Proxy getOwnPropertyDescriptor trap); skip
        //       if absent or non-enumerable;
        //    c. Get(source, nextKey) — observes accessor getters and the Proxy
        //       get trap;
        //    d. CreateDataProperty(target, nextKey, propValue).
        for key in keys {
            // 5a. Exclusion test.
            if excluded_keys.iter().any(|e| e.same_key(&key)) {
                continue;
            }

            // 5b. GetOwnProperty + enumerability.
            let Some(descriptor) = self.get_own_property(modules, &source_obj, &key)? else {
                continue;
            };
            let enumerable = match &descriptor {
                PropertyDescriptor::Data { attr, .. } => attr.enumerable,
                PropertyDescriptor::Accessor { attr, .. } => attr.enumerable,
            };
            if !enumerable {
                continue;
            }

            // 5c. Get(source, key). `get_property_value` invokes accessor
            //     getters (call_value) and the Proxy `get` trap.
            let key_value = key.to_value();
            let prop_value =
                self.get_property_value(modules, &source_obj, &key_value, &source_obj)?;

            // 5d. CreateDataPropertyOrThrow on the target.
            self.create_data_property(modules, target, &key, prop_value)?;
        }

        Ok(())
    }

    pub(crate) fn has_property_value(
        &mut self,
        modules: &BytecodeGraph<'_>,
        object: &Value,
        key: &Value,
    ) -> Result<bool, InterpError> {
        self.has_property_value_seen(modules, object, key, &mut Vec::new())
    }

    /// EnumerateObjectProperties through observable internal methods. Candidate
    /// keys are snapshotted per prototype level, while enumerability is read
    /// live through `[[GetOwnProperty]]`; visited names shadow prototype names
    /// even when the nearer descriptor is non-enumerable.
    fn enumerate_object_properties(
        &mut self,
        modules: &BytecodeGraph<'_>,
        start: Value,
    ) -> Result<Vec<String>, InterpError> {
        let mut result = Vec::new();
        let mut visited = HashSet::new();
        let mut seen_objects = HashSet::new();
        let mut current = start;
        loop {
            let object = obj_as_object(&current).ok_or_else(|| {
                InterpError::Internal("EnumerateObjectProperties reached a non-object".into())
            })?;
            if !seen_objects.insert(object.addr()) {
                break;
            }
            for key in self.own_property_keys(modules, &current)? {
                let js_runtime::object::PropertyKey::String(name) = key else {
                    continue;
                };
                if !visited.insert(name.clone()) {
                    continue;
                }
                if self
                    .get_own_property(
                        modules,
                        &current,
                        &js_runtime::object::PropertyKey::String(name.clone()),
                    )?
                    .is_some_and(|descriptor| descriptor.enumerable())
                {
                    result.push(name);
                }
            }
            let prototype = self.get_prototype_of_value(modules, &current)?;
            if prototype.is_null() {
                break;
            }
            current = prototype;
        }
        Ok(result)
    }

    pub(crate) fn has_property_observable(
        &mut self,
        modules: &BytecodeGraph<'_>,
        object: &Value,
        key: &Value,
    ) -> Result<bool, InterpError> {
        self.has_property_value_seen(modules, object, key, &mut Vec::new())
    }

    fn has_property_value_seen(
        &mut self,
        modules: &BytecodeGraph<'_>,
        object: &Value,
        key: &Value,
        seen: &mut Vec<usize>,
    ) -> Result<bool, InterpError> {
        let Some(handle) = obj_as_object(object).cloned() else {
            return Ok(has_property(object, key));
        };
        let identity = handle.addr();
        if seen.contains(&identity) {
            return Ok(false);
        }
        seen.push(identity);
        if let Some(proxy) = self.active_proxy(object)? {
            let trap = self.get_property_value(
                modules,
                &proxy.handler,
                &Value::string("has"),
                &proxy.handler,
            )?;
            if trap.is_nullish() {
                return self.has_property_value_seen(modules, &proxy.target, key, seen);
            }
            if !trap.is_function() {
                return Err(InterpError::Throw(type_error(
                    "Proxy has trap is not callable",
                )));
            }
            let result = self
                .call_value(
                    modules,
                    trap,
                    vec![proxy.target.clone(), key.clone()],
                    proxy.handler,
                )?
                .to_boolean();
            if !result {
                let property_key = self.value_to_property_key(key).ok_or_else(|| {
                    InterpError::Internal("Proxy has received a non-property key".into())
                })?;
                if let Some(target_descriptor) =
                    self.get_own_property(modules, &proxy.target, &property_key)?
                {
                    if !target_descriptor.configurable()
                        || !self.is_extensible_value(modules, &proxy.target)?
                    {
                        return Err(InterpError::Throw(type_error(
                            "Proxy has trap cannot hide target property",
                        )));
                    }
                }
            }
            return Ok(result);
        }
        self.ensure_deferred_namespace_for_key(modules, object, key)?;
        let (has_own, prototype) = {
            let data = handle.borrow();
            let has_own = match key.data() {
                ValueData::Symbol(symbol) => data.symbol_properties.contains_key(&symbol.id),
                _ => {
                    let name = prop_name(key);
                    if let Some(view) = &data.typed_array {
                        match typed_array_index(view, &name) {
                            TypedArrayIndex::Valid(_) => return Ok(true),
                            TypedArrayIndex::Invalid => return Ok(false),
                            TypedArrayIndex::Ordinary => {}
                        }
                    }
                    data.module_namespace
                        .as_ref()
                        .is_some_and(|namespace| namespace.contains_key(&name))
                        || data.properties.contains_key(&name)
                        || crate::builtins::builtin_method_id(object, &name).is_some()
                }
            };
            (has_own, data.proto.clone())
        };
        if has_own {
            return Ok(true);
        }
        if let Some(prototype) = prototype {
            return self.has_property_value_seen(modules, &prototype, key, seen);
        }
        Ok(false)
    }

    /// Object Environment Record `HasBinding`, including @@unscopables.
    fn with_binding_object(
        &mut self,
        modules: &BytecodeGraph<'_>,
        name: &str,
    ) -> Result<Option<Value>, InterpError> {
        let environments = self.top().with_environments.clone();
        let name_key = Value::string(name);
        for object in environments.into_iter().rev() {
            if !self.has_property_value(modules, &object, &name_key)? {
                continue;
            }
            let unscopables_key = Value::symbol(js_runtime::value::JsSymbol::unscopables());
            let unscopables =
                self.get_property_value(modules, &object, &unscopables_key, &object)?;
            if is_object_value(&unscopables) {
                let blocked =
                    self.get_property_value(modules, &unscopables, &name_key, &unscopables)?;
                if blocked.to_boolean() {
                    continue;
                }
            }
            return Ok(Some(object));
        }
        Ok(None)
    }

    /// Resolve an identifier CallExpression to its `thisValue` and function
    /// value. Kept outside the main dispatch loop so the temporary Reference
    /// record does not inflate every recursive VM `step` frame.
    fn resolve_name_for_call(
        &mut self,
        modules: &BytecodeGraph<'_>,
        module: &BytecodeModule,
        name: String,
    ) -> Result<(Value, Value), InterpError> {
        let Some(object) = self.with_binding_object(modules, &name)? else {
            return Ok((Value::undefined(), self.static_name_value(module, &name)?));
        };
        let strict = {
            let frame = self.frames.last().expect("active frame");
            func_ref(module, frame.func_index).is_strict || module.is_module
        };
        let function = self.get_binding_reference_value(
            modules,
            &BindingReference::Object {
                base: object.clone(),
                name,
                strict,
            },
        )?;
        Ok((object, function))
    }

    /// ResolveBinding for an identifier Reference whose base must survive RHS
    /// evaluation. The returned record deliberately retains the selected cell
    /// or object Environment Record instead of re-running name lookup later.
    fn resolve_binding_reference(
        &mut self,
        modules: &BytecodeGraph<'_>,
        module: &BytecodeModule,
        name: &str,
        force_strict: bool,
    ) -> Result<BindingReference, InterpError> {
        let strict = force_strict || {
            let frame = self.frames.last().expect("active frame");
            func_ref(module, frame.func_index).is_strict || module.is_module
        };
        if let Some(base) = self.with_binding_object(modules, name)? {
            return Ok(BindingReference::Object {
                base,
                name: name.to_string(),
                strict,
            });
        }

        let (local, upvalue) = {
            let frame = self.frames.last().expect("active frame");
            let function = func_ref(module, frame.func_index);
            (
                function
                    .locals
                    .get(name)
                    .map(|slot| frame.locals[slot as usize].clone()),
                function
                    .upvalue_names
                    .iter()
                    .position(|candidate| candidate == name)
                    .map(|index| frame.upvalues[index].clone()),
            )
        };
        if let Some(cell) = local {
            return Ok(BindingReference::Declarative { cell, strict });
        }
        if let Some(cell) = self.current_dynamic_binding_cell(name) {
            return Ok(BindingReference::Declarative { cell, strict });
        }
        if let Some(cell) = upvalue {
            return Ok(BindingReference::Declarative { cell, strict });
        }
        if let Some(cell) = self.outer_dynamic_binding_cell(name) {
            return Ok(BindingReference::Declarative { cell, strict });
        }
        let lexical = self
            .ctx
            .realm
            .borrow()
            .global_lexical
            .borrow()
            .get(name)
            .cloned();
        if let Some(cell) = lexical {
            return Ok(BindingReference::Declarative { cell, strict });
        }

        let global = Value::object(self.ctx.realm.borrow().global_object.clone());
        let key = Value::string(name);
        if self.has_property_value(modules, &global, &key)?
            || self.ctx.realm.borrow().globals.contains_key(name)
        {
            Ok(BindingReference::Object {
                base: global,
                name: name.to_string(),
                strict,
            })
        } else {
            Ok(BindingReference::Unresolvable {
                name: name.to_string(),
                strict,
            })
        }
    }

    fn get_binding_reference_value(
        &mut self,
        modules: &BytecodeGraph<'_>,
        reference: &BindingReference,
    ) -> Result<Value, InterpError> {
        match reference {
            BindingReference::Declarative { cell, .. } => cell.get().map_err(binding_error_value),
            BindingReference::Object { base, name, strict } => {
                let key = Value::string(name.as_str());
                if !self.has_property_value(modules, base, &key)? {
                    if *strict {
                        return Err(InterpError::Throw(crate::builtins::error_ctor(
                            &Value::undefined(),
                            &[Value::string(format!("{name} is not defined"))],
                            "ReferenceError",
                        )));
                    }
                    return Ok(Value::undefined());
                }
                self.get_property_value(modules, base, &key, base)
            }
            BindingReference::Unresolvable { name, .. } => {
                Err(InterpError::Throw(crate::builtins::error_ctor(
                    &Value::undefined(),
                    &[Value::string(format!("{name} is not defined"))],
                    "ReferenceError",
                )))
            }
        }
    }

    fn put_binding_reference_value(
        &mut self,
        modules: &BytecodeGraph<'_>,
        reference: BindingReference,
        value: Value,
    ) -> Result<(), InterpError> {
        match reference {
            BindingReference::Declarative { cell, strict } => cell
                .set_mutable_with_strict(value, strict)
                .map_err(binding_error_value),
            BindingReference::Object { base, name, strict } => {
                let key = Value::string(name.as_str());
                if strict && !self.has_property_value(modules, &base, &key)? {
                    return Err(InterpError::Throw(crate::builtins::error_ctor(
                        &Value::undefined(),
                        &[Value::string(format!("{name} is not defined"))],
                        "ReferenceError",
                    )));
                }
                let wrote = self.set_property_value(modules, &base, &key, value, &base)?;
                if !wrote && strict {
                    return Err(InterpError::Throw(type_error(&format!(
                        "Cannot assign to read only property '{name}'"
                    ))));
                }
                Ok(())
            }
            BindingReference::Unresolvable { name, strict } => {
                if strict {
                    return Err(InterpError::Throw(crate::builtins::error_ctor(
                        &Value::undefined(),
                        &[Value::string(format!("{name} is not defined"))],
                        "ReferenceError",
                    )));
                }
                let global = Value::object(self.ctx.realm.borrow().global_object.clone());
                self.set_property_value(modules, &global, &Value::string(name), value, &global)?;
                Ok(())
            }
        }
    }

    /// Resolve a runtime-created declarative binding on the active lexical
    /// chain. Each frame owns its VariableEnvironment; captured records are
    /// ordered innermost first.
    fn dynamic_binding_cell(&self, name: &str) -> Option<js_runtime::value::Cell> {
        self.current_dynamic_binding_cell(name)
            .or_else(|| self.outer_dynamic_binding_cell(name))
    }

    fn current_dynamic_binding_cell(&self, name: &str) -> Option<js_runtime::value::Cell> {
        let frame = self.frames.last()?;
        frame
            .dynamic_environment
            .borrow()
            .get(name)
            .map(|binding| binding.cell.clone())
    }

    fn outer_dynamic_binding_cell(&self, name: &str) -> Option<js_runtime::value::Cell> {
        let frame = self.frames.last()?;
        frame
            .outer_dynamic_environments
            .iter()
            .find_map(|environment| {
                environment
                    .borrow()
                    .get(name)
                    .map(|binding| binding.cell.clone())
            })
    }

    fn delete_dynamic_binding(&self, name: &str) -> Option<bool> {
        let frame = self.frames.last()?;
        for environment in std::iter::once(&frame.dynamic_environment)
            .chain(frame.outer_dynamic_environments.iter())
        {
            let deletable = environment
                .borrow()
                .get(name)
                .map(|binding| binding.deletable);
            if let Some(deletable) = deletable {
                if deletable {
                    environment.borrow_mut().remove(name);
                }
                return Some(deletable);
            }
        }
        None
    }

    fn static_name_value(&self, module: &BytecodeModule, name: &str) -> Result<Value, InterpError> {
        let frame = self.frames.last().expect("active frame");
        let function = func_ref(module, frame.func_index);
        if let Some(slot) = function.locals.get(name) {
            return frame.locals[slot as usize]
                .get()
                .map_err(binding_error_value);
        }
        if let Some(cell) = self.current_dynamic_binding_cell(name) {
            return cell.get().map_err(binding_error_value);
        }
        if let Some(index) = function
            .upvalue_names
            .iter()
            .position(|candidate| candidate == name)
        {
            return frame.upvalues[index].get().map_err(binding_error_value);
        }
        if let Some(cell) = self.outer_dynamic_binding_cell(name) {
            return cell.get().map_err(binding_error_value);
        }
        // GlobalEnvironmentRecord.HasBinding: a top-level `let`/`const`/`class`
        // (global_lexical) shadows the intrinsics cache and the global object.
        let lexical_cell = self
            .ctx
            .realm
            .borrow()
            .global_lexical
            .borrow()
            .get(name)
            .cloned();
        if let Some(cell) = lexical_cell {
            return cell.get().map_err(binding_error_value);
        }
        let global_binding = self.ctx.realm.borrow().globals.get(name).cloned();
        let global_binding = global_binding.or_else(|| {
            let global = Value::object(self.ctx.realm.borrow().global_object.clone());
            has_property(&global, &Value::string(name))
                .then(|| get_property(&global, &Value::string(name)))
        });
        global_binding.ok_or_else(|| {
            InterpError::Throw(crate::builtins::error_ctor(
                &Value::undefined(),
                &[Value::string(format!("{name} is not defined"))],
                "ReferenceError",
            ))
        })
    }

    fn set_static_name(
        &mut self,
        module: &BytecodeModule,
        name: &str,
        value: Value,
        force_strict: bool,
    ) -> Result<(), InterpError> {
        let (local, upvalue, is_strict) = {
            let frame = self.frames.last().expect("active frame");
            let function = func_ref(module, frame.func_index);
            (
                function.locals.get(name),
                function
                    .upvalue_names
                    .iter()
                    .position(|candidate| candidate == name),
                force_strict || function.is_strict,
            )
        };
        if let Some(slot) = local {
            return self.top().locals[slot as usize]
                .set_mutable_with_strict(value, is_strict || module.is_module)
                .map_err(binding_error_value);
        }
        if let Some(cell) = self.current_dynamic_binding_cell(name) {
            return cell
                .set_mutable_with_strict(value, is_strict || module.is_module)
                .map_err(binding_error_value);
        }
        if let Some(index) = upvalue {
            return self.top().upvalues[index]
                .set_mutable_with_strict(value, is_strict || module.is_module)
                .map_err(binding_error_value);
        }
        if let Some(cell) = self.outer_dynamic_binding_cell(name) {
            return cell
                .set_mutable_with_strict(value, is_strict || module.is_module)
                .map_err(binding_error_value);
        }
        // A top-level lexical binding (`global_lexical`) takes the assignment
        // through its cell: `let` accepts, `const` rejects (TypeError), TDZ
        // rejects (ReferenceError) — all via the cell's own rules. This is the
        // SetMutableBinding path for a global lexical reached through a dynamic
        // (`with`) name.
        let lexical_cell = self
            .ctx
            .realm
            .borrow()
            .global_lexical
            .borrow()
            .get(name)
            .cloned();
        if let Some(cell) = lexical_cell {
            return cell
                .set_mutable_with_strict(value, is_strict || module.is_module)
                .map_err(binding_error_value);
        }
        // A `var`/`function` global binding lives on the global object. A
        // dynamic (`with`-reached or compile-time-unresolved) name that matches
        // an existing global property assigns there in BOTH strict and sloppy
        // mode; only a truly undeclared name is a strict ReferenceError (sloppy
        // mode creates it as a legacy implicit global).
        let global = Value::object(self.ctx.realm.borrow().global_object.clone());
        let key = Value::string(name);
        if has_property(&global, &key) {
            // PutValue on an existing global property: [[Set]] respects the
            // property's attributes. A non-writable data property (the
            // restricted globals NaN/Infinity/undefined, or any frozen/non-
            // writable property) and an accessor with no setter reject the
            // write — strict mode throws TypeError, sloppy mode silently
            // no-ops (ECMA-262 6.2.6.2 PutValue).
            let wrote = set_property_checked(&global, &key, value);
            if !wrote && is_strict {
                let message = format!("Cannot assign to read only property '{name}'");
                return Err(InterpError::Throw(type_error(&message)));
            }
            return Ok(());
        }
        if is_strict {
            return Err(InterpError::Throw(crate::builtins::error_ctor(
                &Value::undefined(),
                &[Value::string(format!("{name} is not defined"))],
                "ReferenceError",
            )));
        }
        // Sloppy implicit-global creation: write the global OBJECT property
        // only (the intrinsics `globals` cache is reserved for realm built-ins).
        set_property(&global, &key, value);
        Ok(())
    }

    fn delete_static_name(&mut self, module: &BytecodeModule, name: &str) -> bool {
        let frame = self.frames.last().expect("active frame");
        let function = func_ref(module, frame.func_index);
        if function.locals.get(name).is_some()
            || function
                .upvalue_names
                .iter()
                .any(|candidate| candidate == name)
        {
            return false;
        }
        if let Some(deleted) = self.delete_dynamic_binding(name) {
            return deleted;
        }
        // A top-level `let`/`const`/`class` binding is non-configurable and
        // cannot be deleted.
        if self
            .ctx
            .realm
            .borrow()
            .global_lexical
            .borrow()
            .contains(name)
        {
            return false;
        }
        self.delete_global_object_binding(name)
    }

    /// Delete a binding from the Object Record of the global environment.
    /// The object property is authoritative; `realm.globals` is only a fast
    /// intrinsic lookup cache and must never make deletion of a
    /// non-configurable property (for example `NaN`) report success. Remove a
    /// cached value only after the actual `[[Delete]]` succeeds so subsequent
    /// identifier lookup cannot resurrect a configurable global.
    fn delete_global_object_binding(&mut self, name: &str) -> bool {
        let global = Value::object(self.ctx.realm.borrow().global_object.clone());
        let deleted = delete_property(&global, &Value::string(name));
        if deleted {
            self.ctx.realm.borrow_mut().globals.remove(name);
        }
        deleted
    }

    pub(crate) fn set_property_value(
        &mut self,
        modules: &BytecodeGraph<'_>,
        object: &Value,
        key: &Value,
        value: Value,
        receiver: &Value,
    ) -> Result<bool, InterpError> {
        if let Some(proxy) = self.active_proxy(object)? {
            let trap = self.get_property_value(
                modules,
                &proxy.handler,
                &Value::string("set"),
                &proxy.handler,
            )?;
            if trap.is_nullish() {
                return self.set_property_value(modules, &proxy.target, key, value, receiver);
            }
            if !trap.is_function() {
                return Err(InterpError::Throw(type_error(
                    "Proxy set trap is not callable",
                )));
            }
            let accepted = self
                .call_value(
                    modules,
                    trap,
                    vec![
                        proxy.target.clone(),
                        key.clone(),
                        value.clone(),
                        receiver.clone(),
                    ],
                    proxy.handler,
                )
                .map(|result| is_truthy(&result))?;
            if accepted {
                let property_key = self.value_to_property_key(key).ok_or_else(|| {
                    InterpError::Internal("Proxy set received a non-property key".into())
                })?;
                if let Some(target_descriptor) =
                    self.get_own_property(modules, &proxy.target, &property_key)?
                {
                    match target_descriptor {
                        PropertyDescriptor::Data {
                            value: current,
                            attr,
                        } if !attr.configurable
                            && !attr.writable
                            && !same_value_runtime(&value, &current) =>
                        {
                            return Err(InterpError::Throw(type_error(
                                "Proxy set trap changed a frozen data property",
                            )));
                        }
                        PropertyDescriptor::Accessor {
                            set: None, attr, ..
                        } if !attr.configurable => {
                            return Err(InterpError::Throw(type_error(
                                "Proxy set trap changed an accessor without a setter",
                            )));
                        }
                        _ => {}
                    }
                }
            }
            return Ok(accepted);
        }
        let Some(handle) = obj_as_object(object).cloned() else {
            return self.set_receiver_data_property(modules, receiver, key, value);
        };
        if let Some(view) = handle.borrow().typed_array.clone() {
            if !matches!(key.data(), ValueData::Symbol(_)) {
                let name = prop_name(key);
                let index = typed_array_index(&view, &name);
                if !matches!(index, TypedArrayIndex::Ordinary) {
                    return self.set_typed_array_target_property(
                        modules, object, receiver, &view, key, &name, index, &value,
                    );
                }
            }
        }
        // Symbol-keyed properties live in `symbol_properties`; string keys
        // (incl. numeric indices) in `properties`. `set_property_value` must
        // consult the right table so a symbol-keyed accessor's setter is
        // invoked (e.g. `obj[symbol] = v` on an object with a `set [sym](){}`).
        let symbol_key = match key.data() {
            ValueData::Symbol(symbol) => Some(symbol.id),
            _ => None,
        };
        let name = prop_name(key);
        let mut current = Some(handle);
        while let Some(candidate) = current {
            let candidate_value = Value::object(candidate.clone());
            // Prototype traversal crosses an internal-method boundary. A
            // Proxy found anywhere on the chain must receive [[Set]] rather
            // than being inspected as though it were an ordinary object.
            if self.active_proxy(&candidate_value)?.is_some() {
                return self.set_property_value(modules, &candidate_value, key, value, receiver);
            }
            if let Some(view) = candidate.borrow().typed_array.clone() {
                let index = typed_array_index(&view, &name);
                if !matches!(index, TypedArrayIndex::Ordinary) {
                    return self.set_typed_array_target_property(
                        modules,
                        &candidate_value,
                        receiver,
                        &view,
                        key,
                        &name,
                        index,
                        &value,
                    );
                }
            }
            let (descriptor, prototype, namespace) = {
                let data = candidate.borrow();
                let descriptor = if let Some(id) = symbol_key {
                    data.symbol_properties.get(&id).cloned()
                } else {
                    data.properties.get(&name).cloned()
                };
                (
                    descriptor,
                    data.proto.clone(),
                    data.module_namespace.is_some(),
                )
            };
            if namespace {
                return Ok(false);
            }
            if let Some(descriptor) = descriptor {
                return match descriptor {
                    PropertyDescriptor::Accessor {
                        set: Some(setter), ..
                    } => {
                        self.call_value(modules, setter, vec![value], receiver.clone())?;
                        Ok(true)
                    }
                    PropertyDescriptor::Accessor { set: None, .. } => Ok(false),
                    PropertyDescriptor::Data { attr, .. } if !attr.writable => Ok(false),
                    PropertyDescriptor::Data { .. } => {
                        self.set_receiver_data_property(modules, receiver, key, value)
                    }
                };
            }
            current = prototype.as_ref().and_then(obj_as_object).cloned();
        }
        self.set_receiver_data_property(modules, receiver, key, value)
    }

    /// ECMAScript object `[[Delete]]`, including an observable Proxy
    /// `deleteProperty` trap. Callers decide whether a false result becomes a
    /// TypeError (strict delete and DeletePropertyOrThrow do; Reflect does not).
    pub(crate) fn delete_property_value(
        &mut self,
        modules: &BytecodeGraph<'_>,
        object: &Value,
        key: &Value,
    ) -> Result<bool, InterpError> {
        if let Some(proxy) = self.active_proxy(object)? {
            let trap = self.get_property_value(
                modules,
                &proxy.handler,
                &Value::string("deleteProperty"),
                &proxy.handler,
            )?;
            if trap.is_nullish() {
                return self.delete_property_value(modules, &proxy.target, key);
            }
            if !trap.is_function() {
                return Err(InterpError::Throw(type_error(
                    "Proxy deleteProperty trap is not callable",
                )));
            }
            let accepted = self
                .call_value(
                    modules,
                    trap,
                    vec![proxy.target.clone(), key.clone()],
                    proxy.handler,
                )
                .map(|result| result.to_boolean())?;
            if accepted {
                let property_key = self.value_to_property_key(key).ok_or_else(|| {
                    InterpError::Internal("Proxy delete received a non-property key".into())
                })?;
                if let Some(target_descriptor) =
                    self.get_own_property(modules, &proxy.target, &property_key)?
                {
                    if !target_descriptor.configurable()
                        || !self.is_extensible_value(modules, &proxy.target)?
                    {
                        return Err(InterpError::Throw(type_error(
                            "Proxy deleteProperty trap cannot delete target property",
                        )));
                    }
                }
            }
            return Ok(accepted);
        }
        delete_property_strict(object, key, false)
    }

    fn set_typed_array_target_property(
        &mut self,
        modules: &BytecodeGraph<'_>,
        target: &Value,
        receiver: &Value,
        view: &js_runtime::object::TypedArrayData,
        key: &Value,
        name: &str,
        index: TypedArrayIndex,
        value: &Value,
    ) -> Result<bool, InterpError> {
        if !same_value_runtime(target, receiver) {
            return match index {
                TypedArrayIndex::Ordinary => unreachable!("ordinary key reached typed setter"),
                TypedArrayIndex::Invalid => Ok(true),
                TypedArrayIndex::Valid(_) => {
                    self.set_receiver_data_property(modules, receiver, key, value.clone())
                }
            };
        }
        let numeric =
            crate::builtins::coerce_typed_array_element(self, modules, view.kind, value.clone())?;
        if matches!(index, TypedArrayIndex::Valid(_)) && view.storage.borrow().immutable {
            return Err(InterpError::Throw(type_error(
                "cannot write to an immutable ArrayBuffer",
            )));
        }
        if let TypedArrayIndex::Valid(index) = typed_array_index(view, name) {
            let _ = crate::builtins::write_typed_array_element(view, index, &numeric);
        }
        Ok(true)
    }

    /// Complete the receiver-side half of OrdinarySetWithOwnDescriptor for a
    /// data property. A module namespace's [[GetOwnProperty]] reads its live
    /// export binding even though the eventual write must fail; that read is
    /// observable when the binding is still in TDZ.
    fn set_receiver_data_property(
        &mut self,
        modules: &BytecodeGraph<'_>,
        receiver: &Value,
        key: &Value,
        value: Value,
    ) -> Result<bool, InterpError> {
        // OrdinarySetWithOwnDescriptor cannot create a data property when the
        // receiver is a primitive. PutValue turns this false result into a
        // TypeError only for a strict Reference; sloppy assignment ignores it.
        if obj_as_object(receiver).is_none() {
            return Ok(false);
        }
        if let Some(proxy) = self.active_proxy(receiver)? {
            let property_key = self.value_to_property_key(key).ok_or_else(|| {
                InterpError::Internal("Proxy receiver received a non-property key".into())
            })?;
            let existing = self.get_own_property(modules, receiver, &property_key)?;
            if let Some(existing) = existing {
                match existing {
                    PropertyDescriptor::Accessor { .. } => return Ok(false),
                    PropertyDescriptor::Data { attr, .. } if !attr.writable => return Ok(false),
                    PropertyDescriptor::Data { .. } => {
                        return self
                            .define_proxy_receiver_property(modules, proxy, key, value, false);
                    }
                }
            }
            return self.define_proxy_receiver_property(modules, proxy, key, value, true);
        }
        if let Some(view) =
            obj_as_object(receiver).and_then(|object| object.borrow().typed_array.clone())
        {
            if !matches!(key.data(), ValueData::Symbol(_)) {
                let name = prop_name(key);
                let index = typed_array_index(&view, &name);
                if !matches!(index, TypedArrayIndex::Ordinary) {
                    return self
                        .set_typed_array_receiver_property(modules, &view, &name, index, &value);
                }
            }
        }
        if let Some(namespace) =
            obj_as_object(receiver).and_then(|object| object.borrow().module_namespace.clone())
        {
            self.ensure_deferred_namespace_for_key(modules, receiver, key)?;
            let ValueData::String(name) = key.data() else {
                return Ok(false);
            };
            if let Some(cell) = namespace.get(name.as_str()) {
                cell.get().map_err(binding_error_value)?;
            }
            return Ok(false);
        }
        if !matches!(key.data(), ValueData::Symbol(_))
            && prop_name(key) == "length"
            && obj_as_object(receiver).is_some_and(|object| object.borrow().is_exotic_array)
        {
            let primitive = self.to_primitive(modules, value, ToPrimitiveHint::Number)?;
            let number = to_number_of_primitive(&primitive)?;
            let number = match number.data() {
                ValueData::Integer(value) => *value as f64,
                ValueData::Number(value) => *value,
                _ => unreachable!("ToNumber returned a non-number"),
            };
            if !number.is_finite()
                || number < 0.0
                || number.fract() != 0.0
                || number > u32::MAX as f64
            {
                return Err(InterpError::Throw(range_error("invalid array length")));
            }
            return Ok(set_array_length(receiver, number as u32));
        }
        Ok(set_property_checked(receiver, key, value))
    }

    fn set_typed_array_receiver_property(
        &mut self,
        modules: &BytecodeGraph<'_>,
        view: &js_runtime::object::TypedArrayData,
        name: &str,
        index: TypedArrayIndex,
        value: &Value,
    ) -> Result<bool, InterpError> {
        let index = match index {
            TypedArrayIndex::Ordinary => unreachable!("ordinary key reached typed receiver"),
            TypedArrayIndex::Invalid => return Ok(false),
            TypedArrayIndex::Valid(index) => index,
        };
        let numeric =
            crate::builtins::coerce_typed_array_element(self, modules, view.kind, value.clone())?;
        if view.storage.borrow().immutable {
            return Err(InterpError::Throw(type_error(
                "cannot write to an immutable ArrayBuffer",
            )));
        }
        if matches!(typed_array_index(view, name), TypedArrayIndex::Valid(current) if current == index)
        {
            let _ = crate::builtins::write_typed_array_element(view, index, &numeric);
        }
        Ok(true)
    }

    fn define_proxy_receiver_property(
        &mut self,
        modules: &BytecodeGraph<'_>,
        proxy: js_runtime::object::ProxyData,
        key: &Value,
        value: Value,
        create: bool,
    ) -> Result<bool, InterpError> {
        let trap = self.get_property_value(
            modules,
            &proxy.handler,
            &Value::string("defineProperty"),
            &proxy.handler,
        )?;
        if trap.is_nullish() {
            return self.set_receiver_data_property(modules, &proxy.target, key, value);
        }
        if !trap.is_function() {
            return Err(InterpError::Throw(type_error(
                "Proxy defineProperty trap is not callable",
            )));
        }
        let descriptor_object = js_runtime::object::ObjectData::new_handle();
        descriptor_object.borrow_mut().proto = self.object_prototype();
        let descriptor = Value::object(descriptor_object);
        set_property(&descriptor, &Value::string("value"), value.clone());
        if create {
            set_property(
                &descriptor,
                &Value::string("writable"),
                Value::boolean(true),
            );
            set_property(
                &descriptor,
                &Value::string("enumerable"),
                Value::boolean(true),
            );
            set_property(
                &descriptor,
                &Value::string("configurable"),
                Value::boolean(true),
            );
        }
        let accepted = self
            .call_value(
                modules,
                trap,
                vec![proxy.target.clone(), key.clone(), descriptor],
                proxy.handler,
            )
            .map(|result| is_truthy(&result))?;
        if !accepted {
            return Ok(false);
        }
        let property_key = self.value_to_property_key(key).ok_or_else(|| {
            InterpError::Internal("Proxy defineProperty received a non-property key".into())
        })?;
        let target_descriptor = self.get_own_property(modules, &proxy.target, &property_key)?;
        let extensible = self.is_extensible_value(modules, &proxy.target)?;
        let record = crate::builtins::DescriptorRecord {
            descriptor: PropertyDescriptor::Data {
                value,
                attr: js_runtime::object::Attribute {
                    writable: create,
                    enumerable: create,
                    configurable: create,
                },
            },
            presence: crate::builtins::Presence {
                value: true,
                writable: create,
                enumerable: create,
                configurable: create,
                ..crate::builtins::Presence::default()
            },
        };
        if !crate::builtins::proxy_define_property_is_valid(extensible, &record, target_descriptor)
        {
            return Err(InterpError::Throw(type_error(
                "Proxy defineProperty trap violated the target invariant",
            )));
        }
        Ok(true)
    }

    fn initialize_instance_elements(
        &mut self,
        modules: &BytecodeGraph<'_>,
        constructor: &Value,
        instance: &Value,
    ) -> Result<(), InterpError> {
        let function = constructor.as_function().ok_or_else(|| {
            InterpError::Internal("instance element owner is not a constructor".into())
        })?;
        let templates = function.object.borrow().private_instance_elements.clone();
        let initializer = function.instance_initializer.as_deref().cloned();
        let instance_object = obj_as_object(instance)
            .ok_or_else(|| InterpError::Throw(type_error("constructed value is not an object")))?;
        install_private_elements(instance_object, &templates)?;
        if let Some(initializer) = initializer {
            self.call_value(modules, initializer, Vec::new(), instance.clone())?;
        }
        Ok(())
    }

    fn construct_builtin_value(
        &mut self,
        modules: &BytecodeGraph<'_>,
        target: &Value,
        args: &[Value],
        new_target: &Value,
        native: Option<u16>,
    ) -> Result<Option<Value>, InterpError> {
        if matches!(native, Some(crate::builtins::id::AGGREGATE_ERROR_CTOR)) {
            let prototype = self.get_property_value(
                modules,
                new_target,
                &Value::string("prototype"),
                new_target,
            )?;
            let prototype = if prototype.is_object() {
                Some(prototype)
            } else {
                self.function_realm_error_prototype(new_target, "AggregateError")?
            };
            let value = crate::builtins::aggregate_error_create(self, modules, args, prototype)?;
            set_constructor_chain(&value, target);
            return Ok(Some(value));
        }
        if matches!(native, Some(crate::builtins::id::WEAK_REF_CTOR)) {
            let target_value = args.first().cloned().unwrap_or_else(Value::undefined);
            if !crate::builtins::can_be_held_weakly(self, &target_value) {
                return Err(InterpError::Throw(type_error(
                    "WeakRef target cannot be held weakly",
                )));
            }
            let prototype = self.get_property_value(
                modules,
                new_target,
                &Value::string("prototype"),
                new_target,
            )?;
            let prototype = if prototype.is_object() {
                Some(prototype)
            } else {
                self.function_realm_weak_ref_prototype(new_target)?
            };
            let value = crate::builtins::weak_ref_create(target_value, prototype);
            set_constructor_chain(&value, target);
            return Ok(Some(value));
        }
        if matches!(
            native,
            Some(crate::builtins::id::FINALIZATION_REGISTRY_CTOR)
        ) {
            let cleanup_callback = args.first().cloned().unwrap_or_else(Value::undefined);
            if !cleanup_callback.is_function() {
                return Err(InterpError::Throw(type_error(
                    "FinalizationRegistry cleanup callback is not callable",
                )));
            }
            let prototype = self.get_property_value(
                modules,
                new_target,
                &Value::string("prototype"),
                new_target,
            )?;
            let prototype = if prototype.is_object() {
                Some(prototype)
            } else {
                self.function_realm_finalization_registry_prototype(new_target)?
            };
            let value = crate::builtins::finalization_registry_create(cleanup_callback, prototype);
            set_constructor_chain(&value, target);
            return Ok(Some(value));
        }
        let realm = self.ctx.realm.clone();
        let array_proto = self.array_prototype();
        let Some(value) =
            crate::builtins::construct_builtin(self, modules, target, args, array_proto, &realm)?
        else {
            return Ok(None);
        };
        let prototype =
            self.get_property_value(modules, new_target, &Value::string("prototype"), new_target)?;
        if prototype.is_object() {
            if let Some(object) = obj_as_object(&value) {
                object.borrow_mut().proto = Some(prototype);
            }
        } else if matches!(native, Some(crate::builtins::id::GENERATOR_FUNCTION_CTOR)) {
            if let Some(object) = obj_as_object(&value) {
                object.borrow_mut().proto =
                    self.function_realm_generator_function_prototype(new_target)?;
            }
        } else if matches!(native, Some(crate::builtins::id::ASYNC_FUNCTION_CTOR)) {
            if let Some(object) = obj_as_object(&value) {
                object.borrow_mut().proto =
                    self.function_realm_async_function_prototype(new_target)?;
            }
        } else if matches!(
            native,
            Some(crate::builtins::id::ASYNC_GENERATOR_FUNCTION_CTOR)
        ) {
            if let Some(object) = obj_as_object(&value) {
                object.borrow_mut().proto =
                    self.function_realm_async_generator_function_prototype(new_target)?;
            }
        } else if matches!(native, Some(crate::builtins::id::DATE_CTOR)) {
            if let Some(object) = obj_as_object(&value) {
                object.borrow_mut().proto = self.function_realm_date_prototype(new_target)?;
            }
        } else if matches!(native, Some(crate::builtins::id::FUNCTION_CTOR)) {
            if let Some(object) = obj_as_object(&value) {
                object.borrow_mut().proto = self.function_realm_function_prototype(new_target)?;
            }
        } else if let Some(name) = native.and_then(crate::builtins::error_ctor_name) {
            if let Some(object) = obj_as_object(&value) {
                object.borrow_mut().proto = self.function_realm_error_prototype(new_target, name)?;
            }
        } else if matches!(native, Some(crate::builtins::id::REGEXP_CTOR)) {
            if let Some(object) = obj_as_object(&value) {
                object.borrow_mut().proto = self.function_realm_regexp_prototype(new_target)?;
            }
        } else if matches!(native, Some(crate::builtins::id::PROMISE_CTOR)) {
            if let Some(object) = obj_as_object(&value) {
                object.borrow_mut().proto = self.function_realm_promise_prototype(new_target)?;
            }
        } else if obj_as_object(&value).is_some() {
            // GetPrototypeFromConstructor's realm fallback consults
            // GetFunctionRealm(newTarget), which throws a TypeError for a
            // revoked Proxy newTarget even when the constructed kind has no
            // explicit fallback branch here. `active_proxy` performs exactly
            // that revoked check (a no-op for ordinary newTargets).
            self.active_proxy(new_target)?;
        }
        if let Some(view) =
            obj_as_object(&value).and_then(|object| object.borrow().data_view.clone())
        {
            let storage = view.storage.borrow();
            if storage.detached {
                return Err(InterpError::Throw(type_error(
                    "cannot construct a DataView over a detached ArrayBuffer",
                )));
            }
            let available = storage.bytes.len().checked_sub(view.byte_offset);
            let in_bounds = match (available, view.fixed_byte_length) {
                (Some(available), Some(length)) => length <= available,
                (Some(_), None) => true,
                (None, _) => false,
            };
            if !in_bounds {
                return Err(InterpError::Throw(range_error(
                    "DataView range exceeds the buffer",
                )));
            }
        }
        let pending_buffer_allocation = obj_as_object(&value)
            .and_then(|object| object.borrow().array_buffer.clone())
            .is_some_and(|storage| storage.borrow().pending_allocation_error);
        if pending_buffer_allocation {
            return Err(InterpError::Throw(crate::builtins::error_ctor(
                &Value::undefined(),
                &[Value::string(
                    "ArrayBuffer allocation exceeds the host limit",
                )],
                "RangeError",
            )));
        }
        set_constructor_chain(&value, target);
        if matches!(
            native,
            Some(
                crate::builtins::id::MAP_CTOR
                    | crate::builtins::id::SET_CTOR
                    | crate::builtins::id::WEAK_MAP_CTOR
                    | crate::builtins::id::WEAK_SET_CTOR
            )
        ) {
            if let Some(iterable) = args.first().filter(|value| !value.is_nullish()) {
                self.initialize_collection_from_iterable(
                    modules,
                    &value,
                    iterable.clone(),
                    matches!(
                        native,
                        Some(crate::builtins::id::MAP_CTOR | crate::builtins::id::WEAK_MAP_CTOR)
                    ),
                )?;
            }
        }
        Ok(Some(value))
    }

    /// ECMAScript Construct(target, argumentsList, newTarget). All constructor
    /// entry points (`new`, `super()`, and `Reflect.construct`) share this path
    /// so allocation uses `newTarget.prototype` and the active frame observes
    /// the same `new.target` value through an inheritance chain.
    pub(crate) fn construct_value(
        &mut self,
        modules: &BytecodeGraph<'_>,
        target: Value,
        args: Vec<Value>,
        new_target: Value,
    ) -> Result<Value, InterpError> {
        let target_realm = target
            .as_function()
            .and_then(|function| function.object.borrow().function_realm)
            .unwrap_or(self.realm_id);
        self.activate_realm(target_realm)?;
        let target_function = target
            .as_function()
            .map(|f| f.clone())
            .ok_or_else(|| InterpError::Throw(type_error("value is not a constructor")))?;
        if !target_function.is_constructor
            || !new_target
                .as_function()
                .is_some_and(|function| function.is_constructor)
        {
            return Err(InterpError::Throw(type_error("value is not a constructor")));
        }

        // Proxy exotic [[Construct]] delegates to the target or invokes the
        // handler's `construct` trap. The Proxy's own function payload exists
        // only to carry callability/constructability; target execution always
        // flows through this internal-method boundary.
        if let Some(proxy) = self.active_proxy(&target)? {
            let trap = self.get_property_value(
                modules,
                &proxy.handler,
                &Value::string("construct"),
                &proxy.handler,
            )?;
            if trap.is_nullish() {
                return self.construct_value(modules, proxy.target, args, new_target);
            }
            if !trap.is_function() {
                return Err(InterpError::Throw(type_error(
                    "Proxy construct trap is not callable",
                )));
            }
            let arguments = make_array(args, self.array_prototype());
            let result = self.call_value(
                modules,
                trap,
                vec![proxy.target, arguments, new_target],
                proxy.handler,
            )?;
            if !result.is_object() {
                return Err(InterpError::Throw(type_error(
                    "Proxy construct trap must return an object",
                )));
            }
            return Ok(result);
        }

        // BoundFunctionExoticObject.[[Construct]] delegates to its target,
        // prepending bound arguments. When the bound function itself is the
        // newTarget, replace it with the target so allocation consults the
        // target's `prototype` (bound functions deliberately have no own one).
        if let Some(bound_target) = target_function.bound_target.as_deref().cloned() {
            let mut combined = target_function.bound_args.clone();
            combined.extend(args);
            let same_new_target = match (obj_as_object(&target), obj_as_object(&new_target)) {
                (Some(target), Some(new_target)) => Gc::ptr_eq(target, new_target),
                _ => false,
            };
            let effective_new_target = if same_new_target {
                bound_target.clone()
            } else {
                new_target
            };
            return self.construct_value(modules, bound_target, combined, effective_new_target);
        }

        // `%Iterator%` has deliberately unusual [[Construct]] semantics: it
        // rejects `new Iterator()` but remains usable as a base class. The
        // target/newTarget pair is only simultaneously available at this
        // boundary, so enforce the active-function identity rule here rather
        // than guessing inside the native body.
        if matches!(
            target_function.native,
            Some(crate::builtins::id::ITERATOR_CTOR)
        ) {
            let same_target = match (obj_as_object(&target), obj_as_object(&new_target)) {
                (Some(target), Some(new_target)) => Gc::ptr_eq(target, new_target),
                _ => false,
            };
            if same_target {
                return Err(InterpError::Throw(type_error(
                    "Iterator cannot be constructed directly",
                )));
            }
            let prototype = self.get_property_value(
                modules,
                &new_target,
                &Value::string("prototype"),
                &new_target,
            )?;
            let prototype = if prototype.is_object() {
                prototype
            } else {
                self.function_realm_iterator_prototype(&new_target)?
            };
            let instance = js_runtime::object::ObjectData::new_handle();
            instance.borrow_mut().proto = Some(prototype);
            let value = Value::object(instance);
            set_constructor_chain(&value, &target);
            return Ok(value);
        }

        // Wrapper/collection constructors create branded exotic values in the
        // builtin layer. Their allocation algorithms validate/coerce arguments
        // before OrdinaryCreateFromConstructor observes `newTarget.prototype`,
        // so create the branded value first and only then re-home it. When the
        // observed prototype is not an Object, retain the intrinsic prototype
        // selected by the builtin rather than falling back to Object.prototype.
        if let Some(value) = self.construct_builtin_value(
            modules,
            &target,
            &args,
            &new_target,
            target_function.native,
        )? {
            return Ok(value);
        }

        // 27.5.3.1 step 2 runs before OrdinaryCreateFromConstructor: a
        // non-callable executor must TypeError without reading
        // NewTarget.prototype (whose getter may be observably abrupt).
        if matches!(target_function.native, Some(crate::builtins::id::PROMISE_CTOR))
            && !self.is_callable_value(args.first().unwrap_or(&Value::undefined()))?
        {
            return Err(InterpError::Throw(type_error(
                "Promise executor is not callable",
            )));
        }
        let prototype = self.get_property_value(
            modules,
            &new_target,
            &Value::string("prototype"),
            &new_target,
        )?;
        let prototype = if prototype.is_object() {
            prototype
        } else if matches!(target_function.native, Some(crate::builtins::id::PROMISE_CTOR)) {
            self.function_realm_promise_prototype(&new_target)?
                .unwrap_or_else(Value::null)
        } else if let Some(name) = target_function.native.and_then(crate::builtins::error_ctor_name)
        {
            // The Error family's intrinsicDefaultProto is the constructor
            // realm's `%XxxErrorPrototype%`, not `%ObjectPrototype%`.
            self.function_realm_error_prototype(&new_target, name)?
                .unwrap_or_else(|| {
                    js_runtime::value::Value::object(js_runtime::object::ObjectData::new_handle())
                })
        } else {
            self.function_realm_object_prototype(&new_target)?
        };

        let derived = target_function.superclass.is_some();
        let this = if derived {
            Value::undefined()
        } else {
            let instance = js_runtime::object::ObjectData::new_handle();
            instance.borrow_mut().proto = Some(prototype);
            let this = Value::object(instance);
            self.initialize_instance_elements(modules, &target, &this)?;
            set_constructor_chain(&this, &target);
            this
        };
        self.call_value_mode(modules, target, args, this, true, Some(new_target))
    }

    /// CreateListFromArrayLike for host-visible invocation APIs such as
    /// `Reflect.construct`. Unlike the bytecode helper used for compiler-made
    /// argument arrays, this accepts any Object and performs observable
    /// `[[Get]]` operations for `length` and each indexed element.
    pub(crate) fn create_list_from_array_like(
        &mut self,
        modules: &BytecodeGraph<'_>,
        arguments: Value,
    ) -> Result<Vec<Value>, InterpError> {
        if !arguments.is_object() {
            return Err(InterpError::Throw(type_error(
                "argument list is not an object",
            )));
        }
        let length =
            self.get_property_value(modules, &arguments, &Value::string("length"), &arguments)?;
        let primitive = self.to_primitive(modules, length, ToPrimitiveHint::Number)?;
        let numeric = to_number_of_primitive(&primitive)?;
        let number = match numeric.data() {
            ValueData::Integer(value) => *value as f64,
            ValueData::Number(value) => *value,
            _ => unreachable!("ToNumber returned a non-number"),
        };
        let length = if number.is_nan() || number <= 0.0 {
            0
        } else {
            number.floor().min(9_007_199_254_740_991.0) as usize
        };
        // Engines may impose an implementation limit on argument-list size;
        // reject before allocation/iteration rather than risking host OOM.
        if length > 1_000_000 {
            return Err(InterpError::Throw(crate::builtins::error_ctor(
                &Value::undefined(),
                &[Value::string("argument list is too large")],
                "RangeError",
            )));
        }
        let mut values = Vec::with_capacity(length);
        for index in 0..length {
            values.push(self.get_property_value(
                modules,
                &arguments,
                &Value::string(index.to_string()),
                &arguments,
            )?);
        }
        Ok(values)
    }

    /// AddEntriesFromIterable for Map/Set construction. The adder is obtained
    /// from the newly-created receiver after its `newTarget.prototype` has been
    /// installed, so subclass overrides are observable. Every abrupt completion
    /// after iterator acquisition closes the iterator while preserving the
    /// original error.
    fn initialize_collection_from_iterable(
        &mut self,
        modules: &BytecodeGraph<'_>,
        target: &Value,
        iterable: Value,
        map: bool,
    ) -> Result<(), InterpError> {
        let adder_name = if map { "set" } else { "add" };
        let adder = self.get_property_value(modules, target, &Value::string(adder_name), target)?;
        if !adder.is_function() {
            return Err(InterpError::Throw(type_error(
                "collection adder is not callable",
            )));
        }
        let record = self.get_iterator_record(modules, iterable, false)?;
        let record = iterator_record_value(record);
        loop {
            let result = match self.iterator_step(modules, &record) {
                Ok(Some(result)) => result,
                Ok(None) => return Ok(()),
                Err(error) => {
                    self.iterator_close_on_abrupt(modules, &record);
                    return Err(error);
                }
            };
            let item = match self.iterator_value(modules, &result) {
                Ok(item) => item,
                Err(error) => {
                    self.iterator_close_on_abrupt(modules, &record);
                    return Err(error);
                }
            };
            let arguments = if map {
                if !item.is_object() {
                    self.iterator_close_on_abrupt(modules, &record);
                    return Err(InterpError::Throw(type_error(
                        "Map iterable entry is not an object",
                    )));
                }
                let key = match self.get_property_value(modules, &item, &Value::string("0"), &item)
                {
                    Ok(value) => value,
                    Err(error) => {
                        self.iterator_close_on_abrupt(modules, &record);
                        return Err(error);
                    }
                };
                let value =
                    match self.get_property_value(modules, &item, &Value::string("1"), &item) {
                        Ok(value) => value,
                        Err(error) => {
                            self.iterator_close_on_abrupt(modules, &record);
                            return Err(error);
                        }
                    };
                vec![key, value]
            } else {
                vec![item]
            };
            if let Err(error) = self.call_value(modules, adder.clone(), arguments, target.clone()) {
                self.iterator_close_on_abrupt(modules, &record);
                return Err(error);
            }
        }
    }

    /// Direct-eval syntax recognizes only the `%eval%` intrinsic of the
    /// currently running realm. A foreign realm's native has the same dispatch
    /// id but is a different function object and must take the ordinary
    /// indirect-call path.
    fn is_current_realm_eval(&self, candidate: &Value) -> bool {
        self.ctx
            .realm
            .borrow()
            .globals
            .get("eval")
            .is_some_and(|intrinsic| same_value_runtime(candidate, intrinsic))
    }

    /// ArraySpeciesCreate step 6.a: a foreign realm's intrinsic `%Array%`
    /// constructor is treated as `undefined`, causing allocation in the
    /// current realm without consulting the foreign constructor's @@species.
    pub(crate) fn is_foreign_intrinsic_array_constructor(
        &self,
        candidate: &Value,
    ) -> Result<bool, InterpError> {
        let Some(function) = candidate.as_function() else {
            return Ok(false);
        };
        let realm_id = function
            .object
            .borrow()
            .function_realm
            .unwrap_or(self.realm_id);
        if realm_id == self.realm_id {
            return Ok(false);
        }
        let context = self
            .persistent
            .borrow()
            .resolve_realm(realm_id)
            .ok_or_else(|| {
                InterpError::Internal(format!("constructor realm {realm_id:?} is not registered"))
            })?;
        let is_intrinsic = context
            .realm
            .borrow()
            .globals
            .get("Array")
            .is_some_and(|intrinsic| same_value_runtime(candidate, intrinsic));
        Ok(is_intrinsic)
    }

    /// GetPrototypeFromConstructor's intrinsic fallback uses the realm of the
    /// `newTarget` function, not the currently executing constructor/caller.
    /// GetFunctionRealm: a bound function's realm is its [[BoundTarget]]'s;
    /// a Proxy's realm is its target's (the engine materializes callable
    /// proxies as functions wrapping the target, so the ordinary lookup
    /// already lands there). Unwraps bound chains, then reads [[Realm]].
    fn constructor_realm_id(
        &self,
        constructor: &Value,
    ) -> Result<js_runtime::code::RealmId, InterpError> {
        // GetFunctionRealm step 2: a revoked Proxy has no [[ProxyHandler]] —
        // a TypeError before the target's realm is consulted.
        self.active_proxy(constructor)?;
        let mut current = constructor.clone();
        loop {
            // `(realm, bound)` — exactly one is set; the borrow of the
            // function object ends before `current` is reassigned.
            let next_or_realm = current.as_function().and_then(|function| {
                if let Some(next) = function.bound_target.as_deref() {
                    return Some((None, Some(next.clone())));
                }
                let realm = function.object.borrow().function_realm;
                realm.map(|realm| (Some(realm), None))
            });
            match next_or_realm {
                Some((Some(realm), _)) => return Ok(realm),
                Some((_, Some(next))) => current = next,
                _ => break,
            }
        }
        Ok(self.realm_id)
    }

    fn function_realm_object_prototype(&self, constructor: &Value) -> Result<Value, InterpError> {
        let realm_id = self.constructor_realm_id(constructor)?;
        let context = self
            .persistent
            .borrow()
            .resolve_realm(realm_id)
            .ok_or_else(|| {
                InterpError::Internal(format!("constructor realm {realm_id:?} is not registered"))
            })?;
        let prototype = context
            .realm
            .borrow()
            .object_proto
            .clone()
            .map(Value::object)
            .unwrap_or_else(Value::null);
        Ok(prototype)
    }

    fn function_realm_date_prototype(
        &self,
        constructor: &Value,
    ) -> Result<Option<Value>, InterpError> {
        let realm_id = self.constructor_realm_id(constructor)?;
        let context = self
            .persistent
            .borrow()
            .resolve_realm(realm_id)
            .ok_or_else(|| {
                InterpError::Internal(format!("constructor realm {realm_id:?} is not registered"))
            })?;
        let prototype = context.realm.borrow().date_proto.clone().map(Value::object);
        Ok(prototype)
    }

    /// GetPrototypeFromConstructor's `%FunctionPrototype%` fallback — used by
    /// CreateDynamicFunction, whose fallbackProto depends on the kind; only
    /// the ordinary case lands here.
    fn function_realm_function_prototype(
        &self,
        constructor: &Value,
    ) -> Result<Option<Value>, InterpError> {
        let realm_id = self.constructor_realm_id(constructor)?;
        let context = self
            .persistent
            .borrow()
            .resolve_realm(realm_id)
            .ok_or_else(|| {
                InterpError::Internal(format!("constructor realm {realm_id:?} is not registered"))
            })?;
        let prototype = context.realm.borrow().function_proto.clone();
        Ok(prototype)
    }

    fn function_realm_promise_prototype(
        &self,
        constructor: &Value,
    ) -> Result<Option<Value>, InterpError> {
        let realm_id = self.constructor_realm_id(constructor)?;
        let context = self
            .persistent
            .borrow()
            .resolve_realm(realm_id)
            .ok_or_else(|| {
                InterpError::Internal(format!("constructor realm {realm_id:?} is not registered"))
            })?;
        let prototype = context.realm.borrow().promise_proto.clone();
        Ok(prototype.map(Value::object))
    }

    fn function_realm_regexp_prototype(
        &self,
        constructor: &Value,
    ) -> Result<Option<Value>, InterpError> {
        let realm_id = self.constructor_realm_id(constructor)?;
        let context = self
            .persistent
            .borrow()
            .resolve_realm(realm_id)
            .ok_or_else(|| {
                InterpError::Internal(format!("constructor realm {realm_id:?} is not registered"))
            })?;
        let prototype = context
            .realm
            .borrow()
            .regexp_proto
            .clone()
            .map(Value::object);
        Ok(prototype)
    }

    fn function_realm_iterator_prototype(&self, constructor: &Value) -> Result<Value, InterpError> {
        let realm_id = self.constructor_realm_id(constructor)?;
        let context = self
            .persistent
            .borrow()
            .resolve_realm(realm_id)
            .ok_or_else(|| {
                InterpError::Internal(format!("constructor realm {realm_id:?} is not registered"))
            })?;
        let prototype = context
            .realm
            .borrow()
            .iterator_proto
            .clone()
            .map(Value::object)
            .ok_or_else(|| InterpError::Internal("Iterator prototype is not initialized".into()))?;
        Ok(prototype)
    }

    fn function_realm_generator_function_prototype(
        &self,
        constructor: &Value,
    ) -> Result<Option<Value>, InterpError> {
        let realm_id = self.constructor_realm_id(constructor)?;
        let context = self
            .persistent
            .borrow()
            .resolve_realm(realm_id)
            .ok_or_else(|| {
                InterpError::Internal(format!("constructor realm {realm_id:?} is not registered"))
            })?;
        let prototype = context
            .realm
            .borrow()
            .generator_function_proto
            .clone()
            .map(Value::object);
        Ok(prototype)
    }

    fn function_realm_async_generator_function_prototype(
        &self,
        constructor: &Value,
    ) -> Result<Option<Value>, InterpError> {
        let realm_id = self.constructor_realm_id(constructor)?;
        let context = self
            .persistent
            .borrow()
            .resolve_realm(realm_id)
            .ok_or_else(|| {
                InterpError::Internal(format!("constructor realm {realm_id:?} is not registered"))
            })?;
        let prototype = context
            .realm
            .borrow()
            .async_generator_function_proto
            .clone()
            .map(Value::object);
        Ok(prototype)
    }

    fn function_realm_async_function_prototype(
        &self,
        constructor: &Value,
    ) -> Result<Option<Value>, InterpError> {
        let realm_id = self.constructor_realm_id(constructor)?;
        let context = self
            .persistent
            .borrow()
            .resolve_realm(realm_id)
            .ok_or_else(|| {
                InterpError::Internal(format!("constructor realm {realm_id:?} is not registered"))
            })?;
        let prototype = context
            .realm
            .borrow()
            .async_function_proto
            .clone()
            .map(Value::object);
        Ok(prototype)
    }

    fn function_realm_error_prototype(
        &self,
        constructor: &Value,
        name: &str,
    ) -> Result<Option<Value>, InterpError> {
        let realm_id = self.constructor_realm_id(constructor)?;
        let context = self
            .persistent
            .borrow()
            .resolve_realm(realm_id)
            .ok_or_else(|| {
                InterpError::Internal(format!("constructor realm {realm_id:?} is not registered"))
            })?;
        let prototype = context.realm.borrow().error_prototypes.get(name).cloned();
        Ok(prototype)
    }

    fn function_realm_weak_ref_prototype(
        &self,
        constructor: &Value,
    ) -> Result<Option<Value>, InterpError> {
        let realm_id = self.constructor_realm_id(constructor)?;
        let context = self
            .persistent
            .borrow()
            .resolve_realm(realm_id)
            .ok_or_else(|| {
                InterpError::Internal(format!("constructor realm {realm_id:?} is not registered"))
            })?;
        let prototype = context
            .realm
            .borrow()
            .weak_ref_proto
            .clone()
            .map(Value::object);
        Ok(prototype)
    }

    fn function_realm_finalization_registry_prototype(
        &self,
        constructor: &Value,
    ) -> Result<Option<Value>, InterpError> {
        let realm_id = self.constructor_realm_id(constructor)?;
        let context = self
            .persistent
            .borrow()
            .resolve_realm(realm_id)
            .ok_or_else(|| {
                InterpError::Internal(format!("constructor realm {realm_id:?} is not registered"))
            })?;
        let prototype = context
            .realm
            .borrow()
            .finalization_registry_proto
            .clone()
            .map(Value::object);
        Ok(prototype)
    }

    pub(crate) fn function_realm_disposable_stack_prototype(
        &self,
        constructor: &Value,
        async_family: bool,
    ) -> Result<Option<Value>, InterpError> {
        let realm_id = self.constructor_realm_id(constructor)?;
        let context = self
            .persistent
            .borrow()
            .resolve_realm(realm_id)
            .ok_or_else(|| {
                InterpError::Internal(format!("constructor realm {realm_id:?} is not registered"))
            })?;
        let realm = context.realm.borrow();
        let prototype = if async_family {
            realm.async_disposable_stack_proto.clone()
        } else {
            realm.disposable_stack_proto.clone()
        }
        .map(Value::object);
        Ok(prototype)
    }

    pub(crate) fn function_realm_shadow_realm_prototype(
        &self,
        constructor: &Value,
    ) -> Result<Option<Value>, InterpError> {
        let realm_id = self.constructor_realm_id(constructor)?;
        let context = self
            .persistent
            .borrow()
            .resolve_realm(realm_id)
            .ok_or_else(|| {
                InterpError::Internal(format!("constructor realm {realm_id:?} is not registered"))
            })?;
        let prototype = context
            .realm
            .borrow()
            .shadow_realm_proto
            .clone()
            .map(Value::object);
        Ok(prototype)
    }

    /// Call a JS `callee` with `args`/`this` and run it to completion
    /// synchronously (used by native builtins that take callbacks, e.g.
    /// `Array.map`). Runs a sub-dispatch loop until the callee's frame returns,
    /// then pops and returns its return value.
    pub(crate) fn call_value(
        &mut self,
        modules: &BytecodeGraph<'_>,
        callee: Value,
        args: Vec<Value>,
        this: Value,
    ) -> Result<Value, InterpError> {
        self.call_value_mode(modules, callee, args, this, false, None)
    }

    fn call_value_mode(
        &mut self,
        modules: &BytecodeGraph<'_>,
        callee: Value,
        args: Vec<Value>,
        this: Value,
        is_construct: bool,
        new_target: Option<Value>,
    ) -> Result<Value, InterpError> {
        let caller_realm = self.realm_id;
        let host_frame = self.frames.is_empty();
        if host_frame {
            // A PromiseJob callback may be a Script/eval function (code !=
            // NULL) whose bytecode lives in the code store, or a module-graph
            // function resolved via `module_index`. The host frame is
            // transient — `invoke` re-resolves the callee — but it must carry
            // the retained handle so any step it runs finds valid bytecode.
            let (graph_slot, code, retained, span, instance) = match callee.as_function() {
                Some(f) if !f.code.is_null() => {
                    let rc = self
                        .persistent
                        .borrow()
                        .resolve_code(f.code)
                        .ok_or_else(|| {
                            InterpError::Internal("host callback CodeId not registered".into())
                        })?;
                    let span = rc.main.span;
                    // Bytecode resolves by `CodeId` (Stored), so no graph slot is
                    // consulted — `None` is correct for both Script/eval callbacks
                    // and module functions whose instance mapping is gone.
                    (None, f.code, Some(rc), span, None)
                }
                Some(f) => {
                    // No CodeId → bytecode must come from the active graph, which
                    // needs a real slot. Propagate `None` when the instance is not
                    // in this graph (a stale callback whose mapping is gone); the
                    // span falls back to DUMMY and any later host-graph op errors
                    // rather than aliasing slot 0.
                    let graph_slot = f.module_instance.and_then(|id| self.slot_for(id));
                    let span = match graph_slot {
                        Some(slot) => match self.module_ptr(modules, slot) {
                            Some(p) => unsafe { &*p }.main.span,
                            None => js_syntax::Span::DUMMY,
                        },
                        None => js_syntax::Span::DUMMY,
                    };
                    let instance = f.module_instance;
                    (
                        graph_slot,
                        js_runtime::code::CodeId::NULL,
                        None,
                        span,
                        instance,
                    )
                }
                None => (
                    None,
                    js_runtime::code::CodeId::NULL,
                    None,
                    js_syntax::Span::DUMMY,
                    None,
                ),
            };
            let mut frame = CallFrame::for_module(graph_slot, 0, 0, span);
            frame.realm_id = Some(self.realm_id);
            frame.module_instance = instance;
            if let Some(module) = retained {
                frame.set_stored_code(code, module);
            }
            self.frames.push(frame);
        }
        let target = self.frames.len();
        // `invoke` returns `Err` directly for a native throw, a non-callable
        // callee, the call-depth limit, or a missing module. Route it through
        // the same handler path as a step-time throw so an enclosing try/catch
        // catches it exactly once (no pending-error side channel).
        let invoke_result = self.invoke(modules, callee, args, this, is_construct, new_target);
        self.activate_realm(caller_realm)?;
        if let Err(e) = invoke_result {
            if let Err(e) = self.handle_exception(modules, e, target) {
                if host_frame {
                    self.frames.clear();
                }
                return Err(e);
            }
        }
        // `invoke` may have pushed a frame (bytecode callee) or already pushed
        // a result (native/done-generator). Step until the frame unwinds.
        while self.frames.len() > target {
            match self.step(modules) {
                Ok(Step::More) => {}
                Ok(Step::Done(_)) => break,
                Ok(Step::Suspend(_)) => unreachable!("nested module execution cannot suspend"),
                Err(e) => match self.handle_exception(modules, e, target) {
                    Ok(()) => {} // caught inside the callee
                    Err(e) => {
                        if host_frame {
                            self.frames.clear();
                        }
                        return Err(e);
                    } // escaped the callee → propagate
                },
            }
        }
        // The callee's return value now sits on top of the caller's stack.
        let value = self.top().stack.pop();
        if host_frame {
            self.frames.pop();
        }
        self.activate_realm(caller_realm)?;
        Ok(value)
    }

    /// Resolve GetSuperBase from the active method environment without reading
    /// `this`. SuperProperty evaluation reads actualThis before evaluating a
    /// computed key, then calls GetSuperBase after that expression; keeping
    /// these operations separate lets bytecode preserve that exact order.
    fn super_base_value(&self) -> Result<Value, InterpError> {
        let frame = self.frames.last().unwrap();
        let base = if let Some(home_object) = &frame.home_object {
            obj_as_object(home_object)
                .and_then(|object| object.borrow().proto.clone())
                .unwrap_or_else(Value::null)
        } else if let Some(base) = &frame.super_base {
            base.clone()
        } else if let Some(superclass) = &frame.superclass {
            get_property(superclass, &Value::string("prototype"))
        } else {
            return Err(InterpError::Throw(type_error(
                "super property access has no superclass",
            )));
        };
        Ok(base)
    }

    pub(crate) fn enqueue_promise_job(&mut self, job: PromiseJob) {
        self.jobs.push_back(job);
    }

    /// Settle the current request (its promise has been fulfilled/rejected)
    /// and, if another request is queued, start it via the microtask queue
    /// (AsyncGeneratorResumeNext). `active_request` must be `None` here — the
    /// settled request's promise is owned by whoever settled it and was already
    /// drained from `active_request`. AsyncGeneratorResumeNext advances the
    /// queue before returning to unrelated Promise reactions, so the internal
    /// continuation is inserted at the front of the VM job queue.
    fn finish_async_generator_request(&mut self, generator: Gc<GeneratorState>) {
        let next = {
            let mut state = generator.borrow_mut();
            let async_state = state.async_state.as_mut().expect("async generator state");
            debug_assert!(
                async_state.active_request.is_none(),
                "finish_async_generator_request with an active request"
            );
            async_state.queue.pop_front()
        };
        if let Some(request) = next {
            self.jobs
                .push_front(PromiseJob::AsyncGeneratorRequest { generator, request });
        }
    }

    fn drain_jobs(&mut self, modules: &BytecodeGraph<'_>) -> Result<(), InterpError> {
        self.drain_promise_jobs_up_to(modules, usize::MAX)
    }

    fn drain_promise_jobs_up_to(
        &mut self,
        modules: &BytecodeGraph<'_>,
        limit: usize,
    ) -> Result<(), InterpError> {
        let mut remaining = limit;
        while remaining > 0 {
            let Some(job) = self.jobs.pop_front() else {
                break;
            };
            remaining -= 1;
            match job {
                PromiseJob::Reaction {
                    reaction,
                    argument,
                    rejected,
                } => {
                    if let Some(await_id) = reaction.await_id {
                        self.resume_async_continuation(modules, await_id, argument, rejected)?;
                        continue;
                    }
                    if let Some(element) = reaction.promise_all {
                        if rejected {
                            let result = element.state.borrow().result.clone();
                            crate::builtins::reject_promise(self, result, argument);
                            continue;
                        }
                        let completed = {
                            let mut state = element.state.borrow_mut();
                            if state.already_called[element.index] {
                                None
                            } else {
                                state.already_called[element.index] = true;
                                state.values[element.index] = argument;
                                state.remaining =
                                    state.remaining.checked_sub(1).ok_or_else(|| {
                                        InterpError::Internal(
                                            "Promise.all remaining count underflowed".into(),
                                        )
                                    })?;
                                (state.remaining == 0)
                                    .then(|| (state.result.clone(), state.values.clone()))
                            }
                        };
                        if let Some((result, values)) = completed {
                            let array = make_array(values, self.array_prototype());
                            crate::builtins::fulfill_promise(self, result, array);
                        }
                        continue;
                    }
                    let handler = if rejected {
                        reaction.on_rejected.clone()
                    } else {
                        reaction.on_fulfilled.clone()
                    };
                    let outcome = match handler {
                        Some(handler) => self
                            .call_value(
                                modules,
                                handler,
                                vec![argument.clone()],
                                Value::undefined(),
                            )
                            .map(|value| (false, value)),
                        None => Ok((rejected, argument)),
                    };
                    match outcome {
                        Ok((true, value)) => match &reaction.capability {
                            Some(capability) => {
                                self.call_value(
                                    modules,
                                    capability.reject.clone(),
                                    vec![value],
                                    Value::undefined(),
                                )?;
                            }
                            None => {
                                crate::builtins::reject_promise(self, reaction.result, value)
                            }
                        },
                        Ok((false, value)) => match &reaction.capability {
                            Some(capability) => {
                                self.call_value(
                                    modules,
                                    capability.resolve.clone(),
                                    vec![value],
                                    Value::undefined(),
                                )?;
                            }
                            None => {
                                crate::builtins::resolve_promise(
                                    self, modules, reaction.result, value,
                                )?;
                            }
                        },
                        Err(InterpError::Throw(value)) => match &reaction.capability {
                            Some(capability) => {
                                self.call_value(
                                    modules,
                                    capability.reject.clone(),
                                    vec![value],
                                    Value::undefined(),
                                )?;
                            }
                            None => {
                                crate::builtins::reject_promise(self, reaction.result, value)
                            }
                        },
                        Err(error) => return Err(error),
                    }
                }
                PromiseJob::ResolveThenable {
                    promise,
                    thenable,
                    then,
                } => {
                    let (resolve, reject) = crate::builtins::resolving_functions(self, &promise);
                    if let Err(error) = self.call_value(
                        modules,
                        then,
                        vec![resolve, reject.clone()],
                        thenable,
                    ) {
                        match error {
                            // 27.5.2.2 step 3: reject *through the resolving
                            // function* — a pair already used by an
                            // exception-after-resolve inside `then` is a no-op.
                            InterpError::Throw(reason) => {
                                if let Err(error) = self.call_value(
                                    modules,
                                    reject,
                                    vec![reason],
                                    Value::undefined(),
                                ) {
                                    return Err(error);
                                }
                            }
                            error => return Err(error),
                        }
                    }
                }
                PromiseJob::AsyncGeneratorRequest { generator, request } => {
                    // This is a QUEUED request now starting. It is not active
                    // yet; install it as the active request before running the
                    // body so a nested `.next()` during the request queues.
                    {
                        let mut state = generator.borrow_mut();
                        let async_state =
                            state.async_state.as_mut().expect("async generator state");
                        debug_assert!(
                            async_state.active_request.is_none(),
                            "starting queued request while one is active"
                        );
                        async_state.active_request = Some(request.clone());
                    }
                    if generator.borrow().done {
                        match request.kind {
                            GeneratorResumeKind::Throw => crate::builtins::reject_promise(
                                self,
                                request.promise.clone(),
                                request.value,
                            ),
                            GeneratorResumeKind::Return => crate::builtins::fulfill_promise(
                                self,
                                request.promise.clone(),
                                iter_result(request.value, true),
                            ),
                            GeneratorResumeKind::Next => crate::builtins::fulfill_promise(
                                self,
                                request.promise.clone(),
                                iter_result(Value::undefined(), true),
                            ),
                        }
                        {
                            let mut state = generator.borrow_mut();
                            state.async_state.as_mut().unwrap().active_request = None;
                        }
                        self.finish_async_generator_request(generator);
                        continue;
                    }
                    let target_depth = self.frames.len();
                    let caller_stack_depth = self.frames.last().map(|frame| frame.stack.depth());
                    self.checkout_generator(
                        generator.clone(),
                        request.kind,
                        request.value.clone(),
                    )?;
                    self.top().async_generator_promise = Some(request.promise);
                    if request.kind == GeneratorResumeKind::Return {
                        self.suspend_async_generator_return_request(modules, request.value)?;
                    }
                    while self.frames.len() > target_depth {
                        match self.step(modules) {
                            Ok(Step::More) => {}
                            Ok(Step::Done(_)) => break,
                            Ok(Step::Suspend(_)) => {
                                return Err(InterpError::Internal(
                                    "async generator request entered module suspension".into(),
                                ))
                            }
                            Err(error) => self.handle_exception(modules, error, target_depth)?,
                        }
                    }
                    if let (Some(depth), Some(caller)) =
                        (caller_stack_depth, self.frames.last_mut())
                    {
                        while caller.stack.depth() > depth {
                            caller.stack.pop();
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Route a settled await's result per its [`AsyncAwaitSite`]. The SINGLE
    /// source of completion-precedence logic, shared by the in-frame
    /// continuation resume (`resume_async_continuation`) and the top-level
    /// module resume (`resume_module_in_graph`) — so a `for await`
    /// AsyncIteratorClose obeys "the original Throw always wins over a close
    /// rejection / non-object / getter-or-call abrupt" at ANY frame depth.
    /// Called AFTER the frame is restored and (for a fulfilled Plain await with
    /// `push_result`) the value pushed onto the stack; `target_depth` is the
    /// floor `handle_exception` may not pop below (0 for a module frame).
    fn route_await_completion(
        &mut self,
        modules: &BytecodeGraph<'_>,
        site: &AsyncAwaitSite,
        push_result: bool,
        argument: Value,
        rejected: bool,
        target_depth: usize,
    ) -> Result<(), InterpError> {
        match site {
            AsyncAwaitSite::Plain => {
                if rejected {
                    if push_result {
                        // An ordinary `await` rejection: inject a throw at the
                        // await point, catchable by an enclosing try/catch.
                        self.handle_exception(modules, InterpError::Throw(argument), target_depth)?;
                    } else {
                        // An async disposer rejected: record its reason as the
                        // pending throw completion so the resumed
                        // `DisposeResources` aggregates it (into
                        // `%SuppressedError%` when one is already pending). No
                        // handler to route through.
                        self.top().completion =
                            Some(js_runtime::value::Completion::Throw(argument));
                    }
                }
            }
            AsyncAwaitSite::AsyncIterClose { completion } => {
                // Post-await validation of a `for await` close runs HERE (no
                // opcode replay). `completion` is the ORIGINAL completion that
                // crossed the close.
                let is_throw = matches!(completion, Some(Completion::Throw(_)));
                if !rejected {
                    // `return()` fulfilled. A non-object result throws UNLESS
                    // the original completion was a Throw (the original body
                    // throw wins, re-raised by the surrounding finally).
                    if !is_throw && !argument.is_object() {
                        self.handle_exception(
                            modules,
                            InterpError::Throw(type_error(
                                "iterator return result is not an object",
                            )),
                            target_depth,
                        )?;
                    }
                    // Else fall through: `frame.completion` still holds the
                    // original (None/Return/Throw) and propagates via the
                    // following FinallyEnd / break jump.
                } else if !is_throw {
                    // `return()` rejected on a break/return/normal close → the
                    // close error overrides the original completion.
                    self.handle_exception(modules, InterpError::Throw(argument), target_depth)?;
                }
                // rejected && is_throw: a body `throw` wins — the close
                // rejection is suppressed. `frame.completion` already holds the
                // original Throw; the surrounding finally re-raises it.
            }
        }
        Ok(())
    }

    fn resume_async_continuation(
        &mut self,
        modules: &BytecodeGraph<'_>,
        await_id: u64,
        argument: Value,
        rejected: bool,
    ) -> Result<(), InterpError> {
        // An async-generator await reaction: dispatch on the recorded await-site.
        if let Some(continuation) = self.suspended_async_generators.remove(&await_id) {
            return self.resume_async_generator_await(
                modules,
                continuation.generator,
                argument,
                rejected,
            );
        }

        let continuation = self.suspended_async.remove(&await_id).ok_or_else(|| {
            InterpError::Internal(format!("missing async continuation {await_id}"))
        })?;
        let target_depth = self.frames.len();
        let caller_stack_depth = self.frames.last().map(|frame| frame.stack.depth());
        let push_result = continuation.push_result;
        let site = continuation.site.clone();
        let mut frame = continuation.frame;
        if !rejected && push_result {
            frame.stack.push(argument.clone());
        }
        // A resumed `DisposeResources` suspension carries its in-flight disposal
        // (remaining records + aggregation chain + pending completion). The pc
        // replays the `DisposeResources` instruction; stash the continuation on
        // the frame so `dispose_scope` resumes it rather than starting fresh
        // (which would lose the already-disposed records).
        frame.dispose_continuation = continuation.dispose;
        self.frames.push(frame);
        // Route the settled result through the SAME completion router the
        // top-level module resume uses, so a `for await` close (AsyncIterClose)
        // obeys "original Throw wins" uniformly regardless of frame depth.
        self.route_await_completion(
            modules,
            &site,
            push_result,
            argument,
            rejected,
            target_depth,
        )?;
        while self.frames.len() > target_depth {
            match self.step(modules) {
                Ok(Step::More) => {}
                Ok(Step::Done(_)) => break,
                Ok(Step::Suspend(_)) => {
                    return Err(InterpError::Internal(
                        "ordinary async continuation entered module suspension".into(),
                    ))
                }
                Err(error) => self.handle_exception(modules, error, target_depth)?,
            }
        }
        if let (Some(depth), Some(caller)) = (caller_stack_depth, self.frames.last_mut()) {
            while caller.stack.depth() > depth {
                caller.stack.pop();
            }
        }
        Ok(())
    }

    /// Resume an async generator whose await reaction fired. The await-site
    /// (recorded in `async_state.await_site`) determines the behavior:
    ///
    /// - `YieldValue` FULFILLED: ONLY the active request's IteratorResult is
    ///   completed (`{value, done:false}`); the body stays suspended at the
    ///   `yield`. The next consumer request resumes the body.
    /// - `YieldValue` REJECTED: the rejection is injected as a Throw completion
    ///   at the `yield` expression (so a `try/catch` can catch it); if it
    ///   escapes the body, the active request promise rejects.
    /// - `ReturnExpression` FULFILLED: resume at the bytecode `Return` with the
    ///   settled value, preserving the body's `finally` completion routing.
    /// - `DelegateResult` / `DelegateValue` / `CloseResult` / `ReturnValue`
    ///   FULFILLED: the settled value is pushed onto the frame stack and the
    ///   body is resumed at the `yield*` instruction (which consumes the site).
    ///   A REJECTION at a yield* await is injected as a Throw at the `yield*`.
    ///
    /// The active request promise is never resolved here for the fulfilled
    /// cases that resume the body — it stays owned by `active_request`.
    fn resume_async_generator_await(
        &mut self,
        modules: &BytecodeGraph<'_>,
        generator: Gc<GeneratorState>,
        argument: Value,
        rejected: bool,
    ) -> Result<(), InterpError> {
        let site = {
            let state = generator.borrow();
            state
                .async_state
                .as_ref()
                .expect("resumed async generator has no state")
                .await_site
                .clone()
        };
        let Some(site) = site else {
            return Err(InterpError::Internal(
                "async generator await reaction without an await-site".into(),
            ));
        };
        let request_promise = {
            let state = generator.borrow();
            state
                .async_state
                .as_ref()
                .and_then(|s| s.active_request.as_ref())
                .map(|r| r.promise.clone())
        };

        // ---- Fulfilled plain `yield v`: complete the active request ONLY ----
        if !rejected && matches!(site, js_runtime::value::AsyncGeneratorAwaitSite::YieldValue) {
            {
                let mut state = generator.borrow_mut();
                state.async_state.as_mut().unwrap().await_site = None;
            }
            if let Some(promise) = request_promise {
                crate::builtins::fulfill_promise(self, promise, iter_result(argument, false));
            }
            self.take_active_request(&generator);
            self.finish_async_generator_request(generator);
            return Ok(());
        }

        // ---- `yield* .return(v)` with no delegate return(): complete ----
        if !rejected
            && matches!(
                site,
                js_runtime::value::AsyncGeneratorAwaitSite::ReturnValue
            )
        {
            {
                let mut state = generator.borrow_mut();
                state.async_state.as_mut().unwrap().await_site = None;
            }
            let mut frame = self.checkout_generator_frame(generator.clone())?;
            frame.async_generator_promise = request_promise;
            self.frames.push(frame);
            let _ = self.complete_generator_request(argument)?;
            return Ok(());
        }

        // ---- Rejected await: inject a Throw at the yield/yield* expression ----
        if rejected {
            {
                let mut state = generator.borrow_mut();
                state.async_state.as_mut().unwrap().await_site = None;
            }
            let target_depth = self.frames.len();
            let caller_stack_depth = self.frames.last().map(|frame| frame.stack.depth());
            let mut frame = self.checkout_generator_frame(generator.clone())?;
            frame.async_generator_promise = request_promise;
            frame.stack.push(argument.clone());
            self.frames.push(frame);
            // The body's try/catch (if any) catches it. If it escapes, the
            // generator frame's `async_generator_promise` makes
            // `handle_exception` reject the active request and finish.
            match self.handle_exception(modules, InterpError::Throw(argument.clone()), target_depth)
            {
                Ok(()) => {}
                Err(InterpError::Throw(_)) => {
                    self.reject_generator_promise(generator, InterpError::Throw(argument))?;
                    return Ok(());
                }
                Err(other) => return Err(other),
            }
            while self.frames.len() > target_depth {
                match self.step(modules) {
                    Ok(Step::More) => {}
                    Ok(Step::Done(_)) => break,
                    Ok(Step::Suspend(_)) => {
                        return Err(InterpError::Internal(
                            "async generator rejection continuation entered module suspension"
                                .into(),
                        ))
                    }
                    Err(error) => {
                        self.handle_exception(modules, error, target_depth)?;
                    }
                }
            }
            if let (Some(depth), Some(caller)) = (caller_stack_depth, self.frames.last_mut()) {
                while caller.stack.depth() > depth {
                    caller.stack.pop();
                }
            }
            return Ok(());
        }

        // AsyncGeneratorUnwrapYieldResumption awaits a consumer's return
        // value before delivering the Return completion to the suspended
        // body. Re-enter through the normal generator checkout so `finally`
        // and `yield*` observe a real Return resumption carrying the settled
        // value.
        if matches!(
            site,
            js_runtime::value::AsyncGeneratorAwaitSite::ResumeReturn
        ) {
            generator
                .borrow_mut()
                .async_state
                .as_mut()
                .unwrap()
                .await_site = None;
            let target_depth = self.frames.len();
            let caller_stack_depth = self.frames.last().map(|frame| frame.stack.depth());
            self.checkout_generator(generator.clone(), GeneratorResumeKind::Return, argument)?;
            self.top().async_generator_promise = request_promise;
            while self.frames.len() > target_depth {
                match self.step(modules) {
                    Ok(Step::More) => {}
                    Ok(Step::Done(_)) => break,
                    Ok(Step::Suspend(_)) => {
                        return Err(InterpError::Internal(
                            "async generator return continuation entered module suspension".into(),
                        ));
                    }
                    Err(error) => self.handle_exception(modules, error, target_depth)?,
                }
            }
            if let (Some(depth), Some(caller)) = (caller_stack_depth, self.frames.last_mut()) {
                while caller.stack.depth() > depth {
                    caller.stack.pop();
                }
            }
            return Ok(());
        }

        // Unlike the yield* sites below, a ReturnExpression resumes after its
        // dedicated await opcode. Clear the site before running the following
        // Return; there is no replaying instruction that would consume it.
        if matches!(
            site,
            js_runtime::value::AsyncGeneratorAwaitSite::ReturnExpression
        ) {
            generator
                .borrow_mut()
                .async_state
                .as_mut()
                .unwrap()
                .await_site = None;
        }

        // ---- Fulfilled body await: resume the body. `step_yield_star`
        // consumes a delegation await-site; ReturnExpression was cleared
        // above and resumes at the following Return. The active request
        // promise stays pending until the body completes.
        let target_depth = self.frames.len();
        let caller_stack_depth = self.frames.last().map(|frame| frame.stack.depth());
        let mut frame = self.checkout_generator_frame(generator.clone())?;
        frame.async_generator_promise = request_promise;
        frame.stack.push(argument.clone());
        self.frames.push(frame);
        while self.frames.len() > target_depth {
            match self.step(modules) {
                Ok(Step::More) => {}
                Ok(Step::Done(_)) => break,
                Ok(Step::Suspend(_)) => {
                    return Err(InterpError::Internal(
                        "async generator continuation entered module suspension".into(),
                    ))
                }
                Err(error) => self.handle_exception(modules, error, target_depth)?,
            }
        }
        if let (Some(depth), Some(caller)) = (caller_stack_depth, self.frames.last_mut()) {
            while caller.stack.depth() > depth {
                caller.stack.pop();
            }
        }
        Ok(())
    }

    /// Await a consumer `.return(value)` before injecting the Return
    /// completion into a suspended async generator. No bytecode instruction
    /// has run in the checked-out frame, so checking it in here preserves the
    /// exact suspension point. The reaction checks it out again with the
    /// settled value as a Return resumption.
    fn suspend_async_generator_return_request(
        &mut self,
        modules: &BytecodeGraph<'_>,
        value: Value,
    ) -> Result<(), InterpError> {
        match self.suspend_generator(
            modules,
            value,
            false,
            SuspendYield::AsyncAwait(js_runtime::value::AsyncGeneratorAwaitSite::ResumeReturn),
        )? {
            Step::More => Ok(()),
            Step::Done(_) | Step::Suspend(_) => Err(InterpError::Internal(
                "async generator return await produced an invalid dispatch outcome".into(),
            )),
        }
    }

    /// Check out a suspended generator's frame WITHOUT applying a resume
    /// completion (the await continuation drives the resume itself). The frame
    /// resumes at the saved PC; the `yield*` instruction consumes the
    /// await-site on re-entry, and a plain `yield` re-await-checks the value.
    fn checkout_generator_frame(
        &mut self,
        gen: Gc<GeneratorState>,
    ) -> Result<CallFrame, InterpError> {
        let (
            realm_id,
            module_instance,
            code,
            func_index,
            pc,
            locals,
            stack,
            upvalues,
            dynamic_environment,
            outer_dynamic_environments,
            with_environments,
            binding_references,
            statement_completion,
            private_brands,
            private_environment_stack,
            this,
            captured_this,
            home_object,
            reject_eval_arguments,
            try_stack,
            pending_completion,
        ) = {
            let mut s = gen.borrow_mut();
            (
                s.realm_id,
                s.module_instance,
                s.code,
                s.func_index,
                s.pc,
                std::mem::take(&mut s.locals),
                std::mem::take(&mut s.stack),
                std::mem::take(&mut s.upvalues),
                s.dynamic_environment.clone(),
                std::mem::take(&mut s.outer_dynamic_environments),
                std::mem::take(&mut s.with_environments),
                std::mem::take(&mut s.binding_references),
                s.statement_completion.take(),
                std::mem::take(&mut s.private_brands),
                std::mem::take(&mut s.private_environment_stack),
                s.this.clone(),
                s.captured_this.take(),
                s.home_object.take(),
                s.reject_eval_arguments,
                std::mem::take(&mut s.try_stack),
                s.pending_completion.take(),
            )
        };
        // Resolve the generator's Module Record identity to the active graph's
        // slot, propagating `None`. A generator suspended across a `run_module`
        // boundary (its mapping gone) resumes by `CodeId` (Stored) on captured
        // cells; `graph_slot` stays `None`, and a host-graph op — which such a
        // resume never makes — would error rather than alias slot 0.
        let graph_slot = module_instance.and_then(|id| self.slot_for(id));
        let mut frame =
            CallFrame::for_module(graph_slot, func_index as usize, 0, js_syntax::Span::DUMMY);
        frame.realm_id = Some(realm_id);
        frame.module_instance = module_instance;
        if !code.is_null() {
            frame.set_stored_code(code, self.resolve_frame_code(code)?);
        }
        frame.pc = pc;
        frame.locals = locals;
        frame.upvalues = upvalues;
        frame.dynamic_environment = dynamic_environment;
        frame.outer_dynamic_environments = outer_dynamic_environments;
        frame.with_environments = with_environments;
        frame.binding_references = binding_references;
        frame.statement_completion = statement_completion;
        frame.private_brands = private_brands;
        frame.private_environment_stack = private_environment_stack;
        frame.this = this.clone();
        frame.this_binding = js_runtime::value::Cell::mutable(this);
        frame.captured_this = captured_this;
        frame.home_object = home_object;
        frame.reject_eval_arguments = reject_eval_arguments;
        frame.generator = Some(gen);
        frame.try_stack = try_stack
            .into_iter()
            .map(|state| crate::frame::ActiveTry {
                catch_pc: state.catch_pc,
                finally_pc: state.finally_pc,
            })
            .collect();
        frame.completion = pending_completion;
        for v in stack {
            frame.stack.push(v);
        }
        Ok(frame)
    }

    /// Reject an async generator's ACTIVE request promise when its body throws
    /// with no catch (used when a resumed continuation throws). The active
    /// request is completed (never popped from the queue — the active request
    /// is the one running, so it is exactly the one to reject); a queued
    /// request is NOT touched.
    fn reject_generator_promise(
        &mut self,
        generator: Gc<GeneratorState>,
        error: InterpError,
    ) -> Result<(), InterpError> {
        let InterpError::Throw(reason) = error else {
            return Err(error);
        };
        let promise = {
            let mut state = generator.borrow_mut();
            state.done = true;
            state.executing = false;
            state.delegate = None;
            let async_state = state.async_state.as_mut().expect("async generator state");
            async_state.await_site = None;
            async_state.active_request.take().map(|r| r.promise)
        };
        if let Some(promise) = promise {
            crate::builtins::reject_promise(self, promise.clone(), reason);
            self.finish_async_generator_request(generator);
        }
        Ok(())
    }

    pub(crate) fn ensure_deferred_namespace(
        &mut self,
        modules: &BytecodeGraph<'_>,
        value: &Value,
    ) -> Result<(), InterpError> {
        let module_index = match value.data() {
            ValueData::Object(object) => object.borrow().deferred_module,
            _ => None,
        };
        let Some(module_index) = module_index else {
            return Ok(());
        };
        // Status + cached error are the single source of truth (shared with the
        // engine's evaluation driver). An already-evaluated module needs no work.
        match self.module_status(module_index)? {
            ModuleStatus::Evaluated => return Ok(()),
            // A module that previously threw re-throws the SAME cached error
            // object — its body is never re-run. The engine's `fail_module` and
            // `evaluate_deferred_sync` both cache the original value on the
            // shared table, so a later namespace `[[Get]]` and a
            // `dynamic import(...)` see one and the same error.
            ModuleStatus::Errored => {
                let cached = self
                    .module_cached_error(module_index)?
                    .unwrap_or_else(|| type_error("deferred module evaluation failed"));
                return Err(InterpError::Throw(cached));
            }
            _ => {}
        }
        // ECMA-262 import-defer EnsureDeferredNamespaceEvaluation: if the module
        // is not yet evaluated and cannot be synchronously evaluated RIGHT NOW
        // (it is mid-evaluation / mid-async-evaluation, has a top-level `await`,
        // or one of its requested dependencies is not sync-ready), a namespace
        // [[Get]] MUST throw TypeError. It must NOT attempt to run a possibly-
        // suspending module inline (the old nested-`step` path panicked here on
        // TLA via `unreachable!("nested module execution cannot suspend")`).
        let mut seen = std::collections::HashSet::new();
        if !self.ready_for_sync_execution(module_index, &mut seen)? {
            return Err(InterpError::Throw(type_error(
                "Cannot evaluate deferred module synchronously: it is evaluating, \
                 awaits, or a requested dependency is not ready",
            )));
        }
        // ReadyForSyncExecution is true → the module and its whole requested-dep
        // cone are Linked with no top-level await, so running them here CANNOT
        // suspend. This is the ONLY path that uses a nested `step` loop, and it
        // is gated so Suspend is unreachable.
        self.evaluate_deferred_sync(modules, module_index)
    }

    /// Deferred namespace operations treat symbols and the special `then`
    /// lookup as ordinary namespace keys. Every other string key first obtains
    /// the module's export list, which synchronously evaluates the deferred
    /// module when possible.
    pub(crate) fn ensure_deferred_namespace_for_key(
        &mut self,
        modules: &BytecodeGraph<'_>,
        value: &Value,
        key: &Value,
    ) -> Result<(), InterpError> {
        let is_deferred =
            obj_as_object(value).is_some_and(|object| object.borrow().deferred_module.is_some());
        if !is_deferred
            || matches!(key.data(), ValueData::Symbol(_))
            || matches!(key.data(), ValueData::String(name) if name.as_str() == "then")
        {
            return Ok(());
        }
        self.ensure_deferred_namespace(modules, value)
    }

    /// The shared evaluation-state table, or `Internal` when no module graph is
    /// configured (Script/eval — a deferred namespace is never observed there,
    /// so a read at that point is a corrupted invariant, NOT a silent `Unlinked`).
    fn eval_state_table(
        &self,
    ) -> Result<&Rc<RefCell<Vec<crate::ModuleEvaluationState>>>, InterpError> {
        self.evaluation_status.as_ref().ok_or_else(|| {
            InterpError::Internal(
                "deferred-namespace status read/written with no module evaluation state table"
                    .into(),
            )
        })
    }

    /// Read a module's evaluation status from the shared table (single source).
    /// A missing table or an out-of-bounds index is an `Internal` error — the
    /// graph and the status table MUST stay slot-parallel, so a mismatch is a
    /// bug to surface, never a silent fallback to `Unlinked` (which would mask
    /// the corruption and re-evaluate, or skip, the wrong module).
    fn module_status(&self, index: usize) -> Result<ModuleStatus, InterpError> {
        let state = self.eval_state_table()?.borrow();
        if index >= state.len() {
            return Err(InterpError::Internal(format!(
                "module evaluation state index {index} out of bounds (len {})",
                state.len()
            )));
        }
        Ok(state[index].status)
    }

    /// Read a module's cached evaluation error (`None` unless `Errored`). Same
    /// bounds contract as [`module_status`](Self::module_status).
    fn module_cached_error(&self, index: usize) -> Result<Option<Value>, InterpError> {
        let state = self.eval_state_table()?.borrow();
        if index >= state.len() {
            return Err(InterpError::Internal(format!(
                "module evaluation state index {index} out of bounds (len {})",
                state.len()
            )));
        }
        Ok(state[index].error.clone())
    }

    /// Write a module's evaluation status on the shared table. Same bounds
    /// contract as [`module_status`](Self::module_status) — no silent no-op.
    fn set_module_status(&self, index: usize, status: ModuleStatus) -> Result<(), InterpError> {
        let mut state = self.eval_state_table()?.borrow_mut();
        if index >= state.len() {
            return Err(InterpError::Internal(format!(
                "module evaluation state index {index} out of bounds (len {})",
                state.len()
            )));
        }
        state[index].status = status;
        Ok(())
    }

    /// Atomically mark a module `Errored` and cache the original thrown value
    /// on the shared table, so a later namespace `[[Get]]` or
    /// `dynamic import(...)` re-throws / rejects the SAME error object. Same
    /// bounds contract as [`module_status`](Self::module_status).
    fn set_module_errored(&self, index: usize, error: Value) -> Result<(), InterpError> {
        let mut state = self.eval_state_table()?.borrow_mut();
        if index >= state.len() {
            return Err(InterpError::Internal(format!(
                "module evaluation state index {index} out of bounds (len {})",
                state.len()
            )));
        }
        state[index].status = ModuleStatus::Errored;
        state[index].error = Some(error);
        Ok(())
    }

    /// ECMA-262 import-defer ReadyForSyncExecution: can `module` be evaluated to
    /// completion synchronously (no top-level await, nowhere to suspend)? A
    /// `seen` set terminates cycles (a module re-encountered mid-DFS is treated
    /// as ready — its evaluation is already in progress on an outer frame).
    /// Scans the ALL-phase requested cone (`requested_deps`): a module is
    /// sync-ready only if it AND every requested dependency (including
    /// defer-imported ones) is Linked with no TLA.
    fn ready_for_sync_execution(
        &self,
        module: usize,
        seen: &mut std::collections::HashSet<usize>,
    ) -> Result<bool, InterpError> {
        if !seen.insert(module) {
            return Ok(true); // cycle — already being evaluated (or evaluated) above
        }
        match self.module_status(module)? {
            ModuleStatus::Evaluated => Ok(true),
            ModuleStatus::Evaluating | ModuleStatus::EvaluatingAsync => Ok(false),
            ModuleStatus::Linked => {
                let has_tla = self
                    .deferred_modules
                    .as_ref()
                    .and_then(|graph| graph.has_tla.get(module).copied())
                    .unwrap_or(false);
                if has_tla {
                    return Ok(false);
                }
                let deps = self
                    .deferred_modules
                    .as_ref()
                    .and_then(|graph| graph.requested_deps.get(module).cloned())
                    .unwrap_or_default();
                for dependency in deps {
                    if !self.ready_for_sync_execution(dependency, seen)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            // Unlinked / Linking / Errored → not sync-ready.
            _ => Ok(false),
        }
    }

    /// Synchronously evaluate a deferred module that ReadyForSyncExecution has
    /// confirmed is safe (Linked, no TLA, all requested deps sync-ready).
    /// Mirrors the engine's `inner_evaluation` structure: status guard →
    /// Evaluating → recurse the ordinary (Eval-phase) deps → run body →
    /// Evaluated. The `Evaluating` guard terminates cycles (an outer frame owns
    /// the re-entry). On ANY failure (a dep or the body throwing) the module is
    /// flipped to `Errored` with the ORIGINAL error cached before the error
    /// propagates — so a repeat access re-throws the same value and never
    /// re-runs the body (it was previously left stranded at `Evaluating`, which
    /// made the second access throw a fresh `TypeError` instead).
    fn evaluate_deferred_sync(
        &mut self,
        modules: &BytecodeGraph<'_>,
        module_index: usize,
    ) -> Result<(), InterpError> {
        match self.module_status(module_index)? {
            ModuleStatus::Evaluated | ModuleStatus::Evaluating | ModuleStatus::EvaluatingAsync => {
                return Ok(())
            }
            ModuleStatus::Linked => {}
            other => {
                return Err(InterpError::Internal(format!(
                    "deferred sync evaluation of module {module_index} in unexpected state {other:?}"
                )));
            }
        }
        self.set_module_status(module_index, ModuleStatus::Evaluating)?;
        let outcome = self.run_deferred_module_body(modules, module_index);
        match outcome {
            Ok(()) => {
                self.set_module_status(module_index, ModuleStatus::Evaluated)?;
                Ok(())
            }
            Err(InterpError::Throw(value)) => {
                // The body (or an ordinary Eval dependency) threw: cache the
                // ORIGINAL error and flip to Errored atomically, then propagate
                // the same value. A later namespace [[Get]] / dynamic import
                // reads this cached value back.
                self.set_module_errored(module_index, value.clone())?;
                Err(InterpError::Throw(value))
            }
            Err(error) => {
                // A non-JS-throw internal fault: still mark Errored (no cached
                // value) so re-access fails fast via ReadyForSync=false, and
                // propagate the original internal error for diagnosis.
                self.set_module_status(module_index, ModuleStatus::Errored)?;
                Err(error)
            }
        }
    }

    /// Run the deferred module's ordinary (Eval-phase) dependencies, then its
    /// body. The status guard and the `Evaluating` transition are the caller's
    /// ([`evaluate_deferred_sync`](Self::evaluate_deferred_sync)); this performs
    /// only the work and returns the raw outcome so the caller caches the error
    /// on failure. Uses `evaluation_deps` (NOT the all-phase `requested_deps`):
    /// touching a parent namespace evaluates the parent and its regular imports
    /// but NOT its `import defer` children.
    fn run_deferred_module_body(
        &mut self,
        modules: &BytecodeGraph<'_>,
        module_index: usize,
    ) -> Result<(), InterpError> {
        let (evaluation_deps, locals) = {
            let graph = self.deferred_modules.as_ref().ok_or_else(|| {
                InterpError::Internal("deferred namespace has no registered module graph".into())
            })?;
            (
                graph
                    .evaluation_deps
                    .get(module_index)
                    .cloned()
                    .unwrap_or_default(),
                graph.locals.get(module_index).cloned().ok_or_else(|| {
                    InterpError::Internal(format!("missing deferred module {module_index}"))
                })?,
            )
        };
        for dependency in evaluation_deps {
            self.evaluate_deferred_sync(modules, dependency)?;
        }
        let module = modules.get(module_index).copied().ok_or_else(|| {
            InterpError::Internal(format!(
                "missing bytecode for deferred module {module_index}"
            ))
        })?;
        let target_depth = self.frames.len();
        self.frames.push(CallFrame::with_locals(
            Some(module_index),
            0,
            locals,
            module.main.span,
        ));
        // Carry the deferred module's instance identity, mirroring the top-level
        // module frame (`start_module_in_graph`): a deferred module runs inside
        // its own Module Record, so a function created in its body inherits the
        // instance id and resolves a graph slot via the instance→slot map at
        // call time. Without this, such a function got `module_instance = None`
        // and (the frame being `ModuleGraph`-sourced) NULL `code`, so `invoke`
        // could only "resolve" it by aliasing slot 0 — exactly the addressing
        // confusion `graph_slot: Option<usize>` removes.
        if let Some(frame) = self.frames.last_mut() {
            frame.realm_id = Some(self.realm_id);
            frame.module_instance = self
                .module_instances
                .as_ref()
                .and_then(|m| m.forward.get(module_index).copied());
        }
        while self.frames.len() > target_depth {
            match self.step(modules) {
                Ok(Step::More) => {}
                Ok(Step::Done(_)) => break,
                // ReadyForSyncExecution excluded TLA from this whole cone, so a
                // suspend is mathematically impossible — a genuine invariant
                // violation if it ever fires (was the panic that made
                // `get-other-while-evaluating-async` INCOMPLETE).
                Ok(Step::Suspend(_)) => unreachable!(
                    "deferred sync evaluation cannot suspend: ReadyForSyncExecution excluded TLA"
                ),
                Err(error) => match self.handle_exception(modules, error, target_depth) {
                    Ok(()) => {}
                    Err(error) => return Err(error),
                },
            }
        }
        // A nested module completion is delivered to the observing frame.
        if let Some(frame) = self.frames.last_mut() {
            let _ = frame.stack.pop();
        }
        Ok(())
    }

    /// Pop `b`, then `a`, apply `f`, push a boolean.
    fn cmp<F: Fn(Value, Value) -> bool>(&mut self, f: F) {
        let b = self.top().stack.pop();
        let a = self.top().stack.pop();
        self.top().stack.push(Value::boolean(f(a, b)));
    }

    fn unary<F: Fn(Value) -> Value>(&mut self, f: F) {
        let a = self.top().stack.pop();
        self.top().stack.push(f(a));
    }

    /// Build a [`JsFunction`] value for function-table index `id`, capturing
    /// upvalue cells from the currently executing frame per the function's
    /// compiled [`UpvalueSpec`]s.
    fn function_value(
        &mut self,
        module: &BytecodeModule,
        _graph_slot: Option<usize>,
        id: u32,
    ) -> Result<JsFunction, InterpError> {
        // `module_instance` is inherited from the caller frame below; the
        // `graph_slot` parameter is no longer needed here since nested function
        // identity comes from the enclosing frame, not the slot. Kept in the
        // signature to avoid churning the dispatch call site.
        let func = func_ref(module, id as usize);
        let is_arrow = func.is_arrow;
        // Capture upvalue cells from the current (enclosing) frame.
        let mut upvalues = Vec::with_capacity(func.upvalues.len());
        for spec in &func.upvalues {
            let frame = self.frames.last().unwrap();
            let cell = if spec.is_local {
                frame
                    .locals
                    .get(spec.index as usize)
                    .cloned()
                    .or_else(|| {
                        self.deferred_modules
                            .as_ref()
                            .and_then(|graph| {
                                frame.graph_slot.and_then(|slot| graph.locals.get(slot))
                            })
                            .and_then(|locals| locals.get(spec.index as usize))
                            .cloned()
                    })
                    .expect("captured local must exist in the frame or module environment")
            } else {
                frame.upvalues[spec.index as usize].clone()
            };
            upvalues.push(cell);
        }
        // Arrows capture `this` lexically from the enclosing frame.
        let this_cell = if is_arrow {
            let frame = self.frames.last().unwrap();
            Some(
                frame
                    .captured_this
                    .clone()
                    .unwrap_or_else(|| frame.this_binding.clone()),
            )
        } else {
            None
        };
        let mut f = JsFunction::new_with_length(
            func.name.clone(),
            id,
            func.param_count,
            func.function_length,
        );
        f.object.borrow_mut().function_realm = Some(self.realm_id);
        f.is_generator = func.is_generator;
        f.generator_default_proto = if func.is_generator {
            if func.is_async {
                self.ctx.realm.borrow().async_generator_proto.clone()
            } else {
                self.ctx.realm.borrow().generator_proto.clone()
            }
        } else {
            None
        };
        f.is_constructor = func.is_class_constructor
            || (!func.is_arrow && !func.is_async && !func.is_generator && !func.is_method);
        if !f.is_constructor && !func.is_generator {
            f.object.borrow_mut().remove_string_property("prototype");
        } else if func.is_class_constructor {
            if let Some(PropertyDescriptor::Data { attr, .. }) =
                f.object.borrow_mut().properties.get_mut("prototype")
            {
                attr.writable = false;
            }
        }
        f.object.borrow_mut().proto = if func.is_generator {
            if func.is_async {
                self.async_generator_function_prototype()
            } else {
                self.generator_function_prototype()
            }
        } else if func.is_async {
            self.async_function_prototype()
        } else {
            self.function_prototype()
        };
        if !func.is_strict
            && !func.is_arrow
            && !func.is_generator
            && !func.is_async
            && !func.is_method
        {
            f.object.borrow_mut().insert_string_property(
                "caller".into(),
                PropertyDescriptor::Data {
                    value: Value::undefined(),
                    attr: js_runtime::object::Attribute::read_only(),
                },
            );
        }
        let object_prototype = self.object_prototype();
        if let Some(object_prototype) = object_prototype {
            let function_prototype = f.object.borrow().properties.get("prototype").and_then(
                |descriptor| match descriptor {
                    PropertyDescriptor::Data { value, .. } => obj_as_object(value).cloned(),
                    PropertyDescriptor::Accessor { .. } => None,
                },
            );
            if let Some(function_prototype) = function_prototype {
                function_prototype.borrow_mut().proto = if func.is_generator {
                    if func.is_async {
                        self.async_generator_prototype()
                    } else {
                        self.generator_prototype()
                    }
                } else {
                    Some(object_prototype)
                };
            }
        }
        // Inherit the caller frame's Module Record identity: a nested function
        // declaration/expression runs in the same Module Record as its enclosing
        // frame. Script/eval frames have `module_instance = None`, so their
        // nested functions correctly carry `None`.
        f.module_instance = self.frames.last().map(|fr| fr.module_instance).flatten();
        f.code = self
            .frames
            .last()
            .map(|frame| frame.code_id())
            .unwrap_or(js_runtime::code::CodeId::NULL);
        f.upvalues = upvalues;
        f.dynamic_environments = self
            .frames
            .last()
            .map(|frame| {
                std::iter::once(frame.dynamic_environment.clone())
                    .chain(frame.outer_dynamic_environments.iter().cloned())
                    .collect()
            })
            .unwrap_or_default();
        f.with_environments = self
            .frames
            .last()
            .map(|frame| frame.with_environments.clone())
            .unwrap_or_default();
        f.this_cell = this_cell;
        f.lexical_new_target = is_arrow
            .then(|| {
                self.frames
                    .last()
                    .and_then(|frame| frame.new_target.clone())
                    .map(Box::new)
            })
            .flatten();
        f.lexical_constructor = is_arrow
            .then(|| {
                self.frames
                    .last()
                    .and_then(|frame| frame.constructor.clone())
                    .map(Box::new)
            })
            .flatten();
        if is_arrow {
            f.superclass = self
                .frames
                .last()
                .and_then(|frame| frame.superclass.clone())
                .map(Box::new);
            f.home_object = self
                .frames
                .last()
                .and_then(|frame| frame.home_object.clone())
                .map(Box::new);
            f.reject_eval_arguments = self
                .frames
                .last()
                .is_some_and(|frame| frame.reject_eval_arguments);
        }
        f.private_brands = self
            .frames
            .last()
            .map(|frame| frame.private_brands.clone())
            .unwrap_or_default();
        // A private brand belongs to a ClassDefinitionEvaluation, not to an
        // arbitrary function-table entry.  Allocate it exactly when the class
        // constructor value is materialized, and always replace a colliding
        // inherited numeric id: eval bytecode has its own function table, so a
        // local constructor id can legitimately equal an enclosing code id.
        // `eval_value` remaps inherited private environments away from the
        // local function-id range before compilation; the unconditional insert
        // here is the final guard that every class evaluation is fresh.
        if func.is_class_constructor {
            let brand = self.allocate_private_brand()?;
            f.private_brands.insert(id, brand);
            // ClassDefinitionEvaluation creates the constructor as a method
            // whose [[HomeObject]] is the class prototype. Keep the shared
            // prototype handle here: SetClassHeritage may update its
            // [[Prototype]] afterwards, and GetSuperBase must observe that
            // update even for a base-class constructor using `super.prop`.
            f.home_object =
                f.object.borrow().properties.get("prototype").and_then(
                    |descriptor| match descriptor {
                        PropertyDescriptor::Data { value, .. } => Some(Box::new(value.clone())),
                        PropertyDescriptor::Accessor { .. } => None,
                    },
                );
        }
        // Install the public prototype's constructor backlink only after the
        // function has its final CodeId, module identity, captured environments
        // and private brands. Storing an earlier clone leaves a callable that
        // shares the public object but cannot resolve its bytecode when code
        // later reaches it through `instance.constructor` (for example
        // SpeciesConstructor in ArrayBuffer.prototype.slice).
        if !func.is_generator {
            let function_prototype = f.object.borrow().properties.get("prototype").and_then(
                |descriptor| match descriptor {
                    PropertyDescriptor::Data { value, .. } => obj_as_object(value).cloned(),
                    PropertyDescriptor::Accessor { .. } => None,
                },
            );
            if let Some(function_prototype) = function_prototype {
                function_prototype.borrow_mut().insert_string_property(
                    "constructor".into(),
                    PropertyDescriptor::Data {
                        value: Value::function(f.clone()),
                        attr: js_runtime::object::Attribute {
                            writable: true,
                            enumerable: false,
                            configurable: true,
                        },
                    },
                );
            }
        }
        Ok(f)
    }

    /// The `this` value for the current frame (ordinary frame `this`, or the
    /// arrow's lexically captured `this`).
    fn current_this(&self) -> Result<Value, InterpError> {
        let frame = self.frames.last().unwrap();
        if let Some(c) = &frame.captured_this {
            return c.get().map_err(binding_error_value);
        }
        frame.this_binding.get().map_err(binding_error_value)
    }

    /// ECMA-262 §7.1.1 ToPrimitive(input, hint). Primitives — including Symbol
    /// and BigInt — are returned unchanged; only objects invoke user conversion
    /// (`@@toPrimitive`, else OrdinaryToPrimitive). Every abrupt (a getter, a
    /// Proxy trap, a thrown conversion) propagates as `Throw`. This is the
    /// SINGLE conversion trunk shared by every operator and ToPropertyKey.
    pub(crate) fn to_primitive(
        &mut self,
        modules: &BytecodeGraph<'_>,
        input: Value,
        hint: ToPrimitiveHint,
    ) -> Result<Value, InterpError> {
        if !is_object_like(input.data()) {
            return Ok(input);
        }
        // Generator objects in this engine carry no prototype chain (their
        // `GeneratorState` is pure execution data), so they cannot resolve
        // `%ObjectPrototype%` methods. Their only primitive conversion is the
        // `Object.prototype.toString` tag they would inherit ("[object
        // Generator]" / "[object AsyncGenerator]").
        if let ValueData::Generator(g, _) = input.data() {
            let tag = if g.borrow().is_async {
                "AsyncGenerator"
            } else {
                "Generator"
            };
            return Ok(Value::string(format!("[object {tag}]")));
        }
        let exotic_key = Value::symbol(js_runtime::value::JsSymbol::to_primitive());
        let exotic = self.get_property_value(modules, &input, &exotic_key, &input)?;
        if !exotic.is_nullish() {
            if !exotic.is_function() {
                return Err(InterpError::Throw(type_error(
                    "@@toPrimitive is not callable",
                )));
            }
            let result = self.call_value(
                modules,
                exotic,
                vec![Value::string(hint.as_str())],
                input.clone(),
            )?;
            if is_object_like(result.data()) {
                return Err(InterpError::Throw(type_error(
                    "cannot convert object to primitive value",
                )));
            }
            return Ok(result);
        }
        self.ordinary_to_primitive(modules, input, hint)
    }

    /// ECMA-262 §7.1.1.1 OrdinaryToPrimitive(O, hint). Trials the hint's method
    /// order on the prototype chain (observable); returns the first primitive
    /// result. After the loop, throws TypeError unconditionally — exactly the
    /// spec contract. Plain ordinary objects convert because `%ObjectPrototype%`
    /// now provides real non-enumerable `valueOf`/`toString`; an object whose
    /// chain has neither callable method (e.g. `Object.create(null)`, or
    /// `%ObjectPrototype%` overwritten with non-functions) genuinely has no
    /// primitive conversion and throws, as the spec requires.
    pub(crate) fn ordinary_to_primitive(
        &mut self,
        modules: &BytecodeGraph<'_>,
        input: Value,
        hint: ToPrimitiveHint,
    ) -> Result<Value, InterpError> {
        for name in hint.methods() {
            let method = self.get_property_value(modules, &input, &Value::string(name), &input)?;
            if method.as_function().is_none() {
                continue;
            }
            let result = self.call_value(modules, method, Vec::new(), input.clone())?;
            if !is_object_like(result.data()) {
                return Ok(result);
            }
        }
        Err(InterpError::Throw(type_error(
            "cannot convert object to primitive value",
        )))
    }

    /// ECMA-262 §7.1.3 ToNumeric(value) for an engine without a BigInt numeric
    /// type. Runs ToPrimitive(hint=number); BigInt is preserved as numeric,
    /// otherwise ToNumber the primitive (Symbol → TypeError). The `Number()`
    /// builtin routes through this so `Number({valueOf(){return 7}})` runs the
    /// user conversion and `Number(Object(1n))` reaches the BigInt.
    pub(crate) fn to_numeric(
        &mut self,
        modules: &BytecodeGraph<'_>,
        value: Value,
    ) -> Result<Value, InterpError> {
        let prim = self.to_primitive(modules, value, ToPrimitiveHint::Number)?;
        match prim.data() {
            ValueData::BigInt(_) => Ok(prim),
            _ => to_number_of_primitive(&prim),
        }
    }

    /// ECMA-262 ToLength: observable ToNumber followed by clamping to
    /// [0, 2^53-1]. Iterator implementations use this instead of casting the
    /// `length` property so accessors and conversion failures propagate.
    pub(crate) fn to_length_value(
        &mut self,
        modules: &BytecodeGraph<'_>,
        value: Value,
    ) -> Result<usize, InterpError> {
        let primitive = self.to_primitive(modules, value, ToPrimitiveHint::Number)?;
        let number = to_number_of_primitive(&primitive)?;
        let number = match number.data() {
            ValueData::Integer(value) => *value as f64,
            ValueData::Number(value) => *value,
            _ => unreachable!(),
        };
        if number.is_nan() || number <= 0.0 {
            return Ok(0);
        }
        let integer = if number.is_infinite() {
            9_007_199_254_740_991.0
        } else {
            number.floor().min(9_007_199_254_740_991.0)
        };
        Ok(integer.min(usize::MAX as f64) as usize)
    }

    /// ECMA-262 §7.1.22 ToIndex. Unlike ToLength, negative and infinite
    /// values are errors rather than clamped. Buffer and view constructors use
    /// this single observable conversion path for lengths and byte offsets.
    pub(crate) fn to_index_value(
        &mut self,
        modules: &BytecodeGraph<'_>,
        value: Value,
    ) -> Result<usize, InterpError> {
        let primitive = self.to_primitive(modules, value, ToPrimitiveHint::Number)?;
        let number = to_number_of_primitive(&primitive)?;
        let number = match number.data() {
            ValueData::Integer(value) => *value as f64,
            ValueData::Number(value) => *value,
            _ => unreachable!(),
        };
        let integer = if number.is_nan() || number == 0.0 {
            0.0
        } else {
            number.trunc()
        };
        if integer < 0.0
            || !integer.is_finite()
            || integer > 9_007_199_254_740_991.0
            || integer > usize::MAX as f64
        {
            return Err(InterpError::Throw(crate::builtins::error_ctor(
                &Value::undefined(),
                &[Value::string("index is outside the valid range")],
                "RangeError",
            )));
        }
        Ok(integer as usize)
    }

    /// ECMAScript ToPropertyKey (§7.1.2): Symbol keys are kept; everything else
    /// is ToPrimitive(hint=string) then ToString. Class computed names use this
    /// at definition time, so user conversion and abrupt completion cannot be
    /// deferred. Implemented on the shared `to_primitive` — no second semantics.
    pub(crate) fn to_property_key_value(
        &mut self,
        modules: &BytecodeGraph<'_>,
        value: Value,
    ) -> Result<Value, InterpError> {
        if let ValueData::Symbol(_) = value.data() {
            return Ok(value);
        }
        let prim = self.to_primitive(modules, value, ToPrimitiveHint::String)?;
        if let ValueData::Symbol(_) = prim.data() {
            return Ok(prim);
        }
        Ok(Value::string(to_string_of_primitive(&prim)?))
    }

    /// Spec ToObject using the active realm's intrinsic wrapper prototypes.
    /// The borrow is contained entirely inside this leaf operation; callers
    /// never hold the Realm RefCell across observable user code.
    pub(crate) fn to_object_value(&self, value: &Value) -> Result<Value, InterpError> {
        crate::builtins::to_object(value, &self.ctx.realm.borrow())
    }

    // ---- operator implementations (all route through shared ToPrimitive) ----

    /// `+` (ECMA-262 §13.16.3): ToPrimitive(default) left then right; if either
    /// result is a String → ToString concat; else numeric — BigInt+BigInt adds,
    /// a BigInt/Number mix throws TypeError, otherwise ToNumber both and add.
    /// String-vs-numeric is decided AFTER both conversions, so the observable
    /// conversion order is strictly left→right.
    fn op_add(&mut self, modules: &BytecodeGraph<'_>) -> Result<(), InterpError> {
        let b = self.top().stack.pop();
        let a = self.top().stack.pop();
        let lp = self.to_primitive(modules, a, ToPrimitiveHint::Default)?;
        let rp = self.to_primitive(modules, b, ToPrimitiveHint::Default)?;
        let result = if matches!(lp.data(), ValueData::String(_))
            || matches!(rp.data(), ValueData::String(_))
        {
            let ls = to_js_string_of_primitive(&lp)?;
            let rs = to_js_string_of_primitive(&rp)?;
            let mut units = Vec::with_capacity(ls.len() + rs.len());
            units.extend_from_slice(ls.code_units());
            units.extend_from_slice(rs.code_units());
            Value::string(js_runtime::value::JsString::from_code_units(units))
        } else {
            match (lp.data(), rp.data()) {
                (ValueData::BigInt(x), ValueData::BigInt(y)) => Value::bigint(x.add(y)),
                (ValueData::BigInt(_), _) | (_, ValueData::BigInt(_)) => {
                    return Err(InterpError::Throw(type_error(
                        "cannot mix BigInt and other types",
                    )));
                }
                _ => numeric_add(to_number_of_primitive(&lp)?, to_number_of_primitive(&rp)?),
            }
        };
        self.top().stack.push(result);
        Ok(())
    }

    /// Numeric binary ops (Sub/Mul/Div/Mod/Exp/BitAnd/Or/Xor/Shl/Shr/Ushr):
    /// ToNumeric both (Symbol → TypeError). BigInt+BigInt computes via the
    /// matching BigInt method; a BigInt/Number mix throws TypeError; otherwise
    /// the pure Number/Integer leaf.
    fn op_numeric_binary(
        &mut self,
        modules: &BytecodeGraph<'_>,
        op: NumericBinOp,
    ) -> Result<(), InterpError> {
        let b = self.top().stack.pop();
        let a = self.top().stack.pop();
        let an = self.to_numeric(modules, a)?;
        let bn = self.to_numeric(modules, b)?;
        let result = match (an.data(), bn.data()) {
            (ValueData::BigInt(x), ValueData::BigInt(y)) => bigint_binop(op, x, y)?,
            (ValueData::BigInt(_), _) | (_, ValueData::BigInt(_)) => {
                return Err(InterpError::Throw(type_error(
                    "cannot mix BigInt and other types",
                )));
            }
            _ => op.leaf()(an, bn),
        };
        self.top().stack.push(result);
        Ok(())
    }

    /// Numeric unary (Neg/Pos/BitNot): ToNumeric (Symbol → TypeError). BigInt
    /// negates / bitwise-nots in-kind; `+bigint` is ToNumber(bigint) → TypeError.
    fn op_numeric_unary(
        &mut self,
        modules: &BytecodeGraph<'_>,
        op: UnaryOp,
    ) -> Result<(), InterpError> {
        let a = self.top().stack.pop();
        let n = self.to_numeric(modules, a)?;
        let result = match n.data() {
            ValueData::BigInt(b) => match op {
                UnaryOp::Neg => Value::bigint(b.negated()),
                UnaryOp::BitNot => Value::bigint(b.bit_not()),
                UnaryOp::Pos => {
                    return Err(InterpError::Throw(type_error(
                        "cannot convert a BigInt to a number",
                    )))
                }
            },
            _ => op.leaf()(n),
        };
        self.top().stack.push(result);
        Ok(())
    }

    /// `ToNumeric` opcode (§7.1.3): pop, run `to_numeric`, push. This is the
    /// SOLE conversion point for `++`/`--` — `compile_update` emits it right
    /// after the target load, so valueOf runs exactly once, here, and the
    /// postfix `Dup` that follows copies the converted primitive (1n) rather
    /// than the raw object. `Inc`/`Dec` then delta the value without
    /// re-converting.
    fn op_to_numeric(&mut self, modules: &BytecodeGraph<'_>) -> Result<(), InterpError> {
        let a = self.top().stack.pop();
        let n = self.to_numeric(modules, a)?;
        self.top().stack.push(n);
        Ok(())
    }

    fn op_to_string(&mut self, modules: &BytecodeGraph<'_>) -> Result<(), InterpError> {
        let value = self.top().stack.pop();
        let primitive = self.to_primitive(modules, value, ToPrimitiveHint::String)?;
        self.top()
            .stack
            .push(Value::string(to_string_of_primitive(&primitive)?));
        Ok(())
    }

    /// `++`/`--` delta (§13.4.3 prefix / §13.4.4 postfix). The operand is
    /// ALREADY `ToNumeric`'d by the preceding `ToNumeric` opcode emitted by
    /// `compile_update` after the target load — so valueOf already ran exactly
    /// once there. This is a pure ±1/±1n step: it must NOT re-run `to_numeric`,
    /// which (for an object operand that reached here without the preceding
    /// `ToNumeric`) would call valueOf a *second* time. The BigInt unit is 1n;
    /// Number/Integer reuse `numeric_add`/`numeric_sub` so the Integer fast-path
    /// is identical to `n + 1`.
    fn op_update(&mut self, _modules: &BytecodeGraph<'_>, inc: bool) -> Result<(), InterpError> {
        let n = self.top().stack.pop();
        let result = match n.data() {
            ValueData::BigInt(b) => {
                let one = JsBigInt::from_i64(1);
                Value::bigint(if inc { b.add(&one) } else { b.sub(&one) })
            }
            _ => {
                if inc {
                    numeric_add(n, Value::integer(1))
                } else {
                    numeric_sub(n, Value::integer(1))
                }
            }
        };
        self.top().stack.push(result);
        Ok(())
    }

    /// Relational comparison (Lt/Le/Gt/Ge) — §13.10.1 Abstract Relational
    /// Comparison (LeftFirst = true). ToPrimitive(number) left then right; if
    /// both results are String → lexicographic; else the numeric comparison.
    /// If either operand is a BigInt the comparison is BigInt-flavoured: a
    /// String on the other side is parsed by `StringToBigInt` (a failed parse
    /// is "incomparable" → `undefined` → false for all four directions, so
    /// `1n > "0e0"` is false), and a Number is compared by exact mathematical
    /// value (ℝ), so `1n < 2` is true. With no BigInt, both sides coerce to
    /// Number and compare as f64 (NaN → false).
    fn op_compare(&mut self, modules: &BytecodeGraph<'_>, dir: OrdDir) -> Result<(), InterpError> {
        let b = self.top().stack.pop();
        let a = self.top().stack.pop();
        let lp = self.to_primitive(modules, a, ToPrimitiveHint::Number)?;
        let rp = self.to_primitive(modules, b, ToPrimitiveHint::Number)?;
        let result = if matches!(lp.data(), ValueData::String(_))
            && matches!(rp.data(), ValueData::String(_))
        {
            let (ValueData::String(left), ValueData::String(right)) = (lp.data(), rp.data()) else {
                unreachable!("both relational operands were checked as strings")
            };
            ord_apply(js_string_cmp(left, right), dir)
        } else {
            let big_mode = matches!(lp.data(), ValueData::BigInt(_))
                || matches!(rp.data(), ValueData::BigInt(_));
            let nx = cmp_num(&lp, big_mode)?;
            let ny = cmp_num(&rp, big_mode)?;
            ord_cmp(&nx, &ny, dir)
        };
        self.top().stack.push(Value::boolean(result));
        Ok(())
    }

    /// InstanceofOperator, including the observable @@hasInstance hook and
    /// OrdinaryHasInstance fallback.
    fn instanceof_operator(
        &mut self,
        modules: &BytecodeGraph<'_>,
        object: &Value,
        constructor: &Value,
    ) -> Result<bool, InterpError> {
        if !is_object_value(constructor) {
            return Err(InterpError::Throw(type_error(
                "right-hand side of 'instanceof' is not an object",
            )));
        }

        let has_instance = self.get_property_value(
            modules,
            constructor,
            &Value::symbol(js_runtime::value::JsSymbol::has_instance()),
            constructor,
        )?;
        if !has_instance.is_nullish() {
            if !has_instance.is_function() {
                return Err(InterpError::Throw(type_error(
                    "@@hasInstance is not callable",
                )));
            }
            let result = self.call_value(
                modules,
                has_instance,
                vec![object.clone()],
                constructor.clone(),
            )?;
            return Ok(result.to_boolean());
        }

        let Some(function) = constructor.as_function() else {
            return Err(InterpError::Throw(type_error(
                "right-hand side of 'instanceof' is not callable",
            )));
        };
        if let Some(bound_target) = function.bound_target.as_deref() {
            return self.instanceof_operator(modules, object, bound_target);
        }
        // OrdinaryHasInstance returns false for a primitive before observing
        // C.prototype.
        if !is_object_value(object) {
            return Ok(false);
        }

        let prototype = self.get_property_value(
            modules,
            constructor,
            &Value::string("prototype"),
            constructor,
        )?;
        let Some(target) = obj_as_object(&prototype).cloned() else {
            return Err(InterpError::Throw(type_error(
                "Function has non-object prototype in instanceof check",
            )));
        };
        let mut current = object.clone();
        loop {
            current = self.get_prototype_of_value(modules, &current)?;
            if current.is_null() {
                return Ok(false);
            }
            let Some(candidate) = obj_as_object(&current) else {
                return Err(InterpError::Internal(
                    "GetPrototypeOf returned a non-object, non-null value".into(),
                ));
            };
            if Gc::ptr_eq(candidate, &target) {
                return Ok(true);
            }
        }
    }

    /// `==` — §7.2.14 Abstract Equality Comparison. Object-vs-primitive uses the
    /// `default` hint (so `Date` may differ from a plain number). Does NOT throw
    /// for Symbol-vs-other-type (→ false); throws only if a user conversion does.
    fn op_eq_loose(&mut self, modules: &BytecodeGraph<'_>) -> Result<(), InterpError> {
        let b = self.top().stack.pop();
        let a = self.top().stack.pop();
        let r = self.abstract_eq(modules, a, b)?;
        self.top().stack.push(Value::boolean(r));
        Ok(())
    }

    /// Recursive §7.2.14. Each branch strictly reduces object-ness or type
    /// count, so it always terminates.
    fn abstract_eq(
        &mut self,
        modules: &BytecodeGraph<'_>,
        a: Value,
        b: Value,
    ) -> Result<bool, InterpError> {
        let (ta, tb) = (type_tag(a.data()), type_tag(b.data()));
        if ta == tb {
            return Ok(eq_strict(a, b));
        }
        if matches!(
            (ta, tb),
            (TypeTag::Null, TypeTag::Undefined) | (TypeTag::Undefined, TypeTag::Null)
        ) {
            return Ok(true);
        }
        match (ta, tb) {
            // BigInt vs Number: exact mathematical-value compare (a finite
            // integer Number reduces to its exact BigInt, so 2n**53n+1n ==
            // 2**53 is false; NaN/Infinity/non-integer → not equal).
            (TypeTag::BigInt, TypeTag::Number) => Ok(bigint_eq_number(&a, num_f64(&b))),
            (TypeTag::Number, TypeTag::BigInt) => Ok(bigint_eq_number(&b, num_f64(&a))),
            // BigInt vs String: §7.2.14 — `bigint == StringToBigInt(string)`.
            // A failed parse is NaN, so the comparison is false (1n == "1e0"
            // is false; 1n == "1" is true via the BigInt-BigInt recursion).
            (TypeTag::BigInt, TypeTag::String) => {
                if let ValueData::String(s) = b.data() {
                    match JsBigInt::parse(s.as_str()) {
                        Some(sb) => self.abstract_eq(modules, a, Value::bigint(sb)),
                        None => Ok(false),
                    }
                } else {
                    Ok(false)
                }
            }
            (TypeTag::String, TypeTag::BigInt) => {
                if let ValueData::String(s) = a.data() {
                    match JsBigInt::parse(s.as_str()) {
                        Some(sa) => self.abstract_eq(modules, Value::bigint(sa), b),
                        None => Ok(false),
                    }
                } else {
                    Ok(false)
                }
            }
            // BigInt vs Boolean: ToNumber the boolean, recurse BigInt-Number.
            (TypeTag::BigInt, TypeTag::Boolean) => {
                self.abstract_eq(modules, a, to_number_of_primitive(&b)?)
            }
            (TypeTag::Boolean, TypeTag::BigInt) => {
                self.abstract_eq(modules, to_number_of_primitive(&a)?, b)
            }
            (TypeTag::Number, TypeTag::String) => {
                self.abstract_eq(modules, a, to_number_of_primitive(&b)?)
            }
            (TypeTag::String, TypeTag::Number) => {
                self.abstract_eq(modules, to_number_of_primitive(&a)?, b)
            }
            (TypeTag::Boolean, _) => self.abstract_eq(modules, to_number_of_primitive(&a)?, b),
            (_, TypeTag::Boolean) => self.abstract_eq(modules, a, to_number_of_primitive(&b)?),
            (TypeTag::Object, _) if is_primitive_tag(tb) => {
                let ap = self.to_primitive(modules, a, ToPrimitiveHint::Default)?;
                self.abstract_eq(modules, ap, b)
            }
            (_, TypeTag::Object) if is_primitive_tag(ta) => {
                let bp = self.to_primitive(modules, b, ToPrimitiveHint::Default)?;
                self.abstract_eq(modules, a, bp)
            }
            // Symbol-vs-other-type, etc. → false (no throw).
            _ => Ok(false),
        }
    }

    /// Parse, instantiate and execute a fresh classic Script in the current
    /// realm. This is the Test262 host hook `$262.evalScript`; it deliberately
    /// does not reuse PerformEval because Script GlobalDeclarationInstantiation
    /// has different binding/deletability semantics from eval code.
    pub(crate) fn eval_script_value(
        &mut self,
        enclosing_modules: &BytecodeGraph<'_>,
        input: Value,
    ) -> Result<Value, InterpError> {
        let source_text = match input.data() {
            ValueData::String(value) => value.clone(),
            _ => {
                return Err(InterpError::Throw(type_error(
                    "$262.evalScript source must be a string",
                )))
            }
        };
        self.eval_script_value_inner(enclosing_modules, source_text.to_string(), false)
            .map_err(|(error, _)| error)
    }

    /// Shared body of `eval_script_value`: parse, compile and run a classic
    /// Script in the current realm, returning its completion value. Errors are
    /// tagged with whether they arose during parsing/compilation
    /// (`is_parse_error = true`, a SyntaxError that callers should propagate
    /// unchanged — e.g. ShadowRealm `evaluate` does NOT wrap ParseText
    /// failures) or at runtime (`false`, wrapped by ShadowRealm as TypeError).
    ///
    /// `eval_style` selects how top-level lexical bindings are compiled. Script
    /// style (`false`, used by `$262.evalScript`) targets the realm's global
    /// lexical record — bindings persist across executions and a later Script
    /// re-declaring the same name trips the global redeclaration check. Eval
    /// style (`true`, used by `ShadowRealm.prototype.evaluate`) keeps top-level
    /// `let`/`const` in a temporary environment: they do not persist (a later
    /// evaluate may re-declare the same name) yet closures created by the
    /// evaluated code still capture them.
    fn eval_script_value_inner(
        &mut self,
        enclosing_modules: &BytecodeGraph<'_>,
        source_text: String,
        eval_style: bool,
    ) -> Result<Value, (InterpError, bool)> {
        let source = std::sync::Arc::new(js_syntax::SourceFile::from_utf16(
            "<evalScript>",
            &JsString::from(source_text),
        ));
        let sess = js_parser::ParseSess::from_shared(source.clone());
        // The source is always parsed with the Script goal (an independent
        // script, not a call-site eval): the parser applies Script early errors,
        // not the EvalContext rules.
        let program = js_parser::Parser::new(&sess)
            .parse(js_syntax::ProgramKind::Script)
            .map_err(|errors| {
                let message = errors
                    .iter()
                    .map(|diagnostic| diagnostic.message.clone())
                    .collect::<Vec<_>>()
                    .join("; ");
                (
                    InterpError::Throw(type_error_named("SyntaxError", &message)),
                    true,
                )
            })?;
        let bytecode = if eval_style {
            // Eval compilation (indirect-eval shape: no caller environment) so
            // top-level `let`/`const` land in a temporary environment rather
            // than the realm's persistent global lexical record.
            js_bytecode::compile_eval_program_with_source(
                &program,
                source,
                HashMap::new(),
                Vec::new(),
                false,
                false,
                false,
                false,
                false,
            )
        } else {
            js_bytecode::compile_program_with_source(&program, source)
        }
        .map_err(|errors| {
            let message = errors
                .iter()
                .map(|diagnostic| diagnostic.message.clone())
                .collect::<Vec<_>>()
                .join("; ");
            (
                InterpError::Throw(type_error_named("SyntaxError", &message)),
                true,
            )
        })?;
        let bytecode = Rc::new(bytecode);
        let code_id = self
            .persistent
            .borrow_mut()
            .register_code(bytecode.clone())
            .map_err(|_| InterpError::Internal("code store id space exhausted".into()))
            .map_err(|error| (error, false))?;
        self.global_declaration_instantiation(&bytecode, code_id, false)
            .map_err(|error| (error, false))?;
        let global = Value::object(self.ctx.realm.borrow().global_object.clone());
        self.run_eval_bytecode(
            enclosing_modules,
            code_id,
            bytecode,
            global,
            HashMap::new(),
            None,
            None,
            None,
            Vec::new(),
            false,
        )
        .map_err(|error| (error, false))
    }

    /// Test262 `$262.createRealm()`: allocate and bootstrap a distinct Realm
    /// Record under the same agent/persistent state. The returned host object
    /// exposes the realm's actual global object and that realm's own
    /// `$262.evalScript` callable; both therefore route through ordinary
    /// function `[[Realm]]` switching rather than a special caller-side shim.
    /// Create a fresh shadow realm (ES §29.8.2.1 `new ShadowRealm()`): allocate
    /// and bootstrap a distinct Realm Record under the same persistent state.
    /// Returns `(realm_context, ctor_realm_id)` so the caller can store them in
    /// the instance's `[[ShadowRealm]]` slot.
    pub(crate) fn create_shadow_realm(
        &mut self,
    ) -> Result<(js_runtime::context::RealmContext, js_runtime::code::RealmId), InterpError> {
        let realm_id = self
            .persistent
            .borrow_mut()
            .allocate_realm_id()
            .map_err(|_| InterpError::Internal("realm id space exhausted".into()))?;
        let context = RealmContext::fresh(realm_id);
        drop(Interpreter::new(context.clone(), self.persistent.clone()));
        crate::builtins::activate_error_prototypes(&self.ctx.realm);
        Ok((context, self.realm_id))
    }

    /// Parse and execute a classic Script in the given realm, returning the
    /// script's completion value. Used by `ShadowRealm.prototype.evaluate`
    /// (ES §29.8.3.1.1 PerformRealmEval): the script runs in the shadow realm's
    /// global environment with NO caller environment captured. Errors are
    /// tagged so the caller can rebuild them in the correct realm:
    /// `Err((InterpError::Throw(v), true))` is a PARSING failure whose message
    /// the caller re-mints as its own realm's SyntaxError; a runtime abrupt
    /// completion is `Err((Throw(v), false))`.
    pub(crate) fn run_script_in_realm(
        &mut self,
        enclosing_modules: &BytecodeGraph<'_>,
        realm_id: js_runtime::code::RealmId,
        source_text: String,
    ) -> Result<Value, (InterpError, bool)> {
        let caller_realm = self.realm_id;
        self.activate_realm(realm_id)
            .map_err(|error| (error, false))?;
        // ShadowRealm.evaluate runs each source as an independent Script: its
        // top-level `let`/`const` must be NON-persistent (a later evaluate may
        // re-declare the same name) while closures created by the script retain
        // captured bindings. Script compilation targets the global lexical
        // record (persistent), so compile with the eval path instead: eval
        // compilation keeps top-level lexical bindings in a temporary
        // environment that closures capture normally.
        let result = self.eval_script_value_inner(enclosing_modules, source_text, true);
        // Restore the caller realm before returning so errors and results are
        // observed from the correct side.
        let _ = self.activate_realm(caller_realm);
        result
    }

    pub(crate) fn create_test262_realm(&mut self) -> Result<Value, InterpError> {
        let realm_id = self
            .persistent
            .borrow_mut()
            .allocate_realm_id()
            .map_err(|_| InterpError::Internal("realm id space exhausted".into()))?;
        let context = RealmContext::fresh(realm_id);
        // `Interpreter::new` bootstraps this realm's intrinsic graph exactly
        // once and registers the long-lived context in PersistentVmState.
        drop(Interpreter::new(context.clone(), self.persistent.clone()));
        // Creating the child bootstrapped its Error intrinsics on this thread;
        // restore the caller realm's active view before constructing/returning
        // the host result object.
        crate::builtins::activate_error_prototypes(&self.ctx.realm);

        let (global, eval_script) = {
            let realm = context.realm.borrow();
            let global = Value::object(realm.global_object.clone());
            let dollar_262 = realm.globals.get("$262").cloned().ok_or_else(|| {
                InterpError::Internal("new realm has no Test262 host object".into())
            })?;
            let eval_script = get_property(&dollar_262, &Value::string("evalScript"));
            (global, eval_script)
        };
        let result = js_runtime::object::ObjectData::new_handle();
        {
            let mut data = result.borrow_mut();
            data.proto = self.object_prototype();
            data.insert_string_property("global".into(), PropertyDescriptor::data(global));
            data.insert_string_property("evalScript".into(), PropertyDescriptor::data(eval_script));
        }
        Ok(Value::object(result))
    }

    /// Parse, compile and execute ECMAScript eval code in the current realm.
    /// Direct eval additionally inherits `this`, class private brands and the
    /// syntactic permissions of the active class execution context. Lexical
    /// binding cells are intentionally kept behind this boundary so the next
    /// environment-record step can add them without coupling Parser to the VM.
    pub(crate) fn eval_value(
        &mut self,
        modules: &BytecodeGraph<'_>,
        input: Value,
        direct: bool,
        direct_site_pc: Option<u32>,
    ) -> Result<Value, InterpError> {
        let source_text = match input.data() {
            ValueData::String(value) => value.clone(),
            _ => return Ok(input),
        };

        let mut private_names = HashMap::new();
        let mut inherited_brands = HashMap::new();
        // Indirect eval (the `EVAL` native path, `direct == false`) runs in the
        // global scope, so its `this` binding is the realm's global object
        // regardless of any `"use strict"` directive in the eval text. A direct
        // eval overwrites this with the caller's `this` below.
        let mut this_value = Value::object(self.ctx.realm.borrow().global_object.clone());
        let mut superclass = None;
        let mut home_object = None;
        let mut eval_new_target = None;
        let mut allow_eval_new_target = false;
        let mut outer_has_with = false;
        let mut function_name = "<main>".to_string();
        let mut outer_bindings: HashMap<String, js_runtime::value::Cell> = HashMap::new();
        let mut site_local_names = std::collections::HashSet::new();
        // Direct eval inherits the caller's strictness for early-error
        // classification: a `"use strict"` directive in the calling function
        // makes the eval'ed code strict too (ECMA-262 18.2.1.3 PerformEval /
        // the eval ParseText step consults the calling context's strict flag).
        let mut caller_strict = false;
        let mut site_reject_var_arguments = false;
        let mut site_var_conflicts = std::collections::HashSet::new();
        if direct {
            let frame = self.frames.last().ok_or_else(|| {
                InterpError::Internal("direct eval has no active execution context".into())
            })?;
            inherited_brands = frame.private_brands.clone();
            this_value = self.current_this()?;
            superclass = frame.superclass.clone();
            home_object = frame.home_object.clone();
            eval_new_target = frame.new_target.clone();
            outer_has_with = !frame.with_environments.is_empty();
            if let Some(module) = Self::frame_module_ref(modules, frame) {
                let function = func_ref(module, frame.func_index);
                allow_eval_new_target = frame.func_index != 0 && !function.is_arrow;
                caller_strict = function.is_strict;
                function_name = function.name.clone();
                let site_pc = direct_site_pc.ok_or_else(|| {
                    InterpError::Internal("direct eval is missing its call-site pc".into())
                })?;
                let site = function
                    .eval_environments
                    .iter()
                    .find(|site| site.pc == site_pc)
                    .ok_or_else(|| {
                        InterpError::Internal(format!(
                            "direct eval call site {site_pc} has no lexical environment metadata"
                        ))
                    })?;
                site_reject_var_arguments = site.reject_var_arguments;
                site_var_conflicts.extend(site.var_conflicts.iter().cloned());
                for binding in &site.bindings {
                    let cell = match binding.source {
                        js_bytecode::module::EvalBindingSource::Local(slot) => {
                            site_local_names.insert(binding.name.clone());
                            frame.locals.get(slot as usize)
                        }
                        js_bytecode::module::EvalBindingSource::Upvalue(slot) => {
                            frame.upvalues.get(slot as usize)
                        }
                    }
                    .ok_or_else(|| {
                        InterpError::Internal(format!(
                            "direct eval binding `{}` refers to a missing cell",
                            binding.name
                        ))
                    })?;
                    outer_bindings.insert(binding.name.clone(), cell.clone());
                }
                for constant in module.constants.items() {
                    let ValueData::String(encoded) = constant.data() else {
                        continue;
                    };
                    let Some((class_id, description)) = encoded.as_str().split_once('\0') else {
                        continue;
                    };
                    let Ok(class_id) = class_id.parse::<u32>() else {
                        continue;
                    };
                    if inherited_brands.contains_key(&class_id) {
                        private_names.insert(description.to_string(), class_id);
                    }
                }
            }
        }

        if direct && !private_names.is_empty() {
            // Function-table ids are local to one BytecodeModule. Direct eval
            // compiles a fresh module whose ids start at 1, while its Private
            // Environment may refer to classes in the caller's module. Keeping
            // both in the same `u32` key space lets an eval-local class id
            // alias an enclosing class id. Reserve the high end for inherited
            // bindings; bytecode function operands are u16, so locally
            // compiled class ids can never enter this range.
            let mut inherited: Vec<_> = private_names.into_iter().collect();
            inherited.sort_by(|left, right| left.0.cmp(&right.0));
            let mut remapped_names = HashMap::with_capacity(inherited.len());
            let mut remapped_brands = HashMap::with_capacity(inherited.len());
            for (index, (description, original_id)) in inherited.into_iter().enumerate() {
                let alias = u32::MAX.checked_sub(index as u32).ok_or_else(|| {
                    InterpError::Internal("direct eval private environment is too large".into())
                })?;
                let brand = inherited_brands.get(&original_id).copied().ok_or_else(|| {
                    InterpError::Internal(format!(
                        "direct eval private name `#{description}` has no runtime brand"
                    ))
                })?;
                remapped_names.insert(description, alias);
                remapped_brands.insert(alias, brand);
            }
            private_names = remapped_names;
            inherited_brands = remapped_brands;
        }

        let inside_initializer = function_name == "<class-instance-initializer>"
            || function_name == "<class-static-initializer>";
        // A direct eval's code runs strict iff the caller runs strict (the
        // calling function's `is_strict`, which already folds in `"use strict"`
        // directives, class contexts and inheriting strict contexts). Indirect
        // eval runs strict only inside a strict global context — here the
        // enclosing `module.is_module` carries that flag via the calling
        // function too. `private_names` alone previously forced strict, which
        // wrongly let non-strict callers slip through (e.g. `arguments = 10`
        // in a strict function's eval was accepted).
        let parse_context = js_parser::early_errors::EvalContext {
            strict: caller_strict || (direct && !private_names.is_empty()),
            private_names: private_names.keys().cloned().collect(),
            allow_super_property: direct && (home_object.is_some() || superclass.is_some()),
            allow_super_call: false,
            allow_new_target: direct && allow_eval_new_target,
            reject_arguments: direct
                && (inside_initializer
                    || self
                        .frames
                        .last()
                        .is_some_and(|frame| frame.reject_eval_arguments)),
            reject_var_arguments: direct && site_reject_var_arguments,
            var_declared_name_conflicts: site_var_conflicts,
        };
        let source = std::sync::Arc::new(js_syntax::SourceFile::from_utf16("<eval>", &source_text));
        let sess = js_parser::ParseSess::from_shared(source.clone());
        let program = js_parser::Parser::new(&sess)
            .parse_syntax(js_syntax::ProgramKind::Script)
            .and_then(|program| {
                let mut errors = js_parser::early_errors::check_eval(&program, &parse_context);
                for diagnostic in &mut errors {
                    diagnostic.classify(js_diagnostics::DiagnosticPhase::EarlyError, "JS-EARLY");
                }
                if errors.is_empty() {
                    Ok(program)
                } else {
                    Err(errors)
                }
            })
            .map_err(|errors| {
                let message = errors
                    .iter()
                    .map(|diagnostic| diagnostic.message.clone())
                    .collect::<Vec<_>>()
                    .join("; ");
                InterpError::Throw(type_error_named("SyntaxError", &message))
            })?;
        // A sloppy direct eval whose caller IS the global environment leaks
        // var/function to the global object. Read the caller frame's explicit
        // `runs_in_global_scope` attribute (set from the bytecode's
        // `is_global_body` when the top-level frame was pushed) rather than
        // guessing from `func_index`/`outer_bindings`, which cannot tell a
        // Script `<main>` from a Module `<main>` (both func_index 0, both empty
        // outer bindings) or from a no-locals ordinary function. Indirect eval
        // ignores the caller (`direct` is false) — its own `is_global_body`
        // decides whether it runs in the global scope.
        let caller_is_global = direct && self.frames.last().is_some_and(|f| f.runs_in_global_scope);
        let eval_has_use_strict = program
            .body
            .iter()
            .map_while(|item| match item {
                js_syntax::ast::ProgramItem::Stmt(js_syntax::ast::Stmt::Expr { expr, .. }) => {
                    match expr.as_ref() {
                        js_syntax::ast::Expr::Lit(js_syntax::ast::Lit::String(_, value, _, _)) => {
                            Some(value.as_str())
                        }
                        _ => None,
                    }
                }
                _ => None,
            })
            .any(|directive| directive == "use strict");
        let var_target_is_outer =
            direct && !caller_is_global && !caller_strict && !eval_has_use_strict;
        if var_target_is_outer {
            let frame = self.frames.last_mut().ok_or_else(|| {
                InterpError::Internal("direct eval has no caller VariableEnvironment".into())
            })?;
            // EvalDeclarationInstantiation creates new var bindings in THIS
            // VariableEnvironment. An existing local belongs to the same
            // record and is reused. Runtime-created bindings deliberately stay
            // OUT of `outer_bindings`: compiling them as static upvalues would
            // let a closure retain a deleted cell. They resolve dynamically
            // through the captured Environment Record instead.
            for name in js_bytecode::eval_var_declared_names(&program) {
                if site_local_names.contains(&name) {
                    continue;
                }
                // A like-named UPVALUE is not a binding in the caller's own
                // VariableEnvironment. Sloppy eval creates a new binding in
                // that nearer record, so the eval compiler must not retain the
                // outer upvalue as its static target. The pre-eval Reference
                // held by a compound assignment still points at that upvalue;
                // subsequent name resolution sees this fresh dynamic cell.
                outer_bindings.remove(&name);
                frame
                    .dynamic_environment
                    .borrow_mut()
                    .entry(name)
                    .or_insert_with(|| js_runtime::value::DynamicBinding {
                        cell: js_runtime::value::Cell::mutable(Value::undefined()),
                        deletable: true,
                    });
            }
        }
        let bytecode = js_bytecode::compile_eval_program_with_source(
            &program,
            source,
            private_names,
            {
                let mut names: Vec<_> = outer_bindings.keys().cloned().collect();
                names.sort();
                names
            },
            direct,
            caller_is_global,
            caller_strict,
            var_target_is_outer,
            outer_has_with,
        )
        .map_err(|errors| {
            let message = errors
                .iter()
                .map(|diagnostic| diagnostic.message.clone())
                .collect::<Vec<_>>()
                .join("; ");
            InterpError::Throw(type_error_named("SyntaxError", &message))
        })?;

        // GlobalDeclarationInstantiation for an eval body that runs in the
        // global scope (an indirect eval, or a direct eval whose caller IS the
        // global environment): its top-level var/function/lexical declarations
        // enter the realm's GlobalEnvironmentRecord. A direct eval inside a
        // function (outer_bindings non-empty) compiles to the slot model with
        // empty global_declarations, so this is a no-op for it and the eval's
        // declarations stay in the caller's environment — never mistaken for a
        // Script global declaration.
        let eval_bytecode = Rc::new(bytecode);
        let eval_code_id = self
            .persistent
            .borrow_mut()
            .register_code(eval_bytecode.clone())
            .map_err(|_| InterpError::Internal("code store id space exhausted".into()))?;
        self.global_declaration_instantiation(&eval_bytecode, eval_code_id, true)?;

        let mut ordered_bindings: Vec<_> = outer_bindings.into_iter().collect();
        ordered_bindings.sort_by(|left, right| left.0.cmp(&right.0));
        let outer_cells = ordered_bindings.into_iter().map(|(_, cell)| cell).collect();
        self.run_eval_bytecode(
            modules,
            eval_code_id,
            eval_bytecode,
            this_value,
            inherited_brands,
            superclass,
            home_object,
            eval_new_target,
            outer_cells,
            direct,
        )
    }

    fn run_eval_bytecode(
        &mut self,
        enclosing_modules: &BytecodeGraph<'_>,
        eval_code_id: js_runtime::code::CodeId,
        eval_bytecode: Rc<BytecodeModule>,
        this_value: Value,
        private_brands: HashMap<u32, u64>,
        superclass: Option<Value>,
        home_object: Option<Value>,
        new_target: Option<Value>,
        outer_cells: Vec<js_runtime::value::Cell>,
        capture_caller_environment: bool,
    ) -> Result<Value, InterpError> {
        js_bytecode::verify_module(&eval_bytecode).map_err(|errors| {
            InterpError::Internal(format!("invalid eval bytecode: {}", errors[0]))
        })?;
        let caller_depth = self.frames.len();
        let mut frame = CallFrame::for_module(
            None,
            0,
            eval_bytecode.main.locals.slot_count(),
            eval_bytecode.main.span,
        );
        frame.realm_id = Some(self.realm_id);
        frame.set_stored_code(eval_code_id, eval_bytecode.clone());
        // An eval body runs in the global scope only when its declarations
        // leak to the global object (compiler's `is_global_body`): a sloppy
        // INDIRECT eval, or a sloppy DIRECT eval whose caller IS the global
        // environment. A nested direct eval whose caller is a function, and
        // any strict eval, keep their declarations in the eval's own frame.
        frame.runs_in_global_scope = eval_bytecode.is_global_body;
        // Apply per-slot BindingKind so a `let`/`const` declared inside the
        // eval starts in the TDZ, matching direct eval's lexical behavior.
        frame.locals = build_locals(&eval_bytecode.main, &[]);
        frame.this = this_value.clone();
        frame.this_binding = js_runtime::value::Cell::mutable(this_value);
        frame.private_brands = private_brands;
        frame.superclass = superclass;
        frame.home_object = home_object;
        frame.new_target = new_target;
        if capture_caller_environment {
            let caller = self.frames.last().ok_or_else(|| {
                InterpError::Internal("direct eval lost its caller environment".into())
            })?;
            frame.outer_dynamic_environments = std::iter::once(caller.dynamic_environment.clone())
                .chain(caller.outer_dynamic_environments.iter().cloned())
                .collect();
            frame.with_environments = caller.with_environments.clone();
        }
        frame.upvalues = eval_bytecode
            .main
            .upvalues
            .iter()
            .map(|spec| {
                if !spec.is_local {
                    return Err(InterpError::Internal(
                        "eval outer binding unexpectedly references an upvalue".into(),
                    ));
                }
                outer_cells
                    .get(spec.index as usize)
                    .cloned()
                    .ok_or_else(|| {
                        InterpError::Internal(format!(
                            "eval outer binding slot {} is missing",
                            spec.index
                        ))
                    })
            })
            .collect::<Result<Vec<_>, _>>()?;
        self.frames.push(frame);
        // EvalDeclarationInstantiation hoists function declarations into the
        // caller's VariableEnvironment. Instantiate them only after the eval
        // frame is active so `function_value` captures the eval lexical cells
        // and synthetic outer upvalues from that exact environment.
        let mut seen = std::collections::HashSet::new();
        let mut initializers = Vec::new();
        for (name, function_id) in eval_bytecode.eval_function_initializers.iter().rev() {
            if seen.insert(name.as_str()) {
                initializers.push((name.clone(), *function_id));
            }
        }
        initializers.reverse();
        for (name, function_id) in initializers {
            let function = self.function_value(&eval_bytecode, None, function_id)?;
            self.set_static_name(&eval_bytecode, &name, Value::function(function), false)?;
        }
        while self.frames.len() > caller_depth {
            match self.step(enclosing_modules) {
                Ok(Step::More) => {}
                Ok(Step::Done(value)) => return Ok(value),
                Ok(Step::Suspend(_)) => {
                    return Err(InterpError::Internal(
                        "await is not supported in classic eval code".into(),
                    ))
                }
                Err(error) => match self.handle_exception(enclosing_modules, error, caller_depth) {
                    Ok(()) => {}
                    Err(error) => return Err(error),
                },
            }
        }
        Ok(self.top().stack.pop())
    }

    fn private_name(
        &self,
        module: &BytecodeModule,
        operand: u16,
    ) -> Result<js_runtime::object::PrivateName, InterpError> {
        let encoded = match module.constants.get(operand).data() {
            ValueData::String(value) => value.as_str(),
            _ => {
                return Err(InterpError::Internal(
                    "private-name operand is not a string constant".into(),
                ))
            }
        };
        let (class_id, description) = encoded.split_once('\0').ok_or_else(|| {
            InterpError::Internal("private-name constant has no class identity".into())
        })?;
        let class_id = class_id.parse::<u32>().map_err(|_| {
            InterpError::Internal("private-name constant has an invalid class identity".into())
        })?;
        let brand = self
            .frames
            .last()
            .and_then(|frame| frame.private_brands.get(&class_id))
            .copied()
            .ok_or_else(|| {
                InterpError::Internal(format!(
                    "private environment for class function {class_id} was not captured"
                ))
            })?;
        Ok(js_runtime::object::PrivateName {
            brand,
            description: description.to_string(),
        })
    }

    /// §9.2.1.2 OrdinaryCallBindThis for sloppy (non-strict) non-arrow ordinary
    /// functions: a null/undefined `this` is replaced with the current realm's
    /// global object, a primitive is wrapped via ToObject, and an object is kept
    /// unchanged. Strict functions, arrows, native calls and `new` invocations
    /// each bind `this` through their own path and never reach here.
    fn ordinary_call_bind_this(&self, this: Value) -> Result<Value, InterpError> {
        match this.data() {
            ValueData::Null | ValueData::Undefined => {
                Ok(Value::object(self.ctx.realm.borrow().global_object.clone()))
            }
            ValueData::Object(_) | ValueData::Function(..) | ValueData::Generator(_, _) => Ok(this),
            _ => self.to_object(&this),
        }
    }

    /// Push a new frame for `callee` with the given `this` binding and args.
    /// `is_construct` marks a `new` invocation, which keeps the fresh object as
    /// the result unless the constructor explicitly returns an object.
    fn invoke(
        &mut self,
        modules: &BytecodeGraph<'_>,
        callee: Value,
        args: Vec<Value>,
        this: Value,
        is_construct: bool,
        new_target: Option<Value>,
    ) -> Result<(), InterpError> {
        if let Some(proxy) = self.active_proxy(&callee)? {
            if !proxy.target.is_function() {
                return Err(InterpError::Throw(type_error(if is_construct {
                    "value is not a constructor"
                } else {
                    "value is not callable"
                })));
            }
            if is_construct {
                return Err(InterpError::Internal(
                    "Proxy construction bypassed construct_value".into(),
                ));
            }
            let trap = self.get_property_value(
                modules,
                &proxy.handler,
                &Value::string("apply"),
                &proxy.handler,
            )?;
            let result = if trap.is_nullish() {
                self.call_value(modules, proxy.target, args, this)?
            } else {
                if !trap.is_function() {
                    return Err(InterpError::Throw(type_error(
                        "Proxy apply trap is not callable",
                    )));
                }
                let arguments = make_array(args, self.array_prototype());
                self.call_value(
                    modules,
                    trap,
                    vec![proxy.target, this, arguments],
                    proxy.handler,
                )?
            };
            self.top().stack.push(result);
            return Ok(());
        }
        let f = match callee.as_function() {
            Some(f) => f.clone(),
            None => {
                return Err(InterpError::Throw(type_error(if is_construct {
                    "value is not a constructor"
                } else {
                    "value is not callable"
                })));
            }
        };
        if is_construct && !f.is_constructor {
            return Err(InterpError::Throw(type_error("value is not a constructor")));
        }
        let callee_realm = f.object.borrow().function_realm.unwrap_or(self.realm_id);
        self.activate_realm(callee_realm)?;
        let mut args = args;
        if !f.bound_args.is_empty() {
            let mut combined = f.bound_args.clone();
            combined.extend(args);
            args = combined;
        }
        let this = if is_construct {
            this
        } else {
            f.bound_this.as_deref().cloned().unwrap_or(this)
        };
        // Bound recursion depth: JS calls drive Rust recursion through
        // `step → invoke → call_value → step`, so this prevents a native
        // stack-overflow abort on deep or runaway recursion.
        if self.frames.len() >= MAX_FRAMES {
            return Err(InterpError::Internal("maximum call depth exceeded".into()));
        }
        // Native (builtin) function: run it and handle the result.
        if let Some(nid) = f.native {
            return self.invoke_native_function(
                modules,
                nid,
                f,
                args,
                this,
                is_construct,
                new_target,
                callee_realm,
            );
        }
        self.invoke_bytecode_function(
            modules,
            callee,
            f,
            args,
            this,
            is_construct,
            new_target,
            callee_realm,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn invoke_native_function(
        &mut self,
        modules: &BytecodeGraph<'_>,
        native_id: u16,
        function: JsFunction,
        args: Vec<Value>,
        this: Value,
        is_construct: bool,
        new_target: Option<Value>,
        callee_realm: js_runtime::code::RealmId,
    ) -> Result<(), InterpError> {
        // native 执行期间(含其 Rust 局部/Vec 持值跨 JS 回调)禁止自动 GC:
        // 那些值不在精确根也不在栈上,见 heap::NATIVE_DEPTH 文档。
        let _native_scope = js_runtime::gc::heap::NativeScope::enter();
        let caller_realm = self
            .frames
            .last()
            .and_then(|frame| frame.realm_id)
            .unwrap_or(callee_realm);
        // A native call made from `finally` must not erase the stack of an
        // exception already propagating through that finally block. Give the
        // native invocation a clean trace, then restore the prior one only
        // when the native call completes normally.
        let prior_trace = std::mem::take(&mut self.error_trace);
        // SAFETY: a native call never mutates `self.natives` (the table is
        // fixed after construction), so a `*const` borrow is stable for the
        // call's duration even though `self` is borrowed mutably inside it.
        let native_ptr: *const dyn NativeFn = self.natives[native_id as usize].as_ref();
        let result = unsafe {
            (&*native_ptr).call(
                self,
                modules,
                this,
                &function,
                args,
                is_construct,
                new_target,
            )
        };
        self.activate_realm(caller_realm)?;
        match result {
            Ok(NativeResult::Value(value)) => {
                self.error_trace = prior_trace;
                self.top().stack.push(value)
            }
            Ok(NativeResult::ResumeGenerator(generator, kind, argument)) => {
                self.error_trace = prior_trace;
                self.checkout_generator(generator, kind, argument)?;
            }
            Ok(NativeResult::ResumeAsyncGenerator(generator, kind, argument, promise)) => {
                self.error_trace = prior_trace;
                self.checkout_generator(generator, kind, argument.clone())?;
                self.top().async_generator_promise = Some(promise);
                if kind == GeneratorResumeKind::Return {
                    self.suspend_async_generator_return_request(modules, argument)?;
                }
            }
            Err(error) => return Err(error),
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn invoke_bytecode_function(
        &mut self,
        modules: &BytecodeGraph<'_>,
        callee: Value,
        f: JsFunction,
        args: Vec<Value>,
        this: Value,
        is_construct: bool,
        new_target: Option<Value>,
        callee_realm: js_runtime::code::RealmId,
    ) -> Result<(), InterpError> {
        // Resolve the callee's Module Record identity to the active graph's
        // slot, propagating `None`: a Script/eval function (no Module Record),
        // or a module function whose instance was created by a prior
        // `run_module` whose mapping is gone, has no slot in the active graph.
        // Such callees resolve bytecode by `CodeId` and run on captured cells;
        // the few operations that DO need an active host graph check for `None`
        // and report a clear error rather than aliasing another graph's slot 0.
        let module_index = f.module_instance.and_then(|id| self.slot_for(id));
        // Script/eval functions resolve their bytecode by `CodeId` from the
        // engine code store (so a helper declared in one execution stays
        // callable in the next); module-graph functions (code == NULL) resolve
        // via `module_index` against the active graph. The retained `Rc` keeps
        // the bytecode alive for the callee frame's lifetime; borrowing it
        // here (no `Rc::as_ptr`) is sound because `callee_retained` outlives
        // every use of `module` below.
        let mut callee_retained: Option<Rc<BytecodeModule>> = None;
        if !f.code.is_null() {
            callee_retained = Some(self.resolve_frame_code(f.code)?);
        }
        let module: &BytecodeModule = match &callee_retained {
            Some(rc) => &**rc,
            None => {
                // No CodeId → resolve bytecode from the active graph, which
                // needs a real slot. `None` means the callee's instance is not
                // in this graph (and its `code` would otherwise be non-null) —
                // an internal invariant violation, never slot 0.
                let Some(slot) = module_index else {
                    return Err(InterpError::Internal(
                        "module-graph function has no active graph slot to resolve bytecode".into(),
                    ));
                };
                let Some(module_ptr) = self.module_ptr(modules, slot) else {
                    return Err(InterpError::Internal(format!(
                        "function refers to missing bytecode module {slot}"
                    )));
                };
                // SAFETY: graph modules outlive this dispatch call.
                unsafe { &*module_ptr }
            }
        };
        let id = f.id as usize;
        let func = func_ref(module, id);
        // §9.2.1 [[Call]] step 1: a class constructor invoked without `new`
        // throws TypeError before any parameter or body logic runs (so a stray
        // `Derived()` never reaches `super()` / instance initialization).
        if func.is_class_constructor && !is_construct {
            return Err(InterpError::Throw(type_error(
                "class constructor cannot be invoked without 'new'",
            )));
        }
        // §9.2.1.2 OrdinaryCallBindThis: a sloppy (non-strict) non-arrow
        // ordinary function wraps a null/undefined `this` to the realm's global
        // object and a primitive via ToObject. Strict functions and arrows keep
        // their own `this`; native calls returned above; `new` binds the fresh
        // object. Applied before the generator state / frame is created so both
        // paths observe the bound value (and so a sloppy `function*` also binds
        // the global object).
        let this = if !is_construct && !func.is_strict && !func.is_arrow {
            self.ordinary_call_bind_this(this)?
        } else {
            this
        };
        // Calling a `function*` creates a generator object (it does not run).
        if func.is_generator && !is_construct {
            let prologue_end = func.prologue_end;
            if prologue_end == 0 {
                // Simple parameters: nothing to run before the first `.next()`.
                let state = self.make_generator_state(
                    module,
                    module_index,
                    id,
                    &f,
                    callee.clone(),
                    args,
                    this,
                )?;
                let object = self.generator_instance_object(&f, func.is_async);
                self.top().stack.push(Value::generator_with_object(
                    Gc::new(state),
                    object,
                ));
                return Ok(());
            }
            // Non-simple parameters (destructuring / defaults / rest): run the
            // parameter prologue synchronously so a parameter-initialization
            // abrupt completion (e.g. `f(null)` where `f` destructures an
            // array) throws at the call site rather than being deferred to the
            // first `.next()`. The body itself stays lazy from `prologue_end`.
            let state = self.make_generator_state(
                module,
                module_index,
                id,
                &f,
                callee.clone(),
                args,
                this,
            )?;
            let gen = Gc::new(state);
            self.checkout_generator(gen.clone(), GeneratorResumeKind::Next, Value::undefined())?;
            let target = self.frames.len();
            let end = prologue_end as usize;
            while self.frames.len() >= target {
                if self.frames.last().is_some_and(|fr| fr.pc >= end) {
                    break;
                }
                match self.step(modules) {
                    Ok(Step::More) => {}
                    Ok(Step::Done(_) | Step::Suspend(_)) => break,
                    Err(e) => {
                        // The prologue threw. The frame carries the generator
                        // owner, so handle_exception runs any prologue finally
                        // (e.g. array-pattern IterClose), marks the generator
                        // done, and unwinds past it to the caller
                        // (stop_depth = target - 1), propagating the abrupt
                        // completion to the call site. It returns Err once the
                        // generator frame is gone.
                        if let Err(e) = self.handle_exception(modules, e, target - 1) {
                            return Err(e);
                        }
                    }
                }
            }
            // Prologue completed normally: checkin the frame as a suspended-
            // start state with `pc = prologue_end` (body entry). The generator
            // object is allocated only NOW: FunctionDeclarationInstantiation
            // (including default initializers that mutate `f.prototype`) must
            // finish before GetPrototypeFromConstructor observes that value.
            if self.frames.len() >= target {
                self.checkin_generator_start(gen.clone(), end);
                let generator_object = self.generator_instance_object(&f, func.is_async);
                self.top()
                    .stack
                    .push(Value::generator_with_object(gen, generator_object));
            }
            return Ok(());
        }
        let (slot_count, _param_count, span) = func_meta(module, id);
        let mut nf = CallFrame::for_module(module_index, id, slot_count, span);
        nf.realm_id = Some(callee_realm);
        // Inherit the callee's Module Record identity: a function declared in a
        // module body always runs in that module's instance, regardless of where
        // it is invoked from. Script/eval functions carry `None`.
        nf.module_instance = f.module_instance;
        if let Some(rc) = &callee_retained {
            nf.set_stored_code(f.code, rc.clone());
        }
        nf.arguments = args.clone();
        // Instantiate locals honoring per-slot BindingKind (TDZ for let/const,
        // argument for parameters, undefined for var/scratch). This is what
        // gives a `let`/`const` binding its Temporal Dead Zone before the
        // declarator's `InitLocal` runs.
        nf.locals = build_locals(func, &args);
        initialize_function_name_binding(func, &callee, &nf.locals)?;
        nf.upvalues = f.upvalues.clone();
        nf.outer_dynamic_environments = f.dynamic_environments.clone();
        nf.with_environments = f.with_environments.clone();
        if func.is_async {
            nf.async_promise = Some(crate::builtins::promise_pending(self));
        }
        if f.this_cell.is_some() {
            nf.captured_this = f.this_cell.clone();
        } else {
            nf.this = this.clone();
            nf.this_binding = if is_construct && f.superclass.is_some() {
                js_runtime::value::Cell::uninitialized(true)
            } else {
                js_runtime::value::Cell::mutable(this)
            };
        }
        nf.is_construct = is_construct;
        nf.constructor = if is_construct {
            Some(callee.clone())
        } else if func.is_arrow {
            f.lexical_constructor.as_deref().cloned()
        } else {
            None
        };
        nf.new_target = if func.is_arrow {
            f.lexical_new_target.as_deref().cloned()
        } else {
            new_target
        };
        nf.superclass = f.superclass.as_deref().cloned();
        nf.home_object = f.home_object.as_deref().cloned();
        nf.reject_eval_arguments = f.reject_eval_arguments
            || matches!(
                func.name.as_str(),
                "<class-instance-initializer>" | "<class-static-initializer>"
            );
        nf.private_brands = f.private_brands;
        nf.class_field_keys = f.class_field_keys;
        // Non-arrow functions get an Arguments exotic object bound to the
        // `arguments` local slot. Arrows resolve `arguments` lexically.
        if !func.is_arrow {
            self.install_arguments_object(func, &callee, &args, &mut nf.locals);
        }
        self.frames.push(nf);
        Ok(())
    }

    /// Build the Arguments exotic object for a non-arrow function call and
    /// install it into the `arguments` local slot (declared by the bytecode
    /// compiler for every non-arrow function). Returns without doing anything
    /// when the function has no `arguments` local (e.g. it is captured as an
    /// upvalue, or the function is an arrow — arrows never reach here).
    ///
    /// Mapped (`!is_strict && is_simple_params`): the numeric indices
    /// `[0, param_count)` share their `Cell` with the corresponding formal
    /// parameter local, so writes to `arguments[i]` and the parameter stay in
    /// sync. Unmapped: arguments are copied as ordinary own data properties.
    fn install_arguments_object(
        &self,
        func: &BytecodeFunction,
        callee: &Value,
        args: &[Value],
        locals: &mut [js_runtime::value::Cell],
    ) {
        // Use the compiler-recorded slot for the implicit Arguments object
        // rather than re-resolving `"arguments"` by name: a function whose
        // PARAMETER is literally named `arguments` has `arguments_object_slot
        // == None` (the identifier binds to the parameter, ES5 S13_A15), and
        // resolving by name would clobber that parameter with the exotic
        // object.
        let Some(slot) = func.arguments_object_slot else {
            return;
        };
        let slot = slot as usize;
        if slot >= locals.len() {
            return;
        }
        let mapped = !func.is_strict && func.is_simple_params;
        // ECMA-262 §10.4.4: arguments exotic objects inherit from
        // `%ObjectPrototype%`, NOT `%ArrayPrototype%`. `@@iterator` is installed
        // as an own symbol property on BOTH mapped and unmapped arguments,
        // valued at `%Array.prototype.values%` (§10.4.4.7/§10.4.4.8 step 7).
        let proto = self
            .ctx
            .realm
            .borrow()
            .object_proto
            .as_ref()
            .map(|handle| Value::object(handle.clone()));
        let object = js_runtime::object::ObjectData::new_handle();
        {
            let mut data = object.borrow_mut();
            data.proto = proto;
            data.class = "Arguments";
            let param_count = func.locals.param_count as usize;
            // Which parameter indices are mapped. CreateMappedArgumentsObject
            // walks the formals backwards and skips a name already mapped, so a
            // duplicate parameter name maps only its last occurrence; indices
            // are mapped only while `i < argCount` (fewer args than formals →
            // the trailing formal indices are NOT mapped) and only for
            // identifier params.
            let mapped_cells = if mapped {
                let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
                let mut cells: Vec<Option<js_runtime::value::Cell>> =
                    vec![None; param_count.min(args.len())];
                for i in (0..param_count.min(args.len())).rev() {
                    let name = func
                        .locals
                        .param_names
                        .get(i)
                        .map(String::as_str)
                        .unwrap_or_default();
                    if name.is_empty() || !seen.insert(name) {
                        continue;
                    }
                    cells[i] = Some(locals[i].clone());
                }
                cells
            } else {
                Vec::new()
            };
            // Install every argument as a real data property so enumeration
            // (Object.keys / spread / for-in) sees them. For mapped indices the
            // get/set exotic path still consults the shared cell first, keeping
            // the live parameter binding authoritative.
            let indexed_attr = js_runtime::object::Attribute {
                writable: true,
                enumerable: true,
                configurable: true,
            };
            for (i, value) in args.iter().enumerate() {
                data.insert_string_property(
                    i.to_string(),
                    js_runtime::object::PropertyDescriptor::Data {
                        value: value.clone(),
                        attr: indexed_attr,
                    },
                );
            }
            // `length` is `{ writable:true, enumerable:false, configurable:true }`
            // for both mapped and unmapped arguments (§10.4.4.6 / §10.4.4.7).
            data.insert_string_property(
                "length".to_string(),
                js_runtime::object::PropertyDescriptor::Data {
                    value: Value::integer(args.len() as i32),
                    attr: js_runtime::object::Attribute {
                        writable: true,
                        enumerable: false,
                        configurable: true,
                    },
                },
            );
            // Both mapped and unmapped arguments install `@@iterator` =
            // `%Array.prototype.values%` (§10.4.4.7 step 7 / §10.4.4.8 step 7).
            // Use the STABLE intrinsic captured at realm bootstrap, so a user
            // overwrite of `Array.prototype[Symbol.iterator]` does not change
            // what freshly-created arguments objects expose.
            let realm = self.ctx.realm.borrow();
            if let Some(iter_fn) = realm.array_iterator_fn.clone() {
                let sym = js_runtime::value::JsSymbol::iterator();
                data.insert_symbol_property(
                    sym.id,
                    js_runtime::object::PropertyDescriptor::Data {
                        value: iter_fn,
                        attr: js_runtime::object::Attribute {
                            writable: true,
                            enumerable: false,
                            configurable: true,
                        },
                    },
                );
            }
            // The shared `%ThrowTypeError%` accessor function, present only for
            // unmapped arguments (installed as the getter AND setter of the
            // own `callee` / `caller` accessors).
            let thrower = if mapped {
                // Sloppy mapped arguments: `callee` is a real data property
                // holding the invoked function, `{writable:true,
                // enumerable:FALSE, configurable:true}` (§10.4.4.7 step 18).
                data.insert_string_property(
                    "callee".to_string(),
                    js_runtime::object::PropertyDescriptor::Data {
                        value: callee.clone(),
                        attr: js_runtime::object::Attribute {
                            writable: true,
                            enumerable: false,
                            configurable: true,
                        },
                    },
                );
                None
            } else {
                // `%ThrowTypeError%` is the realm singleton (minted once at
                // bootstrap), so every unmapped arguments object shares the
                // SAME getter/setter function.
                let thrower = realm
                    .throw_type_error
                    .clone()
                    .expect("realm %ThrowTypeError% not initialized");
                // Unmapped arguments (strict OR non-simple params): `callee` is
                // an own accessor property whose getter AND setter are the
                // shared `%ThrowTypeError%` function — any read or write throws
                // TypeError (§10.4.4.6 / OrdinaryCallBindArguments step 7).
                // `%ThrowTypeError%` is a non-constructable function; the
                // descriptor is { [[Get]]: thrower, [[Set]]: thrower,
                //   [[Enumerable]]: false, [[Configurable]]: false }. `caller`
                // is NOT an own property (§10.4.4.6 defines only `callee`).
                let thrower_attr = js_runtime::object::Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: false,
                };
                let thrower_accessor = js_runtime::object::PropertyDescriptor::Accessor {
                    get: Some(thrower.clone()),
                    set: Some(thrower.clone()),
                    attr: thrower_attr,
                };
                data.insert_string_property("callee".to_string(), thrower_accessor);
                Some(thrower)
            };
            data.arguments = Some(Rc::new(js_runtime::object::ArgumentsData {
                parameter_cells: mapped_cells,
                length: args.len(),
                mapped,
                callee: callee.clone(),
                strict: func.is_strict,
                thrower,
                deleted: vec![false; if mapped { param_count } else { 0 }],
            }));
        }
        // The slot is a `Var` initialised to undefined by build_locals; use
        // set_mutable (InitializeBinding-or-assign for an already-initialised
        // mutable binding) to publish the arguments object.
        let _ = locals[slot].set_mutable(Value::object(object));
    }

    /// Create the ordinary object identity for a generator invocation.
    /// GetPrototypeFromConstructor uses the function's public `.prototype`
    /// when it is an object and otherwise the defining realm's intrinsic.
    fn generator_instance_object(
        &self,
        function: &JsFunction,
        is_async: bool,
    ) -> js_runtime::object::JsObject {
        let public_prototype = function
            .object
            .borrow()
            .properties
            .get("prototype")
            .and_then(|descriptor| match descriptor {
                PropertyDescriptor::Data { value, .. } => obj_as_object(value).cloned(),
                PropertyDescriptor::Accessor { .. } => None,
            });
        let prototype = public_prototype.or_else(|| function.generator_default_proto.clone());
        let object = js_runtime::object::ObjectData::new_handle();
        {
            let mut data = object.borrow_mut();
            data.class = if is_async {
                "AsyncGenerator"
            } else {
                "Generator"
            };
            data.proto = prototype.map(Value::object);
        }
        object
    }

    /// Build the suspended state for a freshly-called generator function.
    fn make_generator_state(
        &self,
        module: &BytecodeModule,
        _graph_slot: Option<usize>,
        id: usize,
        f: &JsFunction,
        callee: Value,
        args: Vec<Value>,
        this: Value,
    ) -> Result<GeneratorState, InterpError> {
        let func = func_ref(module, id);
        let slot_count = func.locals.slot_count();
        // Same BindingKind-aware instantiation as `invoke`: let/const begin in
        // the TDZ so a generator body reading them before the declarator runs
        // raises ReferenceError, and parameter slots receive their argument.
        let mut locals = build_locals(func, &args);
        initialize_function_name_binding(func, &callee, &locals)?;
        let _ = slot_count;
        // Non-arrow generators get an Arguments exotic object too (arrow
        // generators resolve `arguments` lexically and never reach here).
        if !func.is_arrow {
            self.install_arguments_object(func, &callee, &args, &mut locals);
        }
        Ok(GeneratorState {
            realm_id: self.realm_id,
            // Copy the JsFunction's Module Record identity into the suspended
            // generator state so the generator resumes in its declaring module
            // even after the active graph is rebuilt. Script/eval functions
            // carry `None`.
            module_instance: f.module_instance,
            code: f.code,
            func_index: id as u32,
            pc: 0,
            locals,
            stack: Vec::new(),
            arguments: args.clone(),
            upvalues: f.upvalues.clone(),
            dynamic_environment: js_runtime::value::new_dynamic_environment(),
            outer_dynamic_environments: f.dynamic_environments.clone(),
            with_environments: f.with_environments.clone(),
            binding_references: HashMap::new(),
            statement_completion: None,
            private_brands: f.private_brands.clone(),
            private_environment_stack: Vec::new(),
            this: if f.this_cell.is_some() {
                Value::undefined()
            } else {
                this
            },
            captured_this: f.this_cell.clone(),
            home_object: f.home_object.as_deref().cloned(),
            reject_eval_arguments: f.reject_eval_arguments,
            is_async: func.is_async,
            delegate: None,
            try_stack: Vec::new(),
            pending_completion: None,
            disposable_scopes: Vec::new(),
            pending_control: None,
            async_state: None,
            done: false,
            executing: false,
            started: false,
        })
    }

    /// Resume a paused generator: check its frame state out into a live
    /// `CallFrame`, push the `.next(arg)` argument (for non-first resumes), and
    /// push the frame so the dispatch loop continues it.
    fn checkout_generator(
        &mut self,
        gen: Gc<GeneratorState>,
        kind: GeneratorResumeKind,
        arg: Value,
    ) -> Result<(), InterpError> {
        let (
            done,
            started,
            realm_id,
            module_instance,
            code,
            func_index,
            pc,
            locals,
            stack,
            upvalues,
            dynamic_environment,
            outer_dynamic_environments,
            with_environments,
            binding_references,
            statement_completion,
            private_brands,
            private_environment_stack,
            this,
            captured_this,
            home_object,
            reject_eval_arguments,
            try_stack,
            pending_completion,
            disposable_scopes,
            pending_control,
        ) = {
            let mut s = gen.borrow_mut();
            if s.done {
                // Already finished: return {undefined, true}.
                drop(s);
                self.top().stack.push(iter_result(Value::undefined(), true));
                return Ok(());
            }
            if s.executing {
                return Err(InterpError::Throw(type_error(
                    "Generator is already executing",
                )));
            }
            let started = s.started;
            s.started = true;
            s.executing = true;
            (
                false,
                started,
                s.realm_id,
                s.module_instance,
                s.code,
                s.func_index,
                s.pc,
                std::mem::take(&mut s.locals),
                std::mem::take(&mut s.stack),
                std::mem::take(&mut s.upvalues),
                s.dynamic_environment.clone(),
                std::mem::take(&mut s.outer_dynamic_environments),
                std::mem::take(&mut s.with_environments),
                std::mem::take(&mut s.binding_references),
                s.statement_completion.take(),
                std::mem::take(&mut s.private_brands),
                std::mem::take(&mut s.private_environment_stack),
                std::mem::replace(&mut s.this, Value::undefined()),
                s.captured_this.take(),
                s.home_object.take(),
                s.reject_eval_arguments,
                std::mem::take(&mut s.try_stack),
                s.pending_completion.take(),
                std::mem::take(&mut s.disposable_scopes),
                s.pending_control.take(),
            )
        };
        let _ = done;
        // Resolve the generator's Module Record identity to the active graph's
        // slot, propagating `None`. A generator suspended across a `run_module`
        // boundary resumes by `CodeId` (Stored); `graph_slot` stays `None` and a
        // host-graph op would error rather than alias slot 0.
        let graph_slot = module_instance.and_then(|id| self.slot_for(id));
        let mut frame =
            CallFrame::for_module(graph_slot, func_index as usize, 0, js_syntax::Span::DUMMY);
        frame.realm_id = Some(realm_id);
        frame.module_instance = module_instance;
        if !code.is_null() {
            frame.set_stored_code(code, self.resolve_frame_code(code)?);
        }
        frame.pc = pc;
        frame.locals = locals;
        frame.upvalues = upvalues;
        frame.dynamic_environment = dynamic_environment;
        frame.outer_dynamic_environments = outer_dynamic_environments;
        frame.with_environments = with_environments;
        frame.binding_references = binding_references;
        frame.statement_completion = statement_completion;
        frame.private_brands = private_brands;
        frame.private_environment_stack = private_environment_stack;
        frame.this = this.clone();
        frame.this_binding = js_runtime::value::Cell::mutable(this);
        frame.captured_this = captured_this;
        frame.home_object = home_object;
        frame.reject_eval_arguments = reject_eval_arguments;
        frame.generator = Some(gen);
        frame.try_stack = try_stack
            .into_iter()
            .map(|state| crate::frame::ActiveTry {
                catch_pc: state.catch_pc,
                finally_pc: state.finally_pc,
            })
            .collect();
        frame.completion = pending_completion;
        frame.disposable_scopes = disposable_scopes;
        frame.pending_control = pending_control;
        for v in stack {
            frame.stack.push(v);
        }
        if started {
            frame.generator_resume = Some((kind, arg));
        }
        self.frames.push(frame);
        Ok(())
    }
}

/// Build the default native-function table (generator `.next`/`.return`/`.
/// throw`, then the Array/String builtin methods).
fn default_natives() -> Vec<Box<dyn NativeFn>> {
    let mut v: Vec<Box<dyn NativeFn>> =
        vec![Box::new(GenNext), Box::new(GenReturn), Box::new(GenThrow)];
    v.extend(crate::builtins::all_builtins());
    v
}

/// Construct an iterator-result object `{ value, done }`.
pub(crate) fn iter_result(value: Value, done: bool) -> Value {
    let o = js_runtime::object::ObjectData::new_handle();
    {
        let mut b = o.borrow_mut();
        b.properties.insert(
            "value".to_string(),
            js_runtime::object::PropertyDescriptor::data(value),
        );
        b.properties.insert(
            "done".to_string(),
            js_runtime::object::PropertyDescriptor::data(Value::boolean(done)),
        );
    }
    Value::object(o)
}

/// Pop `n` args and the callee from the current frame's operand stack.
fn pop_args(interp: &mut Interpreter, n: u16) -> (Value, Vec<Value>) {
    let frame = interp.frames.last_mut().unwrap();
    let n = n as usize;
    let mut args: Vec<Value> = (0..n).map(|_| frame.stack.pop()).collect();
    args.reverse();
    let callee = frame.stack.pop();
    (callee, args)
}

pub(crate) fn argument_list_values(arguments: &Value) -> Result<Vec<Value>, InterpError> {
    let object = obj_as_object(arguments)
        .ok_or_else(|| InterpError::Internal("dynamic argument list is not an Array".into()))?;
    let length = match get_property(arguments, &Value::string("length")).data() {
        ValueData::Integer(value) => *value as usize,
        ValueData::Number(value) => *value as usize,
        _ => 0,
    };
    let _ = object;
    Ok((0..length)
        .map(|index| get_property(arguments, &Value::string(index.to_string())))
        .collect())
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
    v.visit_value_slice(frame.stack.values());
    for c in &frame.locals {
        v.visit_cell(c);
    }
    v.visit_value_slice(&frame.arguments);
    for c in &frame.upvalues {
        v.visit_cell(c);
    }
    v.visit_dynamic_env(&frame.dynamic_environment);
    for e in &frame.outer_dynamic_environments {
        v.visit_dynamic_env(e);
    }
    v.visit_value_slice(&frame.with_environments);
    for r in frame.binding_references.values() {
        r.trace(v);
    }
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
    if let Some(c) = &frame.completion {
        c.trace(v);
    }
    v.visit_opt_value(&frame.superclass);
    v.visit_opt_value(&frame.home_object);
    for val in frame.class_field_keys.borrow().iter() {
        v.visit_value(val);
    }
    v.visit_opt_value(&frame.super_base);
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

fn inherit_method_context(receiver: &Value, callee: &mut Value) {
    // `X.call.call(...)`:receiver 与 callee 可能是同一个函数 —— 先在 Ref
    // 存活期间 clone 出类上下文,再 RefMut,避免 Ref + RefMut 冲突。
    let Some((brands, keys, superclass, receiver_clone)) = receiver.as_function().map(|r| {
        (
            r.private_brands.clone(),
            r.class_field_keys.clone(),
            r.superclass.clone(),
            r.clone(),
        )
    }) else {
        return;
    };
    let Some(mut target) = callee.as_function_mut() else {
        return;
    };
    for (&class_id, &brand) in &brands {
        target.private_brands.insert(class_id, brand);
    }
    target.class_field_keys = keys;
    target.superclass = superclass;
    if target.name == "<class-static-initializer>" {
        target.home_object = Some(Box::new(Value::function(receiver_clone)));
    }
}

/// Stamp every intrinsic callable reachable from a freshly bootstrapped realm
/// with that realm's `[[Realm]]`. The traversal follows descriptor values and
/// prototypes with cycle detection; it never overwrites an existing identity,
/// so a foreign function later assigned into this realm keeps its origin.
fn stamp_realm_callables(realm: &js_runtime::realm::Realm, realm_id: js_runtime::code::RealmId) {
    let mut seen = std::collections::HashSet::new();
    for value in realm.globals.values() {
        stamp_value_callables(value, realm_id, &mut seen);
    }
    stamp_value_callables(
        &Value::object(realm.global_object.clone()),
        realm_id,
        &mut seen,
    );
}

fn stamp_value_callables(
    value: &Value,
    realm_id: js_runtime::code::RealmId,
    seen: &mut std::collections::HashSet<usize>,
) {
    let object = match value.data() {
        ValueData::Function(_, object) => {
            let object = object.clone();
            let unstamped = object.borrow().function_realm.is_none();
            if unstamped {
                object.borrow_mut().function_realm = Some(realm_id);
            }
            object
        }
        ValueData::Object(object) | ValueData::Generator(_, object) => object.clone(),
        _ => return,
    };
    let identity = object.addr();
    if !seen.insert(identity) {
        return;
    }
    let children = {
        let data = object.borrow();
        let mut children = Vec::new();
        if let Some(prototype) = data.proto.clone() {
            children.push(prototype);
        }
        for descriptor in data
            .properties
            .values()
            .chain(data.symbol_properties.values())
        {
            match descriptor {
                PropertyDescriptor::Data { value, .. } => children.push(value.clone()),
                PropertyDescriptor::Accessor { get, set, .. } => {
                    children.extend(get.iter().cloned());
                    children.extend(set.iter().cloned());
                }
            }
        }
        children
    };
    for child in children {
        stamp_value_callables(&child, realm_id, seen);
    }
}

fn func_ref<'a>(module: &'a BytecodeModule, index: usize) -> &'a BytecodeFunction {
    if index == 0 {
        &module.main
    } else {
        &module.functions[index - 1]
    }
}

fn runtime_frame(module: &BytecodeModule, frame: &CallFrame) -> RuntimeFrame {
    RuntimeFrame {
        function: func_ref(module, frame.func_index).name.clone(),
        span: frame.span,
        source: module.source.clone(),
    }
}

/// `(slot_count, param_count, span)` for a function by table id.
fn func_meta(module: &BytecodeModule, id: usize) -> (u16, u16, js_syntax::Span) {
    let f = func_ref(module, id);
    (f.locals.slot_count(), f.param_count, f.span)
}

/// Build a fresh local-cell vector for `func`, honoring per-slot
/// [`BindingKind`]:
///
/// - `Var`/synthesized slots → `Cell::mutable(undefined)` (hoisted, may be
///   read before their declarator runs).
/// - `Parameter` → `Cell::mutable(arg)`, or `mutable(undefined)` when fewer
///   arguments were supplied than the slot position.
/// - `Let` → `Cell::uninitialized(true)` (TDZ until `InitLocal`).
/// - `Const` → `Cell::uninitialized(false)` (TDZ, then immutable).
///
/// The top-level `<main>` function has no `kinds` metadata (its slots come
/// from the generic `CallFrame::for_module` path), so callers that need the
/// legacy all-mutable behavior pass an empty kinds slice.
fn build_locals(func: &BytecodeFunction, args: &[Value]) -> Vec<js_runtime::value::Cell> {
    use js_runtime::value::Cell;
    let kinds = func.locals.kinds();
    let mut locals: Vec<Cell> = (0..func.locals.slot_count())
        .map(|_| Cell::mutable(Value::undefined()))
        .collect();
    for (slot, kind) in kinds.iter().enumerate() {
        if slot >= locals.len() {
            break;
        }
        let cell = match kind {
            BindingKind::Var => Cell::mutable(Value::undefined()),
            BindingKind::Parameter => {
                let arg = args.get(slot).cloned().unwrap_or_else(Value::undefined);
                Cell::mutable(arg)
            }
            BindingKind::Let => Cell::uninitialized(true),
            BindingKind::Const => Cell::uninitialized(false),
            BindingKind::FunctionName => Cell::uninitialized_immutable(false),
        };
        locals[slot] = cell;
    }
    locals
}

/// Initialize the immutable name Environment Record of a named function
/// expression before FunctionDeclarationInstantiation evaluates any parameter
/// initializers. Bound calls still expose the original target through the
/// inner name, not the bound exotic wrapper used at the call site.
fn initialize_function_name_binding(
    func: &BytecodeFunction,
    callee: &Value,
    locals: &[js_runtime::value::Cell],
) -> Result<(), InterpError> {
    let Some(slot) = func.function_name_slot else {
        return Ok(());
    };
    let mut target = callee.clone();
    while let Some(bound_target) = target
        .as_function()
        .and_then(|function| function.bound_target.clone().map(|b| *b))
    {
        target = bound_target;
    }
    let cell = locals.get(slot as usize).ok_or_else(|| {
        InterpError::Internal(format!("function-name slot {slot} is out of range"))
    })?;
    cell.initialize(target).map_err(binding_error_value)
}

// ---- value semantics (milestone subset) ----------------------------------

/// The ToPrimitive hint (ECMA-262 §7.1.1): drives OrdinaryToPrimitive's method
/// trial order and the argument passed to `@@toPrimitive`. `Default` only
/// arises for `==` and `+` (where Date overrides it to behave as String).
#[derive(Copy, Clone, Eq, PartialEq)]
pub(crate) enum ToPrimitiveHint {
    Number,
    String,
    Default,
}

impl ToPrimitiveHint {
    fn as_str(self) -> &'static str {
        match self {
            ToPrimitiveHint::Number => "number",
            ToPrimitiveHint::String => "string",
            ToPrimitiveHint::Default => "default",
        }
    }
    /// OrdinaryToPrimitive method trial order (§7.1.1.1 Table 1).
    fn methods(self) -> [&'static str; 2] {
        match self {
            ToPrimitiveHint::String => ["toString", "valueOf"],
            ToPrimitiveHint::Number | ToPrimitiveHint::Default => ["valueOf", "toString"],
        }
    }
}

/// A non-primitive value (object/function/generator) — one ToPrimitive must
/// actually convert via user code.
fn is_object_like(v: &ValueData) -> bool {
    matches!(
        v,
        ValueData::Object(_) | ValueData::Function(..) | ValueData::Generator(_, _)
    )
}

/// ECMA-262 §7.1.4 ToNumber restricted to a PRIMITIVE value (the caller has
/// already run ToPrimitive). Symbol/BigInt → TypeError (BigInt-to-Number is
/// forbidden; Symbol-to-Number throws). String parses via `parse_str_to_number`.
pub(crate) fn to_number_of_primitive(prim: &Value) -> Result<Value, InterpError> {
    Ok(match prim.data() {
        ValueData::Integer(_) | ValueData::Number(_) => prim.clone(),
        ValueData::Boolean(b) => Value::integer(if *b { 1 } else { 0 }),
        ValueData::Null => Value::integer(0),
        ValueData::Undefined => Value::number(f64::NAN),
        ValueData::String(_) => parse_str_to_number(prim),
        ValueData::Symbol(_) => {
            return Err(InterpError::Throw(type_error(
                "cannot convert a Symbol to a number",
            )))
        }
        ValueData::BigInt(_) => {
            return Err(InterpError::Throw(type_error(
                "cannot convert a BigInt to a number",
            )))
        }
        // Unreachable: ToPrimitive always yields a primitive before this runs.
        _ => Value::number(f64::NAN),
    })
}

/// ECMA-262 §7.1.12 ToString restricted to a PRIMITIVE value. Symbol →
/// TypeError (the reachable gate); other primitives use the pure `to_string`.
pub(crate) fn to_string_of_primitive(prim: &Value) -> Result<String, InterpError> {
    match prim.data() {
        ValueData::Symbol(_) => Err(InterpError::Throw(type_error(
            "cannot convert a Symbol to a string",
        ))),
        _ => Ok(to_string(prim)),
    }
}

fn to_js_string_of_primitive(
    primitive: &Value,
) -> Result<js_runtime::value::JsString, InterpError> {
    match primitive.data() {
        ValueData::String(value) => Ok(value.clone()),
        _ => to_string_of_primitive(primitive).map(js_runtime::value::JsString::from),
    }
}

/// Shared String→Number parse (ECMA-262 §7.1.4.1 StringToNumber): trim; `""`→0;
/// optional sign; `Infinity`/`±Infinity`; HexInteger (`0x`), OctalInteger (`0o`),
/// BinaryInteger (`0b`); else StrDecimalLiteral (`f64::parse`). A radix literal
/// is accumulated into an `f64` digit-by-digit so it has no integer-width cap
/// (huge values lose precision to the nearest double, matching `ToNumber` on a
/// Number type). Favouring an Integer result when integral keeps the `Integer`
/// fast-path. Used by ToNumber AND the `Number()` builtin so the two never
/// diverge.
pub(crate) fn parse_str_to_number(v: &Value) -> Value {
    let ValueData::String(s) = v.data() else {
        return Value::number(f64::NAN);
    };
    // StringToNumber trims §11.2 `StrWhiteSpace` (WhiteSpace ∪
    // LineTerminator). Rust's `str::trim` both over-accepts (it admits U+0085,
    // which is NOT an ECMAScript whitespace char → `Number("\u{0085}")` must be
    // NaN) and under-accepts (it leaves U+FEFF / BOM, which IS one). The shared
    // precise predicate matches the lexer exactly. An empty result is `+0`.
    let t = s.trim_matches(js_runtime::value::is_str_white_space);
    if t.is_empty() {
        return Value::integer(0);
    }
    // StringToNumber's `StringNumericLiteral` carries NO leading sign outside
    // `StrDecimalLiteral`, so the sign belongs only to the decimal/Infinity
    // forms — `"-0x10"` is NaN. The radix prefixes therefore match only a bare
    // (sign-less) body; a signed body ("-0x10", "+Infinity") falls through to
    // `f64` parsing, which rejects the radix form as NaN and accepts signed
    // Infinity/decimal literals directly.
    let n = if let Some(digits) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        match parse_radix_digits(digits, 16) {
            Some(n) => n,
            None => return Value::number(f64::NAN),
        }
    } else if let Some(digits) = t.strip_prefix("0o").or_else(|| t.strip_prefix("0O")) {
        match parse_radix_digits(digits, 8) {
            Some(n) => n,
            None => return Value::number(f64::NAN),
        }
    } else if let Some(digits) = t.strip_prefix("0b").or_else(|| t.strip_prefix("0B")) {
        match parse_radix_digits(digits, 2) {
            Some(n) => n,
            None => return Value::number(f64::NAN),
        }
    } else {
        // Rust accepts case-insensitive `inf` / `infinity`; ECMAScript's
        // StringNumericLiteral admits only the exact `Infinity` spelling
        // (optionally preceded by `+` or `-`).
        let unsigned = t
            .strip_prefix('+')
            .or_else(|| t.strip_prefix('-'))
            .unwrap_or(t);
        if unsigned.eq_ignore_ascii_case("infinity") && unsigned != "Infinity"
            || unsigned.eq_ignore_ascii_case("inf")
        {
            return Value::number(f64::NAN);
        }
        match t.parse::<f64>() {
            Ok(n) => n,
            Err(_) => return Value::number(f64::NAN),
        }
    };
    if n.fract() == 0.0 && n.is_finite() && n.abs() < i32::MAX as f64 {
        Value::integer(n as i32)
    } else {
        Value::number(n)
    }
}

/// Accumulate `digits` (in the given `radix`) into an `f64` with no integer cap;
/// returns `None` on any digit outside the radix or an empty body (the literal
/// grammar requires at least one digit after the prefix).
fn parse_radix_digits(digits: &str, radix: u32) -> Option<f64> {
    if digits.is_empty() {
        return None;
    }
    let radix_f = radix as f64;
    let mut acc = 0.0_f64;
    for c in digits.chars() {
        let d = c.to_digit(radix)?;
        acc = acc * radix_f + d as f64;
    }
    Some(acc)
}

fn as_f64(v: &ValueData) -> Option<f64> {
    match v {
        ValueData::Number(n) => Some(*n),
        ValueData::Integer(i) => Some(*i as f64),
        ValueData::Boolean(b) => Some(if *b { 1.0 } else { 0.0 }),
        ValueData::Null => Some(0.0),
        ValueData::Undefined => Some(f64::NAN),
        _ => None,
    }
}

fn num_value(v: Value) -> Value {
    match v.data().clone() {
        ValueData::Integer(i) => Value::integer(i),
        ValueData::Number(n) => Value::number(n),
        other => match as_f64(&other) {
            Some(n) if n.fract() == 0.0 && n.is_finite() && n.abs() < i32::MAX as f64 => {
                Value::integer(n as i32)
            }
            Some(n) => Value::number(n),
            None => Value::number(f64::NAN),
        },
    }
}

/// Numeric `+` leaf: operates on already-coerced Number/Integer inputs (the
/// string-vs-numeric decision is made in `op_add`, which calls this only on the
/// numeric branch). Integer fast-path, else f64 add.
fn numeric_add(a: Value, b: Value) -> Value {
    if let (Some(x), Some(y)) = (as_int(&a), as_int(&b)) {
        if let Some(z) = x.checked_add(y) {
            return Value::integer(z);
        }
    }
    Value::number(num_f64(&a) + num_f64(&b))
}

fn numeric_sub(a: Value, b: Value) -> Value {
    if let (Some(x), Some(y)) = (as_int(&a), as_int(&b)) {
        if let Some(z) = x.checked_sub(y) {
            return Value::integer(z);
        }
    }
    Value::number(num_f64(&a) - num_f64(&b))
}

fn numeric_mul(a: Value, b: Value) -> Value {
    if let (Some(x), Some(y)) = (as_int(&a), as_int(&b)) {
        if let Some(z) = x.checked_mul(y) {
            return Value::integer(z);
        }
    }
    Value::number(num_f64(&a) * num_f64(&b))
}

fn numeric_div(a: Value, b: Value) -> Value {
    Value::number(num_f64(&a) / num_f64(&b))
}

fn numeric_rem(a: Value, b: Value) -> Value {
    Value::number(num_f64(&a) % num_f64(&b))
}

fn numeric_pow(a: Value, b: Value) -> Value {
    let base = num_f64(&a);
    let exponent = num_f64(&b);
    if base.abs() == 1.0 && exponent.is_infinite() {
        Value::number(f64::NAN)
    } else {
        Value::number(base.powf(exponent))
    }
}

fn as_int(v: &Value) -> Option<i32> {
    match v.data() {
        ValueData::Integer(i) => Some(*i),
        ValueData::Number(n)
            if n.fract() == 0.0
                && n.is_finite()
                && !(*n == 0.0 && n.is_sign_negative())
                && *n >= i32::MIN as f64
                && *n <= i32::MAX as f64 =>
        {
            Some(*n as i32)
        }
        _ => None,
    }
}

fn num_f64(v: &Value) -> f64 {
    as_f64(v.data()).unwrap_or(f64::NAN)
}

fn bitand(a: Value, b: Value) -> Value {
    Value::integer(to_int32(&a) & to_int32(&b))
}
fn bitor(a: Value, b: Value) -> Value {
    Value::integer(to_int32(&a) | to_int32(&b))
}
fn bitxor(a: Value, b: Value) -> Value {
    Value::integer(to_int32(&a) ^ to_int32(&b))
}
fn shl(a: Value, b: Value) -> Value {
    Value::integer(to_int32(&a).wrapping_shl((to_uint32(&b) & 31) as u32))
}
fn shr(a: Value, b: Value) -> Value {
    Value::integer(to_int32(&a).wrapping_shr((to_uint32(&b) & 31) as u32))
}
fn ushr(a: Value, b: Value) -> Value {
    let result = to_uint32(&a).wrapping_shr(to_uint32(&b) & 31);
    if result <= i32::MAX as u32 {
        Value::integer(result as i32)
    } else {
        Value::number(result as f64)
    }
}

fn to_int32(v: &Value) -> i32 {
    let value = to_uint32(v);
    if value >= 0x8000_0000 {
        (value as i64 - 0x1_0000_0000) as i32
    } else {
        value as i32
    }
}
fn to_uint32(v: &Value) -> u32 {
    let number = num_f64(v);
    if !number.is_finite() || number == 0.0 {
        return 0;
    }
    // ECMA-262 ToUint32 truncates toward zero, then reduces modulo 2^32.
    number.trunc().rem_euclid(4_294_967_296.0) as u32
}

fn neg(a: Value) -> Value {
    match a.data() {
        // Unary minus of +0 is the observably distinct Number -0. The Integer
        // representation cannot encode its sign, so leave the fast path for
        // every other exactly-negatable i32 only.
        ValueData::Integer(0) => Value::number(-0.0),
        ValueData::Integer(i) => i
            .checked_neg()
            .map(Value::integer)
            .unwrap_or_else(|| Value::number(-(*i as f64))),
        _ => Value::number(-num_f64(&a)),
    }
}
fn pos(a: Value) -> Value {
    num_value(a)
}
fn bitnot(a: Value) -> Value {
    Value::integer(!to_int32(&a))
}
fn typeof_(a: Value) -> Value {
    let s = match a.data() {
        ValueData::Undefined => "undefined",
        ValueData::Null => "object",
        ValueData::Boolean(_) => "boolean",
        ValueData::Number(_) | ValueData::Integer(_) => "number",
        ValueData::String(_) => "string",
        ValueData::Function(..) => "function",
        ValueData::Symbol(_) => "symbol",
        ValueData::BigInt(_) => "bigint",
        ValueData::Object(_) => "object",
        ValueData::Generator(_, _) => "object",
    };
    Value::string(s)
}

pub(crate) fn eq_strict(a: Value, b: Value) -> bool {
    use ValueData::*;
    match (a.data(), b.data()) {
        (Integer(x), Integer(y)) => x == y,
        (Integer(x), Number(y)) => (*x as f64) == *y,
        (Number(x), Integer(y)) => *x == (*y as f64),
        (Number(x), Number(y)) => x == y,
        (String(x), String(y)) => x == y,
        (Boolean(x), Boolean(y)) => x == y,
        (Null, Null) | (Undefined, Undefined) => true,
        (Object(x), Object(y)) => Gc::ptr_eq(x, y),
        (Function(_, xo), Function(_, yo)) => Gc::ptr_eq(xo, yo),
        (Generator(x, _), Generator(y, _)) => Gc::ptr_eq(x, y),
        (Symbol(x), Symbol(y)) => x.id == y.id,
        (BigInt(x), BigInt(y)) => x == y,
        (Symbol(_), _) | (_, Symbol(_)) => false,
        _ => false,
    }
}

/// Direction for `op_compare` (Lt/Le/Gt/Ge). One body owns the both-String +
/// NaN semantics for all four relational operators.
#[derive(Copy, Clone)]
enum OrdDir {
    Lt,
    Le,
    Gt,
    Ge,
}

/// The ECMAScript "Type" of a value for the abstract equality/relational
/// algorithms (Integer and Number collapse to Number).
#[derive(Copy, Clone, Eq, PartialEq)]
enum TypeTag {
    Undefined,
    Null,
    Boolean,
    Number,
    String,
    Symbol,
    BigInt,
    Object,
}

fn type_tag(v: &ValueData) -> TypeTag {
    use ValueData::*;
    match v {
        Undefined => TypeTag::Undefined,
        Null => TypeTag::Null,
        Boolean(_) => TypeTag::Boolean,
        Integer(_) | Number(_) => TypeTag::Number,
        String(_) => TypeTag::String,
        Symbol(_) => TypeTag::Symbol,
        BigInt(_) => TypeTag::BigInt,
        Object(_) | Function(..) | Generator(_, _) => TypeTag::Object,
    }
}

/// Whether a TypeTag is a "primitive other than null/undefined/boolean/object"
/// — the set an object operand of `==` is converted against.
fn is_primitive_tag(t: TypeTag) -> bool {
    matches!(
        t,
        TypeTag::Number | TypeTag::String | TypeTag::Symbol | TypeTag::BigInt
    )
}

/// Which numeric binary operator an opcode selects. Drives both the pure
/// Number/Integer leaf and the matching BigInt method, so `op_numeric_binary`
/// handles both numeric types in one dispatch.
#[derive(Copy, Clone)]
enum NumericBinOp {
    Sub,
    Mul,
    Div,
    Mod,
    Exp,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    Ushr,
}

impl NumericBinOp {
    /// The pure Number/Integer leaf (caller has already ensured neither operand
    /// is a BigInt).
    fn leaf(self) -> fn(Value, Value) -> Value {
        use NumericBinOp::*;
        match self {
            Sub => numeric_sub,
            Mul => numeric_mul,
            Div => numeric_div,
            Mod => numeric_rem,
            Exp => numeric_pow,
            BitAnd => bitand,
            BitOr => bitor,
            BitXor => bitxor,
            Shl => shl,
            Shr => shr,
            Ushr => ushr,
        }
    }
}

/// Which unary numeric operator (Neg/Pos/BitNot). `op_numeric_unary` uses the
/// pure Number/Integer leaf for non-BigInt operands and the matching BigInt
/// method (Pos → TypeError) otherwise.
#[derive(Copy, Clone)]
enum UnaryOp {
    Neg,
    Pos,
    BitNot,
}

impl UnaryOp {
    fn leaf(self) -> fn(Value) -> Value {
        use UnaryOp::*;
        match self {
            Neg => neg,
            Pos => pos,
            BitNot => bitnot,
        }
    }
}

/// Apply a binary op to two BigInts, raising the spec error for the
/// out-of-range cases: division by zero → RangeError, `>>>` → TypeError.
fn bigint_binop(op: NumericBinOp, x: &JsBigInt, y: &JsBigInt) -> Result<Value, InterpError> {
    use NumericBinOp::*;
    let result = match op {
        Sub => x.sub(y),
        Mul => x.mul(y),
        Exp => x
            .pow(y)
            .ok_or_else(|| InterpError::Throw(range_error("exponent must be non-negative")))?,
        BitAnd => x.bit_and(y),
        BitOr => x.bit_or(y),
        BitXor => x.bit_xor(y),
        Shl => x
            .shl(y)
            .ok_or_else(|| InterpError::Throw(range_error("shift amount out of range")))?,
        Shr => x
            .shr(y)
            .ok_or_else(|| InterpError::Throw(range_error("shift amount out of range")))?,
        Ushr => {
            return Err(InterpError::Throw(type_error(
                "BigInts have no unsigned right shift; use '>>' instead",
            )))
        }
        Div => x
            .div_rem(y)
            .map(|(q, _)| q)
            .ok_or_else(|| InterpError::Throw(range_error("division by zero")))?,
        Mod => x
            .div_rem(y)
            .map(|(_, r)| r)
            .ok_or_else(|| InterpError::Throw(range_error("division by zero")))?,
    };
    Ok(Value::bigint(result))
}

/// `bigint == y` where `y` is an f64 Number. The Number is reduced to its
/// EXACT integer value (mantissa × 2^exponent) and compared against the BigInt,
/// so `2n**53n + 1n == 2**53` is correctly `false` (no f64 rounding). NaN /
/// ±Infinity / non-integer Numbers are never equal to a BigInt.
fn bigint_eq_number(bigint_value: &Value, y: f64) -> bool {
    let ValueData::BigInt(b) = bigint_value.data() else {
        return false;
    };
    if y.is_nan() || y.is_infinite() || y.fract() != 0.0 {
        return false;
    }
    if y == 0.0 {
        return b.is_zero();
    }
    b == &integer_f64_to_bigint(y)
}

/// Reduce a finite, integer-valued f64 to its EXACT BigInt value by decomposing
/// it into `mantissa * 2^exponent` (the IEEE-754 fields). The exponent shift is
/// bounded by the f64 range, so this never overflows — EXCEPT `±0`, whose
/// all-zero bit pattern has `exp_raw = -1023` (so `1 << -e` would be `1 <<
/// 1075`); reduce zero directly.
pub(crate) fn integer_f64_to_bigint(y: f64) -> JsBigInt {
    if y == 0.0 {
        return JsBigInt::zero();
    }
    let neg = y.is_sign_negative();
    let bits = y.to_bits();
    let exp_raw = ((bits >> 52) & 0x7ff) as i32 - 1023;
    let mant = (bits & 0xffff_ffff_fffff) as i64 | (1i64 << 52); // value = mant * 2^(exp_raw - 52)
    let e = exp_raw - 52;
    let m = JsBigInt::from_i64(mant);
    let val = if e >= 0 {
        m.shl(&JsBigInt(e.to_string())).unwrap_or(m)
    } else {
        // |self| divisible by 2^-e for an integer-valued f64, so the quotient is exact.
        let divisor = JsBigInt::from_i64(1i64 << -e);
        m.div_rem(&divisor).map(|(q, _)| q).unwrap_or(m)
    };
    if neg {
        val.negated()
    } else {
        val
    }
}

/// Map a lexicographic `Ordering` to a relational boolean per `OrdDir`.
fn ord_apply(o: std::cmp::Ordering, dir: OrdDir) -> bool {
    use std::cmp::Ordering::*;
    match dir {
        OrdDir::Lt => o == Less,
        OrdDir::Le => o != Greater,
        OrdDir::Gt => o == Greater,
        OrdDir::Ge => o != Less,
    }
}

/// ECMAScript String ordering compares UTF-16 code units, not UTF-8 bytes or
/// Unicode scalar values.
fn js_string_cmp(left: &JsString, right: &JsString) -> std::cmp::Ordering {
    left.code_units().cmp(right.code_units())
}

/// Map an f64 comparison to a relational boolean per `OrdDir` (NaN makes all
/// four return false — exactly the spec's `undefined` outcome).
fn ord_apply_f64(x: f64, y: f64, dir: OrdDir) -> bool {
    match dir {
        OrdDir::Lt => x < y,
        OrdDir::Le => x <= y,
        OrdDir::Gt => x > y,
        OrdDir::Ge => x >= y,
    }
}

/// A post-`ToPrimitive` operand reduced to its relational-comparison value.
/// `Incomparable` is the spec's `undefined` outcome (a `StringToBigInt` parse
/// failure): it makes every direction of the comparison `false`.
enum CmpNum {
    Big(JsBigInt),
    Num(f64),
    Incomparable,
}

/// Coerce a (already-`ToPrimitive`) operand to its `CmpNum`. In `big_mode` a
/// String parses via `StringToBigInt` (`JsBigInt::parse`); a failed parse yields
/// `Incomparable`. Without a BigInt in play, Strings and Booleans coerce via
/// ToNumber; a Symbol throws (it is never a valid numeric operand).
fn cmp_num(v: &Value, big_mode: bool) -> Result<CmpNum, InterpError> {
    Ok(match v.data() {
        ValueData::BigInt(b) => CmpNum::Big(b.clone()),
        ValueData::Number(n) => CmpNum::Num(*n),
        ValueData::Integer(i) => CmpNum::Num(*i as f64),
        ValueData::String(s) => {
            if big_mode {
                match JsBigInt::parse(s.as_str()) {
                    Some(b) => CmpNum::Big(b),
                    None => CmpNum::Incomparable,
                }
            } else {
                CmpNum::Num(num_f64(&parse_str_to_number(v)))
            }
        }
        ValueData::Boolean(b) => CmpNum::Num(if *b { 1.0 } else { 0.0 }),
        ValueData::Null => CmpNum::Num(0.0),
        ValueData::Undefined => CmpNum::Num(f64::NAN),
        ValueData::Symbol(_) => {
            return Err(InterpError::Throw(type_error(
                "cannot convert a Symbol to a number",
            )))
        }
        _ => CmpNum::Num(f64::NAN),
    })
}

/// Reduce a relational comparison of two `CmpNum`s to the operator's boolean.
/// `Incomparable`/`NaN` → false (the spec `undefined`) for all four directions;
/// BigInt-vs-Number compares by exact mathematical value (ℝ) via
/// `cmp_big_number`.
fn ord_cmp(x: &CmpNum, y: &CmpNum, dir: OrdDir) -> bool {
    match (x, y) {
        (CmpNum::Incomparable, _) | (_, CmpNum::Incomparable) => false,
        (CmpNum::Big(a), CmpNum::Big(b)) => ord_apply(a.cmp_signed(b), dir),
        (CmpNum::Num(a), CmpNum::Num(b)) => ord_apply_f64(*a, *b, dir),
        (CmpNum::Big(a), CmpNum::Num(b)) => ord_apply_opt(cmp_big_number(a, *b), dir),
        (CmpNum::Num(a), CmpNum::Big(b)) => {
            ord_apply_opt(cmp_big_number(b, *a).map(|o| o.reverse()), dir)
        }
    }
}

/// Apply an `Option<Ordering>` (None = `undefined`, → false for every dir).
fn ord_apply_opt(o: Option<std::cmp::Ordering>, dir: OrdDir) -> bool {
    match o {
        Some(ord) => ord_apply(ord, dir),
        None => false,
    }
}

/// Compare a BigInt against a Number by exact mathematical value (ℝ), the
/// §13.10.1 mixed-type outcome. `NaN` → None (`undefined`). A finite integer
/// Number reduces to its exact BigInt for a precise comparison (so
/// `2n**53n+1n < 2**53` is false); a non-integer Number compares as f64 (a
/// BigInt reduced to f64 — lossy only past 2^53, where a non-integer Number
/// cannot land). ±∞ compare against the BigInt's sign as expected.
fn cmp_big_number(b: &JsBigInt, n: f64) -> Option<std::cmp::Ordering> {
    if n.is_nan() {
        None
    } else if n.is_infinite() {
        Some(if n > 0.0 {
            std::cmp::Ordering::Less
        } else {
            std::cmp::Ordering::Greater
        })
    } else if n.fract() == 0.0 {
        Some(b.cmp_signed(&integer_f64_to_bigint(n)))
    } else {
        b.to_f64().partial_cmp(&n)
    }
}

fn is_truthy(v: &Value) -> bool {
    v.to_boolean()
}

fn is_falsy(v: &Value) -> bool {
    !v.to_boolean()
}

pub(crate) fn to_string(v: &Value) -> String {
    match v.data() {
        ValueData::Undefined => "undefined".to_string(),
        ValueData::Null => "null".to_string(),
        ValueData::Boolean(b) => b.to_string(),
        ValueData::Integer(i) => i.to_string(),
        ValueData::Number(n) => format_number(*n),
        ValueData::String(s) => s.as_str().to_string(),
        ValueData::Symbol(symbol) => format!(
            "Symbol({})",
            symbol.description.as_deref().unwrap_or_default()
        ),
        ValueData::BigInt(b) => b.0.clone(),
        ValueData::Generator(g, _) => {
            let tag = if g.borrow().is_async {
                "AsyncGenerator"
            } else {
                "Generator"
            };
            format!("[object {tag}]")
        }
        ValueData::Object(o) => {
            let b = o.borrow();
            if b.is_exotic_array {
                // Array.prototype.toString === join(",") of elements.
                let len = b
                    .properties
                    .get("length")
                    .and_then(|d| match d {
                        js_runtime::object::PropertyDescriptor::Data { value, .. } => {
                            match value.data() {
                                ValueData::Integer(i) => Some(*i as usize),
                                ValueData::Number(n) => Some(*n as usize),
                                _ => None,
                            }
                        }
                        _ => None,
                    })
                    .unwrap_or(0);
                let parts: Vec<String> = (0..len)
                    .map(|i| {
                        let e = b
                            .properties
                            .get(&i.to_string())
                            .and_then(|d| match d {
                                js_runtime::object::PropertyDescriptor::Data { value, .. } => {
                                    Some(value.clone())
                                }
                                _ => None,
                            })
                            .unwrap_or_else(Value::undefined);
                        if e.is_null() || e.is_undefined() {
                            String::new()
                        } else {
                            to_string(&e)
                        }
                    })
                    .collect();
                drop(b);
                parts.join(",")
            } else {
                // Standard errors carry their type in the non-reflectable
                // class brand; `name` and the default empty `message` live on
                // their prototype. Only an explicit message is an own
                // property. Legacy/user error-like objects retain the own
                // `name` + `message` fallback below.
                if b.class.ends_with("Error") {
                    let name = b.class.to_string();
                    let message =
                        b.properties
                            .get("message")
                            .and_then(|descriptor| match descriptor {
                                js_runtime::object::PropertyDescriptor::Data { value, .. } => {
                                    Some(to_string(value))
                                }
                                _ => None,
                            });
                    drop(b);
                    return match message {
                        Some(message) if !message.is_empty() => format!("{name}: {message}"),
                        _ => name,
                    };
                }
                let (name_v, msg_v) = {
                    let nv = b.properties.get("name").and_then(|d| match d {
                        js_runtime::object::PropertyDescriptor::Data { value, .. } => {
                            Some(value.clone())
                        }
                        _ => None,
                    });
                    let mv = b.properties.get("message").and_then(|d| match d {
                        js_runtime::object::PropertyDescriptor::Data { value, .. } => {
                            Some(value.clone())
                        }
                        _ => None,
                    });
                    (nv, mv)
                };
                drop(b);
                match (name_v, msg_v) {
                    (Some(nv), Some(mv)) => {
                        let n = to_string(&nv);
                        let m = to_string(&mv);
                        if n.ends_with("Error") {
                            if m.is_empty() {
                                n
                            } else {
                                format!("{}: {}", n, m)
                            }
                        } else {
                            "[object Object]".to_string()
                        }
                    }
                    _ => "[object Object]".to_string(),
                }
            }
        }
        _ => "[object Object]".to_string(),
    }
}

pub(crate) fn format_number(n: f64) -> String {
    if n.is_nan() {
        "NaN".to_string()
    } else if n == f64::INFINITY {
        "Infinity".to_string()
    } else if n == f64::NEG_INFINITY {
        "-Infinity".to_string()
    } else if n != 0.0 && (n.abs() < 1e-6 || n.abs() >= 1e21) {
        let scientific = format!("{n:e}");
        if let Some((mantissa, exponent)) = scientific.split_once('e') {
            let exponent = exponent.parse::<i32>().unwrap_or(0);
            format!("{mantissa}e{exponent:+}")
        } else {
            scientific
        }
    } else if n.fract() == 0.0 && n.abs() < 1e21 {
        // Whole numbers below 1e21: the full decimal expansion. Casting to
        // `i64` saturates for `i64::MAX < n < 1e21` (so `String(1e20)` wrongly
        // became `9223372036854775807`); Rust's f64 `Display` prints the
        // shortest round-trip decimal for this range instead. `ToString(-0)`
        // is `"0"`, not `"-0"`.
        if n == 0.0 {
            "0".to_string()
        } else {
            format!("{}", n)
        }
    } else {
        format!("{}", n)
    }
}

/// Convert a property-key value to its canonical string name.
pub(crate) fn prop_name(key: &Value) -> String {
    match key.data() {
        ValueData::String(s) => s.as_str().to_string(),
        ValueData::Integer(i) => i.to_string(),
        ValueData::Number(n) => format_number(*n),
        ValueData::Boolean(b) => b.to_string(),
        ValueData::Null => "null".to_string(),
        ValueData::Undefined => "undefined".to_string(),
        _ => to_string(key),
    }
}

/// Parse `name` as an ECMA-262 array index (6.1.7.1 / 9.4.2): a string that is
/// the canonical `ToString(ToUint32(P))` form AND not `2^32-1`. "00", "01",
/// "1.0", "+1", "-1", "1e0" and friends all fail (their canonical form differs),
/// so `arguments["00"]` is an ordinary property, never a mapped index.
pub(crate) fn array_index(name: &str) -> Option<usize> {
    let index = name.parse::<u32>().ok()?;
    if index == u32::MAX {
        return None;
    }
    if index.to_string() != name {
        return None;
    }
    Some(index as usize)
}

/// Result of interpreting a string property key on an integer-indexed exotic
/// object. Canonical numeric strings never fall through to ordinary property
/// lookup, even when they do not denote a valid element.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TypedArrayIndex {
    Ordinary,
    Invalid,
    Valid(usize),
}

/// ECMA-262 CanonicalNumericIndexString, followed by IsValidIntegerIndex for
/// the supplied TypedArray view. `-0` is canonical but never a valid index.
pub(crate) fn typed_array_index(
    view: &js_runtime::object::TypedArrayData,
    name: &str,
) -> TypedArrayIndex {
    let number = if name == "-0" {
        -0.0
    } else {
        let Ok(number) = name.parse::<f64>() else {
            return TypedArrayIndex::Ordinary;
        };
        if prop_name(&Value::number(number)) != name {
            return TypedArrayIndex::Ordinary;
        }
        number
    };
    if !number.is_finite()
        || number.fract() != 0.0
        || number < 0.0
        || (number == 0.0 && number.is_sign_negative())
        || number > usize::MAX as f64
    {
        return TypedArrayIndex::Invalid;
    }
    let index = number as usize;
    if index as f64 != number || index >= view.current_length().unwrap_or(0) {
        TypedArrayIndex::Invalid
    } else {
        TypedArrayIndex::Valid(index)
    }
}

/// `obj[key]` / `obj.key`. Walks the prototype chain; returns `undefined` for
/// missing properties (no throw in the milestone subset). Strings expose
/// `.length` and integer indexing.
pub(crate) fn get_property(obj: &Value, key: &Value) -> Value {
    get_property_checked(obj, key).unwrap_or_else(|_| Value::undefined())
}

fn get_property_checked(
    obj: &Value,
    key: &Value,
) -> Result<Value, js_runtime::value::BindingError> {
    if let ValueData::Symbol(symbol) = key.data() {
        let Some(handle) = obj_as_object(obj) else {
            return Ok(Value::undefined());
        };
        let mut current = Some(handle.clone());
        while let Some(object) = current {
            let data = object.borrow();
            if let Some(PropertyDescriptor::Data { value, .. }) =
                data.symbol_properties.get(&symbol.id)
            {
                return Ok(value.clone());
            }
            current = data.proto.as_ref().and_then(obj_as_object).cloned();
        }
        return Ok(Value::undefined());
    }
    let name = prop_name(key);
    Ok(get_property_string_checked(obj, &name)?.unwrap_or_else(Value::undefined))
}

/// String-keyed [[Get]] without allocating a temporary UTF-16 `Value` or an
/// owned property name. Bytecode name operands already live in the constant
/// pool, so global lookup can borrow their `&str` for the entire operation.
/// `None` distinguishes a missing property from a present property whose value
/// is `undefined`.
fn get_property_string_checked(
    obj: &Value,
    name: &str,
) -> Result<Option<Value>, js_runtime::value::BindingError> {
    if let Some(value) = crate::builtins::native_static_value(obj, name) {
        return Ok(Some(value));
    }
    // Known builtin instance methods on arrays/strings resolve to native fns.
    if let Some(bid) = crate::builtins::builtin_method_id(obj, name) {
        let mut f = JsFunction::new(name.to_owned(), 0, 1);
        f.native = Some(bid);
        return Ok(Some(Value::function(f)));
    }
    // Primitive string: `.length` and index access.
    if let ValueData::String(s) = obj.data() {
        if name == "length" {
            return Ok(Some(Value::integer(s.len() as i32)));
        }
        if let Ok(i) = name.parse::<usize>() {
            if let Some(code_unit) = s.code_units().get(i) {
                return Ok(Some(Value::string(JsString::from_code_units(vec![
                    *code_unit,
                ]))));
            }
        }
        return Ok(None);
    }
    // Objects (incl. arrays): dictionary lookup + proto chain.
    let Some(handle) = obj_as_object(obj) else {
        return Ok(None);
    };
    if let Some(view) = handle.borrow().typed_array.clone() {
        match typed_array_index(&view, &name) {
            TypedArrayIndex::Valid(index) => {
                return Ok(Some(view.get(index).unwrap_or_else(Value::undefined)));
            }
            TypedArrayIndex::Invalid => return Ok(None),
            TypedArrayIndex::Ordinary => {}
        }
    }
    // Arguments Exotic Object: a live mapped numeric index delegates to the
    // shared parameter cell (two-way binding with the formal parameter). Only
    // canonical array indices map; "00"/"01"/"1.0" are ordinary properties.
    // `length`/`callee`/`caller` are REAL own properties installed at call
    // entry, so they fall through to the ordinary walk below.
    if let Some(args) = handle.borrow().arguments.clone() {
        if let Some(index) = array_index(&name) {
            if args.mapped
                && index < args.parameter_cells.len()
                && !args.deleted.get(index).copied().unwrap_or(true)
            {
                if let Some(cell) = &args.parameter_cells[index] {
                    return Ok(Some(cell.get().unwrap_or_else(|_| Value::undefined())));
                }
            }
        }
    }
    let mut cur = Some(handle.clone());
    while let Some(h) = cur {
        let b = h.borrow();
        if let Some(namespace) = &b.module_namespace {
            return match namespace.get(name) {
                Some(cell) => cell.get().map(Some),
                None => Ok(None),
            };
        }
        if let Some(desc) = b.properties.get(name) {
            return Ok(Some(match desc {
                js_runtime::object::PropertyDescriptor::Data { value, .. } => value.clone(),
                js_runtime::object::PropertyDescriptor::Accessor { get, .. } => {
                    // Accessors aren't invoked in the milestone subset.
                    get.clone().unwrap_or_else(Value::undefined)
                }
            }));
        }
        cur = b.proto.as_ref().and_then(|v| obj_as_object(v)).cloned();
    }
    Ok(None)
}

fn is_object_value(value: &Value) -> bool {
    matches!(
        value.data(),
        ValueData::Object(_) | ValueData::Function(..) | ValueData::Generator(_, _)
    )
}

/// ECMAScript `HasProperty`: own lookup followed by the prototype chain.
pub(crate) fn has_property(obj: &Value, key: &Value) -> bool {
    if let ValueData::Symbol(symbol) = key.data() {
        let Some(handle) = obj_as_object(obj) else {
            return false;
        };
        let mut current = Some(handle.clone());
        while let Some(object) = current {
            let data = object.borrow();
            if data.symbol_properties.contains_key(&symbol.id) {
                return true;
            }
            current = data.proto.as_ref().and_then(obj_as_object).cloned();
        }
        return false;
    }
    let name = prop_name(key);
    if crate::builtins::builtin_method_id(obj, &name).is_some() {
        return true;
    }
    let Some(handle) = obj_as_object(obj) else {
        return false;
    };
    // Arguments Exotic Object: an index exists only when an argument was
    // supplied — an arbitrary numeric index must NOT be reported present
    // (ECMA-262 HasProperty → [[GetOwnProperty]] → the installed data-property
    // snapshot). `length`/`callee`/`caller` are real own properties and resolve
    // through the ordinary own/proto walk below.
    let mut current = Some(handle.clone());
    while let Some(object) = current {
        let data = object.borrow();
        if let Some(view) = &data.typed_array {
            match typed_array_index(view, &name) {
                TypedArrayIndex::Valid(_) => return true,
                TypedArrayIndex::Invalid => return false,
                TypedArrayIndex::Ordinary => {}
            }
        }
        if data
            .module_namespace
            .as_ref()
            .is_some_and(|namespace| namespace.contains_key(&name))
            || data.properties.contains_key(&name)
        {
            return true;
        }
        current = data.proto.as_ref().and_then(obj_as_object).cloned();
    }
    false
}

/// Delete an own property, respecting its `[[Configurable]]` attribute, with
/// strict-mode semantics: a non-configurable own property in strict mode throws
/// `TypeError` instead of returning `false` (ECMA-262 [[Delete]] for
/// ordinary objects — the arguments-object `[[Delete]]` delegates to it).
///
/// `strict` selects the caller's reference semantics. The sloppy `Ok(false)`
/// return is what `Reflect.deleteProperty` observes (it never throws on a
/// failed delete); the strict `Err(Throw(TypeError))` is what a `delete`
/// expression compiled under strict mode raises.
pub(crate) fn delete_property_strict(
    obj: &Value,
    key: &Value,
    strict: bool,
) -> Result<bool, InterpError> {
    let Some(handle) = obj_as_object(obj) else {
        return Ok(true);
    };
    if let ValueData::Symbol(symbol) = key.data() {
        let configurable = match handle.borrow().symbol_properties.get(&symbol.id) {
            Some(js_runtime::object::PropertyDescriptor::Data { attr, .. })
            | Some(js_runtime::object::PropertyDescriptor::Accessor { attr, .. }) => {
                attr.configurable
            }
            None => return Ok(true),
        };
        if configurable {
            handle.borrow_mut().remove_symbol_property(symbol.id);
            return Ok(true);
        }
        if strict {
            return Err(InterpError::Throw(type_error(
                "Cannot delete property: property is non-configurable",
            )));
        }
        return Ok(false);
    }
    let name = prop_name(key);
    if let Some(view) = handle.borrow().typed_array.clone() {
        match typed_array_index(&view, &name) {
            TypedArrayIndex::Valid(_) => {
                if strict {
                    return Err(InterpError::Throw(type_error(
                        "Cannot delete a TypedArray element",
                    )));
                }
                return Ok(false);
            }
            TypedArrayIndex::Invalid => return Ok(true),
            TypedArrayIndex::Ordinary => {}
        }
    }
    // Arguments Exotic Object: `delete arguments[i]` on a mapped index breaks
    // the parameter-cell mapping (the property is configurable, so the delete
    // succeeds) — subsequent reads/writes no longer touch the formal parameter
    // (ECMA-262 §10.4.4 arguments [[Delete]]). The mapping is only broken on a
    // SUCCESSFUL delete: a non-configurable mapped index (from a prior
    // `defineProperty(arguments, i, {configurable:false})`) returns false (or
    // throws in strict mode) and keeps the mapping live.
    let breaks_mapping = if let Some(index) = crate::interp::array_index(&name) {
        handle.borrow().arguments.as_ref().is_some_and(|args| {
            args.mapped
                && index < args.parameter_cells.len()
                && !args.deleted.get(index).copied().unwrap_or(true)
        })
    } else {
        false
    };
    let configurable = {
        let data = handle.borrow();
        if let Some(namespace) = &data.module_namespace {
            // Module namespace exotic [[Delete]]: deleting an exported binding
            // returns false (strict mode: throws TypeError — module code is
            // always strict). A non-exported key deletes successfully.
            let exported = namespace.contains_key(&name);
            if exported && strict {
                return Err(InterpError::Throw(type_error(
                    "Cannot delete property: module namespace export is non-configurable",
                )));
            }
            return Ok(!exported);
        }
        match data.properties.get(&name) {
            Some(js_runtime::object::PropertyDescriptor::Data { attr, .. })
            | Some(js_runtime::object::PropertyDescriptor::Accessor { attr, .. }) => {
                attr.configurable
            }
            None => return Ok(true),
        }
    };
    if !configurable {
        if strict {
            return Err(InterpError::Throw(type_error(
                "Cannot delete property: property is non-configurable",
            )));
        }
        return Ok(false);
    }
    handle.borrow_mut().remove_string_property(&name);
    // Break the mapping only now that the delete actually succeeded (it must be
    // configurable, which we just verified). Mark the index broken via a
    // copy-on-write `Rc::make_mut` of the ArgumentsData (cheap: only this one
    // object holds the Rc).
    if breaks_mapping {
        let mut data = handle.borrow_mut();
        if let Some(args_rc) = data.arguments.as_mut() {
            let args_mut = std::rc::Rc::make_mut(args_rc);
            if let Some(index) = crate::interp::array_index(&name) {
                if index < args_mut.deleted.len() {
                    args_mut.deleted[index] = true;
                }
            }
        }
    }
    Ok(true)
}

/// Sloppy-mode delete: never throws, returns whether the property was removed.
pub(crate) fn delete_property(obj: &Value, key: &Value) -> bool {
    delete_property_strict(obj, key, false).unwrap_or(false)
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

fn create_template_object(site: &js_bytecode::module::TemplateSite) -> Value {
    use js_runtime::object::{Attribute, ObjectData, PropertyDescriptor};

    let element_attributes = Attribute {
        writable: false,
        enumerable: true,
        configurable: false,
    };
    let fixed_attributes = Attribute::read_only();
    let cooked = ObjectData::new_handle();
    let raw = ObjectData::new_handle();
    {
        let mut object = raw.borrow_mut();
        object.class = "Array";
        object.is_exotic_array = true;
        object.non_extensible = true;
        for (index, value) in site.raw.iter().enumerate() {
            object.properties.insert(
                index.to_string(),
                PropertyDescriptor::Data {
                    value: Value::string(value.as_str()),
                    attr: element_attributes,
                },
            );
        }
        object.properties.insert(
            "length".into(),
            PropertyDescriptor::Data {
                value: Value::integer(site.raw.len() as i32),
                attr: fixed_attributes,
            },
        );
    }
    {
        let mut object = cooked.borrow_mut();
        object.class = "Array";
        object.is_exotic_array = true;
        object.non_extensible = true;
        for (index, value) in site.cooked.iter().enumerate() {
            object.properties.insert(
                index.to_string(),
                PropertyDescriptor::Data {
                    value: value
                        .as_deref()
                        .map(Value::string)
                        .unwrap_or_else(Value::undefined),
                    attr: element_attributes,
                },
            );
        }
        object.properties.insert(
            "length".into(),
            PropertyDescriptor::Data {
                value: Value::integer(site.cooked.len() as i32),
                attr: fixed_attributes,
            },
        );
        object.properties.insert(
            "raw".into(),
            PropertyDescriptor::Data {
                value: Value::object(raw),
                attr: fixed_attributes,
            },
        );
    }
    Value::object(cooked)
}

fn type_error_named(name: &str, message: &str) -> Value {
    crate::builtins::error_ctor(&Value::undefined(), &[Value::string(message)], name)
}

/// `obj[key] = value` for object/array targets.
pub(crate) fn set_property(obj: &Value, key: &Value, value: Value) {
    let _ = set_property_checked(obj, key, value);
}

/// ECMA-262 §9.2.10 SetFunctionName for a property key that is already a
/// string or Symbol (the `name` argument). For a Symbol key the function name
/// becomes `"[" + Description + "]"`; for a string key it is the string.
/// Only applied when the function has no own `name` property (the compiler
/// supplies static keys up front, so this only fills computed keys at
/// runtime).
fn set_function_name_from_key(function: &mut Value, key: &Value) {
    let Some(mut callable) = function.as_function_mut() else {
        return;
    };
    let name = match key.data() {
        ValueData::String(s) => s.as_str().to_string(),
        ValueData::Symbol(symbol) => match symbol.description.as_deref() {
            // A Symbol with no [[Description]] names the function with the
            // empty string, not "[]" (§9.2.10 SetFunctionName step 4).
            Some(desc) => format!("[{desc}]"),
            None => String::new(),
        },
        _ => return,
    };
    callable.name = name.clone();
    callable.object.borrow_mut().insert_string_property(
        "name".into(),
        js_runtime::object::PropertyDescriptor::Data {
            value: Value::string(name),
            attr: js_runtime::object::Attribute {
                writable: false,
                enumerable: false,
                configurable: true,
            },
        },
    );
}

/// ECMA-262 §9.2.10 SetFunctionName for a class element whose key was
/// computed at runtime. `prefix` is `""` for methods/fields and `"get "/"set "`
/// for accessors. Applies the prefix + key-derived name only when the function
/// has no own `name` property.
fn set_class_element_name(function: &mut Value, key: &Value, prefix: &str) {
    let Some(mut callable) = function.as_function_mut() else {
        return;
    };
    // SetFunctionName resolves the key-derived base name first (§9.2.10
    // step 3: a Symbol with no [[Description]] becomes the empty string),
    // then appends the accessor prefix (step 4). So `get [anonSym]() {}`
    // with an underscripted Symbol yields the name "get ".
    let base = match key.data() {
        ValueData::String(s) => s.as_str().to_string(),
        ValueData::Symbol(symbol) => match symbol.description.as_deref() {
            Some(desc) => format!("[{desc}]"),
            None => String::new(),
        },
        _ => return,
    };
    let name = format!("{prefix}{base}");
    callable.name = name.clone();
    callable.object.borrow_mut().insert_string_property(
        "name".into(),
        js_runtime::object::PropertyDescriptor::Data {
            value: Value::string(name),
            attr: js_runtime::object::Attribute {
                writable: false,
                enumerable: false,
                configurable: true,
            },
        },
    );
}

fn define_accessor(
    object: &Value,
    key: &Value,
    function: Value,
    getter: bool,
    enumerable: bool,
) -> bool {
    let Some(handle) = obj_as_object(object) else {
        return false;
    };
    let data = handle.borrow();
    let (mut get, mut set) = if let ValueData::Symbol(symbol) = key.data() {
        // Symbol-keyed accessors live in `symbol_properties`; a string key
        // (incl. a numeric index) lives in `properties`. Coalescing a getter
        // and setter for the same symbol/name requires consulting the right
        // table.
        let (get, set) = match data.symbol_properties.get(&symbol.id) {
            Some(js_runtime::object::PropertyDescriptor::Accessor { get, set, .. }) => {
                (get.clone(), set.clone())
            }
            _ => (None, None),
        };
        (get, set)
    } else {
        let name = prop_name(key);
        match data.properties.get(&name) {
            Some(js_runtime::object::PropertyDescriptor::Accessor { get, set, .. }) => {
                (get.clone(), set.clone())
            }
            _ => (None, None),
        }
    };
    drop(data);
    if getter {
        get = Some(function);
    } else {
        set = Some(function);
    }
    let descriptor = js_runtime::object::PropertyDescriptor::Accessor {
        get,
        set,
        attr: js_runtime::object::Attribute {
            writable: false,
            enumerable,
            configurable: true,
        },
    };
    define_own_property(handle, key, descriptor)
}

fn define_private_element(
    object: &Value,
    name: js_runtime::object::PrivateName,
    value: Value,
    opcode: Opcode,
) -> Result<(), InterpError> {
    let handle = obj_as_object(object)
        .cloned()
        .ok_or_else(|| InterpError::Throw(type_error("private element base is not an object")))?;
    let mut data = handle.borrow_mut();
    let templates = matches!(
        opcode,
        Opcode::DefinePrivateMethodTemplate
            | Opcode::DefinePrivateGetterTemplate
            | Opcode::DefinePrivateSetterTemplate
    );
    if !templates && data.non_extensible && !data.private_elements.contains_key(&name) {
        return Err(InterpError::Throw(type_error(
            "private element cannot be added to a non-extensible object",
        )));
    }
    let descriptor = match opcode {
        Opcode::DefinePrivate => PropertyDescriptor::Data {
            value,
            attr: js_runtime::object::Attribute {
                writable: true,
                enumerable: false,
                configurable: false,
            },
        },
        Opcode::DefinePrivateMethod | Opcode::DefinePrivateMethodTemplate => {
            PropertyDescriptor::Data {
                value,
                attr: js_runtime::object::Attribute::read_only(),
            }
        }
        Opcode::DefinePrivateGetter
        | Opcode::DefinePrivateSetter
        | Opcode::DefinePrivateGetterTemplate
        | Opcode::DefinePrivateSetterTemplate => {
            let existing = if templates {
                data.private_instance_elements.remove(&name)
            } else {
                data.private_elements.remove(&name)
            };
            let (mut get, mut set) = match existing {
                Some(PropertyDescriptor::Accessor { get, set, .. }) => (get, set),
                Some(previous) => {
                    if templates {
                        data.private_instance_elements.insert(name, previous);
                    } else {
                        data.private_elements.insert(name, previous);
                    }
                    return Err(InterpError::Throw(type_error(
                        "private element is already declared",
                    )));
                }
                None => (None, None),
            };
            if matches!(
                opcode,
                Opcode::DefinePrivateGetter | Opcode::DefinePrivateGetterTemplate
            ) {
                get = Some(value);
            } else {
                set = Some(value);
            }
            PropertyDescriptor::Accessor {
                get,
                set,
                attr: js_runtime::object::Attribute::read_only(),
            }
        }
        _ => unreachable!("non-private-definition opcode"),
    };
    let previous = if matches!(
        opcode,
        Opcode::DefinePrivateMethodTemplate
            | Opcode::DefinePrivateGetterTemplate
            | Opcode::DefinePrivateSetterTemplate
    ) {
        data.private_instance_elements.insert(name, descriptor)
    } else {
        data.private_elements.insert(name, descriptor)
    };
    if previous.is_some() {
        return Err(InterpError::Throw(type_error(
            "private element is already declared",
        )));
    }
    Ok(())
}

fn install_private_elements(
    object: &js_runtime::object::JsObject,
    elements: &HashMap<js_runtime::object::PrivateName, PropertyDescriptor>,
) -> Result<(), InterpError> {
    let mut data = object.borrow_mut();
    if data.non_extensible && !elements.is_empty() {
        return Err(InterpError::Throw(type_error(
            "private elements cannot be added to a non-extensible object",
        )));
    }
    if elements
        .keys()
        .any(|name| data.private_elements.contains_key(name))
    {
        return Err(InterpError::Throw(type_error(
            "private element is already installed on this object",
        )));
    }
    data.private_elements.extend(elements.clone());
    Ok(())
}

fn set_constructor_chain(object: &Value, constructor: &Value) {
    fn collect(value: &Value, identities: &mut Vec<js_runtime::object::ConstructorIdentity>) {
        let Some(function) = value.as_function() else {
            return;
        };
        let identity = js_runtime::object::ConstructorIdentity {
            module_instance: function.module_instance,
            code: function.code,
            function_id: function.id,
            native_id: function.native,
        };
        if !identities.contains(&identity) {
            identities.push(identity);
        }
        if let Some(superclass) = &function.superclass {
            collect(superclass, identities);
        }
    }

    let ValueData::Object(object) = object.data() else {
        return;
    };
    collect(constructor, &mut object.borrow_mut().constructor_chain);
}

/// Keep a constructor's public `prototype.constructor` backlink aligned with
/// the function metadata assembled after `LdaFunction`. Class evaluation adds
/// the instance initializer and heritage in later opcodes; without refreshing
/// here, property lookup returns an earlier function clone that shares the
/// object identity but lacks the final superclass/CodeId/captured state.
fn refresh_function_prototype_constructor(constructor: &Value) {
    let Some(function) = constructor.as_function() else {
        return;
    };
    let prototype = function
        .object
        .borrow()
        .properties
        .get("prototype")
        .and_then(|descriptor| match descriptor {
            PropertyDescriptor::Data { value, .. } => obj_as_object(value).cloned(),
            PropertyDescriptor::Accessor { .. } => None,
        });
    if let Some(prototype) = prototype {
        prototype.borrow_mut().insert_string_property(
            "constructor".into(),
            PropertyDescriptor::Data {
                value: constructor.clone(),
                attr: js_runtime::object::Attribute {
                    writable: true,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
}

pub(crate) fn set_property_checked(obj: &Value, key: &Value, value: Value) -> bool {
    let Some(handle) = obj_as_object(obj) else {
        return true; // silently ignore writes to primitives.
    };
    if handle.borrow().module_namespace.is_some() {
        return false;
    }
    if let ValueData::Symbol(symbol) = key.data() {
        if handle.borrow().non_extensible
            && !handle.borrow().symbol_properties.contains_key(&symbol.id)
        {
            return false;
        }
        let mut data = handle.borrow_mut();
        if let Some(PropertyDescriptor::Data { value: slot, attr }) =
            data.symbol_properties.get_mut(&symbol.id)
        {
            if !attr.writable {
                return false;
            }
            *slot = value;
            return true;
        }
        data.symbol_properties.insert(
            symbol.id,
            js_runtime::object::PropertyDescriptor::data(value),
        );
        return true;
    }
    let name = prop_name(key);
    set_property_string_checked(obj, &name, value)
}

/// String-keyed [[Set]] counterpart to `get_property_string_checked`. Existing
/// properties are updated through a borrowed name; allocation occurs only when
/// a genuinely new property is created.
fn set_property_string_checked(obj: &Value, name: &str, value: Value) -> bool {
    let Some(handle) = obj_as_object(obj) else {
        return true;
    };
    if handle.borrow().module_namespace.is_some() {
        return false;
    }
    // Arguments Exotic Object: writing a mapped numeric index forwards to
    // the shared parameter cell (two-way binding with the formal parameter)
    // — but only while the mapping is live (not deleted). A `None` cell means
    // that index is not mapped (missing arg / duplicate name / non-identifier
    // formal) and the write falls through to an ordinary own-property
    // assignment. Once deleted, the write is an ordinary own-property
    // assignment too.
    if let Some(args) = handle.borrow().arguments.clone() {
        if let Some(index) = crate::interp::array_index(name) {
            if args.mapped
                && index < args.parameter_cells.len()
                && !args.deleted.get(index).copied().unwrap_or(true)
            {
                if let Some(cell) = &args.parameter_cells[index] {
                    let _ = cell.set_mutable(value);
                    return true;
                }
            }
        }
    }
    let is_array = handle.borrow().is_exotic_array;
    if is_array && name == "length" {
        let length = match value.data() {
            ValueData::Integer(value) if *value >= 0 => Some(*value as u32),
            ValueData::Number(value)
                if value.is_finite()
                    && *value >= 0.0
                    && value.fract() == 0.0
                    && *value <= u32::MAX as f64 =>
            {
                Some(*value as u32)
            }
            _ => None,
        };
        return length.is_some_and(|length| set_array_length(obj, length));
    }
    let new_len = if is_array { array_index(name) } else { None };
    let mut b = handle.borrow_mut();
    if b.non_extensible && !b.properties.contains_key(name) {
        return false;
    }
    if let Some(descriptor) = b.properties.get_mut(name) {
        match descriptor {
            PropertyDescriptor::Data { value: slot, attr } if attr.writable => *slot = value,
            PropertyDescriptor::Data { .. } | PropertyDescriptor::Accessor { .. } => return false,
        }
    } else {
        b.insert_string_property(
            name.to_owned(),
            js_runtime::object::PropertyDescriptor::data(value),
        );
    }
    if let Some(idx) = new_len {
        let cur = b
            .properties
            .get("length")
            .and_then(|d| match d {
                js_runtime::object::PropertyDescriptor::Data { value, .. } => Some(value.clone()),
                _ => None,
            })
            .and_then(|v| match v.data() {
                ValueData::Integer(i) => Some(*i as usize),
                ValueData::Number(n) => Some(*n as usize),
                _ => None,
            })
            .unwrap_or(0);
        if idx >= cur {
            if let Some(PropertyDescriptor::Data { value, .. }) = b.properties.get_mut("length") {
                *value = array_length_value((idx + 1) as u32);
            }
        }
    }
    true
}

fn array_length_value(length: u32) -> Value {
    if let Ok(length) = i32::try_from(length) {
        Value::integer(length)
    } else {
        Value::number(length as f64)
    }
}

fn set_array_length(array: &Value, new_length: u32) -> bool {
    let Some(object) = obj_as_object(array) else {
        return false;
    };
    let mut data = object.borrow_mut();
    let Some(PropertyDescriptor::Data { value, attr }) = data.properties.get("length") else {
        return false;
    };
    if !attr.writable {
        return false;
    }
    let old_length = match value.data() {
        ValueData::Integer(value) => (*value).max(0) as u32,
        ValueData::Number(value) => *value as u32,
        _ => 0,
    };
    if new_length < old_length {
        let mut indices: Vec<u32> = data
            .properties
            .keys()
            .filter_map(|name| array_index(name).map(|index| index as u32))
            .filter(|index| *index >= new_length)
            .collect();
        indices.sort_unstable_by(|a, b| b.cmp(a));
        for index in indices {
            let name = index.to_string();
            if data
                .properties
                .get(&name)
                .is_some_and(|descriptor| !descriptor.configurable())
            {
                if let Some(PropertyDescriptor::Data { value, .. }) =
                    data.properties.get_mut("length")
                {
                    *value = array_length_value(index + 1);
                }
                return false;
            }
            data.remove_string_property(&name);
        }
    }
    if let Some(PropertyDescriptor::Data { value, .. }) = data.properties.get_mut("length") {
        *value = array_length_value(new_length);
    }
    true
}

fn define_own_property(
    object: &js_runtime::object::JsObject,
    key: &Value,
    descriptor: PropertyDescriptor,
) -> bool {
    let mut data = object.borrow_mut();
    let current = match key.data() {
        ValueData::Symbol(symbol) => data.symbol_properties.get(&symbol.id),
        _ => data.properties.get(&prop_name(key)),
    };
    if current.is_none() && data.non_extensible {
        return false;
    }
    if let Some(current) = current {
        let current_attr = match current {
            PropertyDescriptor::Data { attr, .. } | PropertyDescriptor::Accessor { attr, .. } => {
                *attr
            }
        };
        let new_attr = match &descriptor {
            PropertyDescriptor::Data { attr, .. } | PropertyDescriptor::Accessor { attr, .. } => {
                *attr
            }
        };
        if !current_attr.configurable
            && (new_attr.configurable || new_attr.enumerable != current_attr.enumerable)
        {
            return false;
        }
        if let PropertyDescriptor::Data {
            value: current_value,
            attr: current_attr,
        } = current
        {
            if !current_attr.configurable && !current_attr.writable {
                let PropertyDescriptor::Data {
                    value: new_value,
                    attr: new_attr,
                } = &descriptor
                else {
                    return false;
                };
                if new_attr.writable || !same_value_runtime(current_value, new_value) {
                    return false;
                }
            }
        } else if !current_attr.configurable
            && matches!(descriptor, PropertyDescriptor::Data { .. })
        {
            return false;
        }
    }
    match key.data() {
        ValueData::Symbol(symbol) => {
            data.insert_symbol_property(symbol.id, descriptor);
        }
        _ => {
            data.insert_string_property(prop_name(key), descriptor);
        }
    }
    true
}

fn property_descriptor_value(descriptor: &PropertyDescriptor) -> Value {
    let value = Value::object(js_runtime::object::ObjectData::new_handle());
    match descriptor {
        PropertyDescriptor::Data {
            value: property_value,
            attr,
        } => {
            set_property(&value, &Value::string("value"), property_value.clone());
            set_property(
                &value,
                &Value::string("writable"),
                Value::boolean(attr.writable),
            );
            set_property(
                &value,
                &Value::string("enumerable"),
                Value::boolean(attr.enumerable),
            );
            set_property(
                &value,
                &Value::string("configurable"),
                Value::boolean(attr.configurable),
            );
        }
        PropertyDescriptor::Accessor { get, set, attr } => {
            set_property(
                &value,
                &Value::string("get"),
                get.clone().unwrap_or_else(Value::undefined),
            );
            set_property(
                &value,
                &Value::string("set"),
                set.clone().unwrap_or_else(Value::undefined),
            );
            set_property(
                &value,
                &Value::string("enumerable"),
                Value::boolean(attr.enumerable),
            );
            set_property(
                &value,
                &Value::string("configurable"),
                Value::boolean(attr.configurable),
            );
        }
    }
    value
}

fn binding_error_value(error: js_runtime::value::BindingError) -> InterpError {
    let value = match error {
        js_runtime::value::BindingError::Uninitialized => crate::builtins::error_ctor(
            &Value::undefined(),
            &[Value::string("cannot access binding before initialization")],
            "ReferenceError",
        ),
        js_runtime::value::BindingError::Immutable => type_error("assignment to immutable binding"),
        js_runtime::value::BindingError::Throw(value) => value,
    };
    InterpError::Throw(value)
}

pub(crate) fn iterator_record_value(record: IteratorRecord) -> Value {
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.class = "IteratorRecord";
        data.iterator_record = Some(record);
    }
    Value::object(object)
}

/// Construct an array-object from a vec of values (sets numeric indices + length).
///
/// `array_proto` is the realm's `%ArrayPrototype%`, threaded explicitly so the
/// result links to the *current* realm's prototypes without any thread-local
/// (which would break multi-realm isolation on one thread). Callers with an
/// interpreter pass [`Interpreter::array_prototype`]; the few creation paths
/// that have no realm (host bootstrapping) pass `None`.
pub(crate) fn make_array(vals: Vec<Value>, array_proto: Option<Value>) -> Value {
    let o = js_runtime::object::ObjectData::new_handle();
    {
        let mut b = o.borrow_mut();
        b.class = "Array";
        b.is_exotic_array = true;
        b.proto = array_proto;
        for (i, v) in vals.iter().enumerate() {
            b.properties.insert(
                i.to_string(),
                js_runtime::object::PropertyDescriptor::data(v.clone()),
            );
        }
        b.properties.insert(
            "length".to_string(),
            js_runtime::object::PropertyDescriptor::data_with(
                Value::integer(vals.len() as i32),
                // Array `length` is non-enumerable, non-configurable (spec).
                js_runtime::object::Attribute {
                    writable: true,
                    enumerable: false,
                    configurable: false,
                },
            ),
        );
    }
    Value::object(o)
}

/// Allocate an Array exotic object with holes and the requested `length`.
/// This is the one-numeric-argument branch of the Array constructor; unlike
/// `make_array(vec![n], ...)`, it must not create an own property at index 0.
pub(crate) fn make_array_with_length(length: u32, array_proto: Option<Value>) -> Value {
    let value = make_array(Vec::new(), array_proto);
    let updated = set_array_length(&value, length);
    debug_assert!(updated, "fresh array length must be writable");
    value
}

/// Read an array/object's numeric length (0 for non-arrays).
pub(crate) fn array_len(arr: &Value) -> usize {
    match arr.data() {
        ValueData::Object(o) => {
            let b = o.borrow();
            if let Some(view) = &b.typed_array {
                return view.current_length().unwrap_or(0);
            }
            b.properties
                .get("length")
                .and_then(|d| match d {
                    js_runtime::object::PropertyDescriptor::Data { value, .. } => {
                        Some(value.clone())
                    }
                    _ => None,
                })
                .and_then(|v| match v.data() {
                    ValueData::Integer(i) => Some(*i as usize),
                    ValueData::Number(n) => Some(*n as usize),
                    _ => None,
                })
                .unwrap_or(0)
        }
        ValueData::String(s) => s.len(),
        _ => 0,
    }
}

/// Read element `i` of an array (undefined if missing).
pub(crate) fn array_get(arr: &Value, i: usize) -> Value {
    get_property(arr, &Value::string(i.to_string()))
}

pub(crate) fn array_append(arr: &Value, v: Value) {
    let Some(handle) = obj_as_object(arr) else {
        return;
    };
    let mut b = handle.borrow_mut();
    let len = b
        .properties
        .get("length")
        .and_then(|d| match d {
            js_runtime::object::PropertyDescriptor::Data { value, .. } => Some(value.clone()),
            _ => None,
        })
        .and_then(|v| match v.data() {
            ValueData::Integer(i) => Some(*i as usize),
            ValueData::Number(n) => Some(*n as usize),
            _ => None,
        })
        .unwrap_or(0);
    b.properties.insert(
        len.to_string(),
        js_runtime::object::PropertyDescriptor::data(v),
    );
    b.properties.insert(
        "length".to_string(),
        js_runtime::object::PropertyDescriptor::data(Value::integer((len + 1) as i32)),
    );
}

/// Borrow the `JsObject` handle from an object Value, if it is one.
pub(crate) fn obj_as_object(v: &Value) -> Option<&js_runtime::object::JsObject> {
    match v.data() {
        ValueData::Object(o) => Some(o),
        ValueData::Function(_, object) => Some(object),
        ValueData::Generator(_, object) => Some(object),
        _ => None,
    }
}

pub(crate) fn same_value_runtime(left: &Value, right: &Value) -> bool {
    let left_number = match left.data() {
        ValueData::Integer(value) => Some(*value as f64),
        ValueData::Number(value) => Some(*value),
        _ => None,
    };
    let right_number = match right.data() {
        ValueData::Integer(value) => Some(*value as f64),
        ValueData::Number(value) => Some(*value),
        _ => None,
    };
    match (left_number, right_number) {
        (Some(left), Some(right)) => {
            (left.is_nan() && right.is_nan())
                || (left == right
                    && (left != 0.0 || left.is_sign_positive() == right.is_sign_positive()))
        }
        (None, None) => eq_strict(left.clone(), right.clone()),
        // SameValue never coerces across ECMAScript types.
        _ => false,
    }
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
            .push(CallFrame::new(0, 0, js_syntax::Span::DUMMY));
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
            .promise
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
