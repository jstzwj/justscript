//! Bytecode containers: functions and modules.

use crate::constant::ConstantPool;
use crate::local::LocalTable;
use crate::opcode::Instruction;
use js_syntax::SourceFile;
use js_syntax::Span;
use std::sync::Arc;

/// Internal top-level slot used to retain `export default <expression>` and
/// anonymous default declarations for module linking.
pub const DEFAULT_EXPORT_LOCAL: &str = "*default*";

/// A compiled description of one captured variable (closure upvalue).
///
/// At function-creation time (`LdaFunction`), each upvalue is resolved to a
/// concrete cell: if `is_local`, the cell at `index` in the *enclosing* frame's
/// locals; otherwise the cell at `index` in the enclosing function's already-
/// captured upvalues (for nesting deeper than one level).
#[derive(Debug, Clone, Copy, Default)]
pub struct UpvalueSpec {
    pub is_local: bool,
    pub index: u16,
}

/// One binding visible at a particular direct-eval call site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvalBinding {
    pub name: String,
    pub source: EvalBindingSource,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvalBindingSource {
    Local(u16),
    Upvalue(u16),
}

/// The lexical environment snapshot associated with a direct-eval opcode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvalEnvironmentSite {
    pub pc: u32,
    pub bindings: Vec<EvalBinding>,
    /// True when this direct-eval call site is in a parameter environment where
    /// EvalDeclarationInstantiation rejects `var arguments` (an ordinary
    /// parameter initializer, or an arrow whose parameters bind `arguments`).
    pub reject_var_arguments: bool,
    /// Lexical bindings between the call site's LexicalEnvironment and the
    /// function VariableEnvironment. EDI rejects a like-named `var` crossing
    /// any of these records.
    pub var_conflicts: Vec<String>,
}

