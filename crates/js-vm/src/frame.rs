//! A single call frame: the function being executed, its program counter,
//! locals and register file.
//!
//! Locals are binding cells rather than bare values so that
//! closures can capture them by reference: an inner function holds the same
//! cell as its enclosing function, and writes from either side are mutually
//! visible. 阶段 10：operand stack 被**寄存器文件**取代 —— 编译期分配的
//! `register_count` 个 `Value` 槽（入口填 undefined 保 GC 扫描安全），指令
//! 显式携带寄存器号。`ret_dst` 是 Call 指令 a 槽带来的返回值落点：被调帧
//! 弹出时把返回值写进 caller 的 `registers[ret_dst]`。生成器暂停/恢复
//! 退化为整个 `registers` 的 `mem::take` 换手（定长，无逐值 pop/push）。

use js_bytecode::BytecodeModule;
use js_runtime::code::{CodeId, ModuleInstanceId, RealmId};
use js_runtime::gc::Gc;
use js_runtime::value::{
    new_dynamic_environment, PreparedBindings, Cell, Completion, DisposableScope,
    DisposeContinuation, DynamicEnvironment, GeneratorResumeKind, PendingControl, Value,
};
use js_syntax::Span;
use std::cell::RefCell;
use std::rc::Rc;

/// Only a normal return performs the continuation. An exception drops it
/// together with the callee, even when the caller catches it and retries.
#[derive(Clone, Copy)]
pub(crate) enum ReturnAction {
    Deliver,
    BindSuper,
    DiscardInitializer,
}

/// Where a [`CallFrame`]'s bytecode comes from — see the enum variants.
///
/// A frame holds exactly one of:
/// - [`FrameCodeSource::Stored`]: bytecode resolved from the engine `CodeStore`
///   by `CodeId` (Script/eval frames). The `Rc` keeps the bytecode alive for
///   the frame's lifetime, so dispatch reads it without a per-instruction store
///   lookup or a `RefCell` borrow crossing into dispatch.
/// - [`FrameCodeSource::ModuleGraph`]: bytecode resolved by `module_index`
///   against the active module graph (module-graph frames).
///
/// Encoding both as a single enum (instead of separate `code_id` +
/// `retained_module` fields) makes the *non-null `CodeId` with no bytecode*
/// state unrepresentable: a non-null id that fails to resolve is an
/// `InterpError::Internal` at construction time, never a silent fallback to the
/// graph (which would index the wrong module for a Script/eval frame).
pub enum FrameCodeSource {
    /// Bytecode resolved from the engine `CodeStore`.
    Stored {
        /// The `CodeId` under which the bytecode is registered.
        code: CodeId,
        /// The retained bytecode handle, kept alive for the frame's lifetime.
        module: Rc<BytecodeModule>,
    },
    /// Bytecode resolved by `module_index` against the active module graph.
    ModuleGraph,
}

/// Pending selection or continuation after a call, GC poll or unwind.
/// No pointer into the VM frame vector survives a call.
#[cfg(any(feature = "jit", feature = "aot"))]
pub(crate) enum NativeAction {
    #[cfg(feature = "jit")]
    SelectJit,
    #[cfg(feature = "jit")]
    ResumeJit(usize, Rc<js_codegen::JitModule>),
    #[cfg(feature = "aot")]
    Linked { slot: usize, fresh: bool },
}