/// One compiled function: its instructions, locals, constants and metadata.
#[derive(Debug, Default)]
pub struct BytecodeFunction {
    /// The span of the function in the source (for backtraces/debug info).
    pub span: Span,
    /// A user-visible name (top-level is `<main>`).
    pub name: String,
    /// Parameter count.
    pub param_count: u16,
    /// Number of leading parameters before the first default initializer or
    /// rest parameter. This is the function object's `length`, independent
    /// from `param_count`, which reserves all positional argument slots.
    pub function_length: u16,
    /// The flat instruction list. Jump operands are indices into this vec.
    pub code: Vec<Instruction>,
    /// Source span for each instruction in [`Self::code`].
    pub source_map: Vec<Span>,
    /// Local slot table (names → slot index).
    pub locals: LocalTable,
    /// Upvalue descriptors, in capture order; indexed by `LdaUpvalue`/`StaUpvalue`.
    pub upvalues: Vec<UpvalueSpec>,
    /// Source binding name for each upvalue. Retained for direct eval's
    /// environment-record bridge and debugger inspection.
    pub upvalue_names: Vec<String>,
    /// Scope-accurate binding maps for direct eval, keyed by call-instruction
    /// pc. A function's final local-name table cannot represent shadowing at
    /// multiple source positions, so eval sites retain their own views.
    pub eval_environments: Vec<EvalEnvironmentSite>,
    /// True for arrow functions, which capture `this` lexically.
    pub is_arrow: bool,
    /// True for `function*`: calling it produces a generator object instead of
    /// running the body. `yield` inside is a `Yield` opcode.
    pub is_generator: bool,
    /// True for async functions. Calls return a Promise and `await` performs a
    /// job-queue checkpoint in the interpreter.
    pub is_async: bool,
    /// True when this function executes in strict mode (a `"use strict"`
    /// directive prologue, a class context, or an inheriting strict context).
    /// The runtime uses it to apply strict reference semantics: an unresolved
    /// PutValue on a bare identifier throws `ReferenceError` instead of
    /// creating a fresh global property.
    pub is_strict: bool,
    /// True when every parameter is a simple identifier (no destructuring,
    /// defaults or rest). Non-simple parameters force the function body into
    /// strict-only `arguments` mapping semantics, and matter for the
    /// generator parameter prologue.
    pub is_simple_params: bool,
    /// True for a class constructor (the user-visible `constructor` method or
    /// the implicit default constructor of `class X {}`/`class X extends Y {}`).
    /// §9.2.1 [[Call]] step 1: invoking a class constructor WITHOUT `new`
    /// throws a TypeError before any body runs. Ordinary functions and class
    /// methods are freely callable, so this stays false for them.
    pub is_class_constructor: bool,
    /// True for object/class methods and accessors. Methods have [[Call]] but
    /// no [[Construct]], unlike ordinary function declarations/expressions.
    pub is_method: bool,
    /// True only for a Script/eval `<main>` body, whose statement completion
    /// value is observable (script result / eval return). Ordinary function
    /// bodies never are — their `Return` supplies the value — so the compiler
    /// downgrades completion bookkeeping there (`SetCompletionValue` → `Pop`,
    /// elides `SetCompletionUndefined`).
    pub is_script_main: bool,
    /// Exception-handler specs, indexed by `TryBegin`'s operand.
    pub handlers: Vec<HandlerSpec>,
    /// Abrupt break/continue targets, indexed by `AbruptJump`'s operand.
    pub abrupt_jumps: Vec<AbruptJumpSpec>,
    /// Parsed template sites used by tagged-template evaluation. Each source
    /// site has a stable index within its function.
    pub template_sites: Vec<TemplateSite>,
    /// For `function*` / `async function*` with non-simple parameters
    /// (destructuring / defaults / rest): the pc immediately *after* the
    /// parameter prologue. A generator *call* runs `[0, prologue_end)`
    /// synchronously so a parameter-initialization abrupt completion throws at
    /// the call site (not deferred to the first `.next()`); the body stays lazy
    /// from `prologue_end`. `0` means simple parameters (no prologue).
    pub prologue_end: u32,
    /// The local slot holding the implicit Arguments exotic object, `None` when
    /// the function must NOT create one. A non-arrow function gets an implicit
    /// `arguments` binding unless the name is shadowed by a parameter or a
    /// body-level binding of the same name — in that case the identifier
    /// resolves to the parameter/local and no exotic object is built. The VM
    /// writes the object into THIS slot (never re-resolving `"arguments"` by
    /// name, which would clobber a parameter literally named `arguments`).
    /// Arrows and arrows capturing an outer `arguments` upvalue also leave it
    /// `None`.
    pub arguments_object_slot: Option<u16>,
    /// Frame-local slot for a named function expression's inner immutable
    /// binding. The VM initializes it to the callee before parameter
    /// initialization. Declarations and inferred names leave this as `None`.
    pub function_name_slot: Option<u16>,
    /// 属性 IC 槽位数（阶段 9b）：编译器为每个 `GetProp`/`SetProp`
    /// （含 `SetPropStrict`）站点分配的 [`Self::feedback`] 下标总数。
    /// verify 以此校验 `OperandKind::Ic` 操作数。
    pub ic_slots: u16,
    /// 属性 inline-cache 反馈向量（per 函数字节码，全闭包共享——
    /// 缓存内容只依赖对象 shape，与闭包状态无关）。`alloc_ic` 编译期
    /// 同步增长（长度恒等于 `ic_slots`）；`Cell` 读是纯内存读，热路径
    /// 探测无需 RefCell 借用计数。
    pub feedback: Vec<std::cell::Cell<IcEntry>>,
}

/// 单个属性访问站点的 inline-cache 条目。纯 `Copy` 数据（无 GC 边，
/// 挂在 GC 图外的 `BytecodeModule`）。
///
/// 命中条件（dispatch 快臂）：对象是 plain object、处于 hidden-class
/// 快形态、`shape == 对象 shape 地址` 且 `key == 当前 key 的驻留
/// 指针`。shape 永生 + non-moving ⇒ 地址即身份、条目永不失效；
/// 动态 computed key（不驻留、每次新指针）天然退化为 miss →
/// megamorphic。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IcEntry {
    /// 缓存的 shape 堆地址。`0` = 空槽（未填）；`1` = megamorphic
    /// （该站点见过 ≥3 个 shape，永久放弃，直接走慢路径）。
    pub shape: usize,
    /// 命中时 key 的驻留 `JsString` 指针地址（computed 动态串的
    /// 身份不稳定，靠它挡住"同 shape 不同 key"的错位读写）。
    pub key: usize,
    /// key 在对象 shape entries 中的槽位下标（`slots` 下标）。
    pub slot: u16,
    /// 连续 miss 计数（填充/命中清零；到
    /// [`MEGAMORPHIC_THRESHOLD`] 升 megamorphic）。
    pub misses: u8,
    /// transition 态（StoreIC 属性新增缓存）：写入前对象的 shape 地址
    /// （"触发"shape）。命中 = 对象处于该 shape 且 key 指针匹配 →
    /// 沿既有转移边 `slots.push` + 换 shape，跳过完整插入路径。
    /// `0` = 无；`1` = 该态放弃。与 own 态（`shape`）并存——构造站点
    /// 反复触发 transition，更新站点反复 own 命中。
    pub trans_from: usize,
    /// transition 态的 key 驻留指针（与 `key` 同源，但两态独立填充）。
    pub trans_key: usize,
}