pub struct CallFrame {
    /// Realm Record active while this execution context is on top of the
    /// stack. Every production frame sets it; `None` is retained only for
    /// low-level tests that construct a deliberately incomplete frame.
    pub realm_id: Option<RealmId>,
    /// Transient graph-slot index for the *current* execution's module graph —
    /// `Some(slot)` ONLY when this frame's [`module_instance`](Self::module_instance)
    /// is present in the active graph's instance→slot mapping, i.e. while the
    /// frame runs inside the very `run_module` that owns its module. Used for
    /// hot-path bytecode addressing (the `ModuleGraph` source resolves it against
    /// the active `BytecodeGraph`) and for the few operations that genuinely need
    /// an active host graph (dynamic import, deferred-namespace environment
    /// lookup).
    ///
    /// `None` for:
    /// - Script/eval frames (no Module Record, no graph — `Stored` bytecode),
    /// - a module function/generator/continuation that has *escaped* the graph
    ///   it was born in (its mapping is gone); such a frame resolves bytecode by
    ///   `CodeId` and runs on captured cells, and an operation that needs an
    ///   active host graph must report a clear error rather than silently
    ///   aliasing to another graph's slot 0.
    ///
    /// Renamed from `module_index` to make clear this is addressing, NOT
    /// identity. Operations that need a slot MUST handle `None` explicitly —
    /// there is deliberately no fallback to slot 0.
    pub graph_slot: Option<usize>,
    /// The Module Record instance this frame runs in (`None` for Script/eval
    /// frames, which have no Module Record). Stable identity inherited by child
    /// frames/generators/continuations; the VM never keys persistent state on
    /// `graph_slot`. See `js_runtime::code::ModuleInstanceId`.
    pub module_instance: Option<ModuleInstanceId>,
    /// Where this frame's bytecode comes from — [`FrameCodeSource::Stored`] for
    /// Script/eval frames (bytecode retained by the engine code store),
    /// [`FrameCodeSource::ModuleGraph`] for module-graph frames (resolved via
    /// `module_index`). One enum (not separate `code_id` + `retained_module`
    /// fields) so the illegal *non-null `CodeId` with no bytecode* state cannot
    /// exist: a non-null id that fails to resolve is an `InterpError::Internal`
    /// at construction, never a silent graph fallback.
    pub code_source: FrameCodeSource,
    /// Index of the executing function within the module's function table
    /// (0 = top-level `<main>`).
    pub func_index: usize,
    pub pc: usize,
    /// Last interpreter back edge and saturating heat. Scan the body only
    /// once per run of consecutive trips, including unsupported loops.
    pub(crate) loop_heat: u32,
    #[cfg(any(feature = "jit", feature = "aot"))]
    pub(crate) native_action: Option<NativeAction>,
    /// Zero disables sampling. One signals a pending transfer at a loop header.
    #[cfg(feature = "jit")]
    pub(crate) osr_budget: u32,
    /// A cold call site or a pending GC poll deferred this native loop header.
    #[cfg(any(feature = "jit", feature = "aot"))]
    pub(crate) retry_header: u32,
    pub locals: Vec<Cell>,
    /// Original arguments supplied to this invocation.
    pub arguments: Vec<Value>,
    /// Callee needed if a forwarding call must expose its arguments object.
    pub(crate) deferred_arguments: Option<Value>,
    /// Cells captured from the enclosing environment (closures).
    /// `Rc` 共享自 `JsFunction.upvalues`(阶段 13:每闭包调用一次 Vec 深拷贝
    /// 占调用路径 ~0.5% 画像;Cell 内部自带共享语义,多帧共享同一数组安全)。
    pub upvalues: std::rc::Rc<Vec<Cell>>,
    /// Extensible VariableEnvironment for sloppy direct eval declarations.
    /// 本帧自己的动态环境（sloppy 直接 eval 写入的名字）。绝大多数帧
    /// （无 eval/with 的普通调用）终生为空 —— 懒分配：`None` 直到
    /// eval_realm 的首个动态绑定写入才物化，免掉每次调用的
    /// `Gc<HashMap>` 分配与 GC 追踪（Richards 画像 ~5%）。
    pub dynamic_environment: Option<DynamicEnvironment>,
    /// Captured outer declarative environments, innermost first.
    pub outer_dynamic_environments: Vec<DynamicEnvironment>,
    /// Active object Environment Records, outermost first.
    pub with_environments: Vec<Value>,
    /// Prepared identifier References, keyed by compiler-allocated ref id
    ///（函数级计数器，与 [`Self::member_keys`] 共享 id 空间）. These are kept
    /// outside the register file so they cannot escape into observable values.
    pub binding_references: PreparedBindings,
    /// PrepareMemberRef 的转换后属性 key（复合成员赋值：ToPropertyKey 恰
    /// 一次跨 get+set）。索引 = ref id（与 binding_references 同一计数器
    /// 空间，两表互不重叠）。GC 精确根之一。
    pub member_keys: Vec<Value>,
    /// Most recent non-empty ECMAScript statement Completion value. `None`
    /// represents an empty completion.
    pub statement_completion: Option<Value>,
    /// The `this` binding for this frame (ordinary functions / `new`).
    pub this: Value,
    /// Environment-record this binding. It is uninitialized in a derived
    /// constructor until the first successful `super()` call.
    pub this_binding: Cell,
    /// For arrow functions: the lexically captured `this` cell. `None` for
    /// ordinary functions, which use [`CallFrame::this`].
    pub captured_this: Option<Cell>,
    /// 寄存器文件（阶段 10）：长度 = bytecode 的 `register_count`，入口由
    /// 帧构造方填 undefined。GC 精确根扫描点之一。
    pub registers: Vec<Value>,
    /// 当前 Call 指令的返回值落点（caller 侧寄存器号）。弹帧写回用；
    /// `<main>` 帧无 caller，值恒 0。
    pub ret_dst: u16,
    /// Source span of the *currently executing* instruction, for backtraces.
    pub span: Span,
    /// True if this frame is a `new` invocation: on `return`, a non-object
    /// result is replaced by the freshly-constructed `this`.
    pub is_construct: bool,
    pub(crate) return_action: ReturnAction,
    /// Constructor whose instance elements belong to this construct frame.
    pub constructor: Option<Value>,
    /// The active constructor invocation's `newTarget`. `None` means
    /// `new.target` is `undefined`; arrow frames inherit the captured value.
    pub new_target: Option<Value>,
    /// If this frame runs a generator body, the owning generator object — used
    /// by `Yield` to save the frame back and by `Return` to mark it done.
    pub generator: Option<Gc<js_runtime::value::GeneratorState>>,
    /// Promise for the active AsyncGenerator request, if this is an async
    /// generator frame checked out by `.next()`.
    pub async_generator_promise: Option<js_runtime::object::JsObject>,
    /// Promise capability returned by an ordinary async function invocation.
    pub async_promise: Option<js_runtime::object::JsObject>,
    /// Completion delivered by the active generator request. `YieldStar`
    /// consumes all three variants; ordinary `yield` consumes `Next`.
    pub generator_resume: Option<(GeneratorResumeKind, Value)>,
    /// Active exception handlers (innermost last), pushed by `TryBegin`.
    pub try_stack: Vec<ActiveTry>,
    /// Pending completion crossing a `finally`: set when an abrupt `return` or
    /// `throw` (including generator `.return()` / `.throw()`) hits an active
    /// finally handler. `FinallyEnd` consumes it. `None` = normal completion.
    pub completion: Option<Completion>,
    /// Original throw site (post-instruction PC) while entering a finalizer.
    pub(crate) throw_pc: Option<usize>,
    /// Runtime class heritage for derived constructors/methods.
    pub superclass: Option<Value>,
    /// Active method [[HomeObject]]. Arrow functions inherit this slot.
    pub home_object: Option<Value>,
    /// Private environments captured by the executing function.
    pub private_brands: rustc_hash::FxHashMap<u32, u64>,
    /// Saved private environments for nested class definition evaluation.
    pub private_environment_stack: Vec<rustc_hash::FxHashMap<u32, u64>>,
    /// Whether direct eval inherits a class-field ContainsArguments ban.
    pub reject_eval_arguments: bool,
    /// Definition-time computed keys shared with the active class initializer.
    /// 类字段 computed key 缓存（从所属函数的对应字段继承）。懒分配:
    /// 无类字段初始化器的调用链全程 None,免每次调用的 Rc 分配。
    pub class_field_keys: Option<Rc<RefCell<Vec<Value>>>>,
    /// Disposable-resource scopes (explicit resource management). One entry per
    /// `using`/`await using` scope currently entered by this frame, outermost
    /// first. `DisposeResources` pops the innermost. Serialized into a
    /// generator's saved frame on suspension.
    pub disposable_scopes: Vec<DisposableScope>,
    /// A pending completion crossing a `DisposeResources` boundary
    /// (`return`/`throw`/`break`/`continue`). `None` = normal flow.
    pub pending_control: Option<PendingControl>,
    /// In-flight disposal state resumed from a suspended async disposer
    /// continuation. Set only while a `DisposeResources` sequence is suspended
    /// across an async await; `dispose_scope` consumes it instead of starting a
    /// fresh disposal. `None` on a fresh scope entry.
    pub dispose_continuation: Option<Box<DisposeContinuation>>,
    /// Whether this frame's VariableEnvironment IS the realm's
    /// GlobalEnvironmentRecord. True ONLY for a top-level frame running classic
    /// Script code or a sloppy eval body whose declarations leak to the global
    /// object (the bytecode's `is_global_body`). Module top-level frames,
    /// ordinary-function bodies, and strict/function-scoped eval bodies are
    /// `false`. A direct eval reads the CALLER frame's value here to decide if
    /// its own sloppy var/function leak to the global object — replacing the
    /// old `func_index == 0 && outer_bindings.is_empty()` heuristic, which
    /// could not distinguish a Script `<main>` from a Module `<main>` or from a
    /// no-locals function. Function/callee frames always start `false`; only
    /// the top-level entry points (`run_module*`, `run_eval_bytecode`) set it
    /// from the bytecode.
    pub runs_in_global_scope: bool,
}

pub use js_runtime::value::GeneratorTryState as ActiveTry;

impl CallFrame {
    pub fn new(func_index: usize, span: Span) -> CallFrame {
        Self::for_module(None, func_index, span)
    }

    /// Construct a module-graph frame: bytecode is later resolved via
    /// `graph_slot` against the active graph. Script/eval frames start here
    /// (with `graph_slot = None`) and then call [`CallFrame::set_stored_code`]
    /// to attach engine-store bytecode.
    /// 阶段 3a：不再按 `slot_count` 预分配 locals —— 每个调用方都会在
    /// 压栈前用 `build_locals`/`with_locals` 覆盖，预分配的 Shared cell
    /// 从未被读就被丢弃（每 slot 一次白费的 Gc 分配）。
    pub fn for_module(graph_slot: Option<usize>, func_index: usize, span: Span) -> CallFrame {
        Self::with_upvalues(graph_slot, func_index, span, Rc::new(Vec::new()))
    }

    #[inline]
    pub(crate) fn with_upvalues(
        graph_slot: Option<usize>,
        func_index: usize,
        span: Span,
        upvalues: Rc<Vec<Cell>>,
    ) -> CallFrame {
        CallFrame {
            realm_id: None,
            graph_slot,
            module_instance: None,
            code_source: FrameCodeSource::ModuleGraph,
            func_index,
            pc: 0,
            loop_heat: 0,
            #[cfg(any(feature = "jit", feature = "aot"))]
            native_action: None,
            #[cfg(feature = "jit")]
            osr_budget: 0,
            #[cfg(any(feature = "jit", feature = "aot"))]
            retry_header: u32::MAX,
            locals: Vec::new(),
            arguments: Vec::new(),
            deferred_arguments: None,
            upvalues,
            dynamic_environment: None,
            outer_dynamic_environments: Vec::new(),
            with_environments: Vec::new(),
            binding_references: Default::default(),
            member_keys: Vec::new(),
            statement_completion: None,
            this: Value::undefined(),
            // Inline 形态零 GC 分配；真实 this 由调用方覆盖（arrow 捕获
            // 点 class_ops::function_value 负责 ensure_shared 提升）。
            this_binding: Cell::inline_mutable(Value::undefined()),
            captured_this: None,
            registers: Vec::new(),
            ret_dst: 0,
            span,
            is_construct: false,
            return_action: ReturnAction::Deliver,
            constructor: None,
            new_target: None,
            generator: None,
            async_generator_promise: None,
            async_promise: None,
            generator_resume: None,
            try_stack: Vec::new(),
            completion: None,
            throw_pc: None,
            superclass: None,
            home_object: None,
            private_brands: Default::default(),
            private_environment_stack: Vec::new(),
            reject_eval_arguments: false,
            class_field_keys: None,
            disposable_scopes: Vec::new(),
            pending_control: None,
            dispose_continuation: None,
            runs_in_global_scope: false,
        }
    }