/// 连续 miss 次数达到该值即把站点标记 megamorphic。
pub const MEGAMORPHIC_THRESHOLD: u8 = 3;

#[derive(Debug, Clone, Default)]
pub struct TemplateSite {
    pub cooked: Vec<Option<String>>,
    pub raw: Vec<String>,
}

/// A compiled `try` handler: where to jump on a caught exception, and where to
/// run the `finally` (either may be absent). Resolved at compile time.
#[derive(Debug, Clone, Copy, Default)]
pub struct HandlerSpec {
    /// `catch` clause entry pc, if any.
    pub catch_pc: Option<u16>,
    /// `finally` clause entry pc, if any.
    pub finally_pc: Option<u16>,
}

/// A control-flow jump that leaves `handler_count` active protected regions.
/// The VM discards catch-only handlers and executes each crossed finally before
/// landing at `target_pc`.
#[derive(Debug, Clone, Copy, Default)]
pub struct AbruptJumpSpec {
    pub target_pc: u16,
    pub handler_count: u16,
}

impl BytecodeFunction {
    pub fn new(span: Span, name: impl Into<String>, param_count: u16) -> BytecodeFunction {
        BytecodeFunction {
            span,
            name: name.into(),
            param_count,
            function_length: param_count,
            code: Vec::new(),
            source_map: Vec::new(),
            locals: LocalTable::new(param_count),
            upvalues: Vec::new(),
            upvalue_names: Vec::new(),
            eval_environments: Vec::new(),
            is_arrow: false,
            is_generator: false,
            is_async: false,
            is_strict: false,
            is_simple_params: false,
            is_class_constructor: false,
            is_method: false,
            is_script_main: false,
            handlers: Vec::new(),
            abrupt_jumps: Vec::new(),
            template_sites: Vec::new(),
            prologue_end: 0,
            arguments_object_slot: None,
            function_name_slot: None,
            ic_slots: 0,
            feedback: Vec::new(),
        }
    }

    /// 为一个属性访问站点分配 IC 槽位下标（编译期，阶段 9b）。
    /// 反馈槽同步物化（默认空条目），运行时只读写不增删。
    pub fn alloc_ic(&mut self) -> u16 {
        let slot = self.ic_slots;
        self.ic_slots += 1;
        self.feedback
            .push(std::cell::Cell::new(IcEntry::default()));
        slot
    }

    pub fn emit(&mut self, ins: Instruction) {
        self.code.push(ins);
        self.source_map.push(Span::DUMMY);
    }

    /// Emit an instruction with an explicit source location.
    pub fn emit_at(&mut self, ins: Instruction, span: Span) {
        self.code.push(ins);
        self.source_map.push(span);
    }

    /// Emit a bare (no-operand) instruction.
    pub fn emit_bare(&mut self, op: crate::opcode::Opcode) {
        self.emit(Instruction::bare(op));
    }

    pub fn emit_bare_at(&mut self, op: crate::opcode::Opcode, span: Span) {
        self.emit_at(Instruction::bare(op), span);
    }

    /// Associate unannotated instructions emitted since `start_pc` with
    /// `span`. Nested compiler calls annotate their own instructions first, so
    /// their more precise spans are preserved.
    pub fn annotate_since(&mut self, start_pc: usize, span: Span) {
        for mapped in &mut self.source_map[start_pc..] {
            if mapped.is_dummy() {
                *mapped = span;
            }
        }
    }

    pub fn source_span(&self, pc: usize) -> Span {
        self.source_map.get(pc).copied().unwrap_or(self.span)
    }

    /// Current instruction index — useful to backpatch jump targets.
    pub fn here(&self) -> u16 {
        self.code.len() as u16
    }
}