    pub fn with_locals(
        graph_slot: Option<usize>,
        func_index: usize,
        locals: Vec<Cell>,
        span: Span,
    ) -> CallFrame {
        let mut frame = Self::for_module(graph_slot, func_index, span);
        frame.locals = locals;
        frame
    }

    /// A regular function invoked without `new` still provides a valid
    /// new.target binding with value undefined. Arrows and direct eval
    /// inherit the binding, including the absence of one at script scope.
    pub(crate) fn lexical_new_target(&self) -> Option<Value> {
        self.new_target.clone().or_else(|| {
            (self.func_index != 0 && self.captured_this.is_none()).then(Value::undefined)
        })
    }

    /// The `CodeId` under which this frame's bytecode is registered, or
    /// `CodeId::NULL` for module-graph frames.
    pub fn code_id(&self) -> CodeId {
        match self.code_source {
            FrameCodeSource::Stored { code, .. } => code,
            FrameCodeSource::ModuleGraph => CodeId::NULL,
        }
    }

    /// Borrow this frame's bytecode if it is [`FrameCodeSource::Stored`], else
    /// `None` (the caller then resolves via `module_index` against the graph).
    pub fn stored_module(&self) -> Option<&BytecodeModule> {
        match &self.code_source {
            FrameCodeSource::Stored { module, .. } => Some(&**module),
            FrameCodeSource::ModuleGraph => None,
        }
    }

    /// A call within the same module can share the frame's existing handle.
    pub(crate) fn share_code(&self, id: CodeId) -> Option<Rc<BytecodeModule>> {
        match &self.code_source {
            FrameCodeSource::Stored { code, module } if *code == id => Some(module.clone()),
            _ => None,
        }
    }

    /// Attach engine-store bytecode, making this a Script/eval frame. The
    /// caller must have already resolved `code` to `module` from the engine
    /// `CodeStore` (a non-null id with no registered bytecode is reported as an
    /// `InterpError::Internal` at the resolve site, so an unresolved Stored
    /// frame can never be constructed).
    pub fn set_stored_code(&mut self, code: CodeId, module: Rc<BytecodeModule>) {
        self.code_source = FrameCodeSource::Stored { code, module };
    }
}

#[cfg(feature = "jit")]
impl CallFrame {
    #[inline]
    pub(crate) fn backedge(&mut self, from: usize) -> bool {
        if self.osr_budget > 1 && self.pc <= from {
            self.osr_budget -= 1;
            if self.osr_budget == 1 {
                self.native_action = Some(NativeAction::SelectJit);
                return true;
            }
        }
        false
    }
}