/// Top-level declarations of a classic Script's `<main>`, gathered so the
/// runtime can run GlobalDeclarationInstantiation (ECMA-262 §19.2) before the
/// body executes. Module bodies and direct-eval bodies do NOT populate this:
/// their top-level bindings are local/module-scoped (a module never leaks to
/// the global object, and a direct eval's declarations enter the CALLER's
/// environment, not the global one).
#[derive(Debug, Default, Clone)]
pub struct GlobalDeclarations {
    /// `var` binding names plus hoisted function-declaration names (a function
    /// is, mechanically, a hoisted global var binding that GDI then overwrites
    /// with the instantiated function value). Created as configurable, writable,
    /// enumerable global-object properties at GDI when absent (value undefined).
    pub var_names: Vec<String>,
    /// Top-level function declarations: (binding name, function-table id).
    /// Pre-instantiated at GDI and installed as global-object properties so a
    /// forward reference resolves to the function value (function hoisting).
    pub functions: Vec<(String, u32)>,
    /// Top-level `let`/`const`/`class` bindings: (name, flavor). Registered as
    /// TDZ cells in `realm.global_lexical` at GDI; finalized by
    /// `InitGlobalLexical` when each declaration's initializer runs.
    pub lexical: Vec<(String, crate::local::BindingKind)>,
}

/// A compiled module: top-level function + nested functions + shared constants.
#[derive(Debug, Default)]
pub struct BytecodeModule {
    /// The source this module was compiled from, retained for runtime reports.
    pub source: Option<Arc<SourceFile>>,
    /// Constant pool shared across all functions in the module.
    pub constants: ConstantPool,
    /// The top-level (script-body) function.
    pub main: BytecodeFunction,
    /// Nested function declarations, in discovery order.
    pub functions: Vec<BytecodeFunction>,
    /// Top-level function declarations initialized during ModuleDeclaration-
    /// Instantiation, before any module body starts evaluating.
    pub module_function_initializers: Vec<(u16, u32)>,
    /// Function declarations created by EvalDeclarationInstantiation in the
    /// caller's VariableEnvironment before an eval body starts executing.
    /// Unlike module initializers, the binding is addressed by name because
    /// sloppy direct eval may extend a runtime-created environment record.
    pub eval_function_initializers: Vec<(String, u32)>,
    /// Literal dynamic-import requests discovered during lowering. The host
    /// preloads these module records without evaluating them. Each entry
    /// carries the import phase and the attributes parsed from a literal
    /// `{ with: { ... } }` options expression, so the host can preload the
    /// correct typed module record (e.g. JSON vs JavaScript) for the same
    /// specifier. Attributes are sorted; source order is not identity.
    pub dynamic_import_requests: Vec<DynamicModuleRequest>,
    /// Top-level var/function/lexical declarations for GlobalDeclaration-
    /// Instantiation. Empty for module and direct-eval bodies.
    pub global_declarations: GlobalDeclarations,
    pub is_module: bool,
    /// Whether this module's `<main>` frame runs in the realm's
    /// GlobalEnvironmentRecord — i.e. its top-level var/function declarations
    /// enter the global object (a classic Script body, a sloppy INDIRECT eval,
    /// or a sloppy DIRECT eval whose caller IS the global environment). This is
    /// `ctx.is_global_body` from the compiler, and it is carried into each
    /// `CallFrame` as `runs_in_global_scope`. That field lets a direct eval
    /// decide if its caller is the global environment by reading a real frame
    /// attribute, instead of the `func_index == 0 && outer_bindings.is_empty()`
    /// heuristic — which cannot tell a Script `<main>` from a Module `<main>`
    /// (both func_index 0, both empty outer bindings) or from a no-locals
    /// ordinary function. Module bodies and strict/function-scoped eval bodies
    /// are `false`.
    pub is_global_body: bool,
}

/// A literal dynamic-import request: specifier + phase + sorted attributes.
///
/// The phase and attributes come from the `import(source, options)` syntax
/// when both `source` and `options` are literal enough to read at compile
/// time. Non-literal dynamic imports are resolved from the runtime specifier by
/// a host-backed Script/module execution instead of appearing in this table.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct DynamicModuleRequest {
    pub specifier: String,
    pub phase: js_syntax::ImportPhase,
    pub attributes: Vec<(String, String)>,
}

impl BytecodeModule {
    pub fn new(constants: ConstantPool, main: BytecodeFunction) -> BytecodeModule {
        BytecodeModule {
            source: None,
            constants,
            main,
            functions: Vec::new(),
            module_function_initializers: Vec::new(),
            eval_function_initializers: Vec::new(),
            dynamic_import_requests: Vec::new(),
            global_declarations: GlobalDeclarations::default(),
            is_module: false,
            is_global_body: false,
        }
    }
}
