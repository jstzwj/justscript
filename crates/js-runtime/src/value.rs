//! JavaScript values.
//!
//! Today [`Value`] is a plain tagged union (`enum ValueData` inside a
//! transparent newtype). A future optimization is **NaN-boxing**: packing
//! pointers, ints and the singleton values into the 51 spare bits of a
//! quiet-NaN `f64` (à la SpiderMonkey / JSC). The public API is shaped so that
//! swap can happen behind the scenes: callers go through [`Value::data`] /
//! the constructors and never match on the raw enum.

use crate::gc::Gc;
use crate::object::{Attribute, JsObject, ObjectData, PropertyDescriptor};
use std::cell::RefCell;
use std::collections::HashMap;
use std::collections::VecDeque;
use std::fmt;
use std::rc::Rc;

/// A shared ECMAScript binding cell, captured by closures and module imports.
///
/// An indirect cell is a read-only view of another binding. This models module
/// import bindings without making the exporting binding itself immutable.
///
/// GC-managed (`Gc<BindingCell>`): cells are the mechanism by which closure
/// cycles form — a cell's value may reference a function whose upvalues
/// include the very same cell — so they must live on the tracing heap.
#[derive(Clone)]
pub struct Cell(Gc<BindingCell>);

/// A declarative Environment Record whose bindings may be introduced at
/// runtime by sloppy direct eval. The record is shared by frames and closures
/// so bindings created after a closure is instantiated are still visible.
#[derive(Clone, Debug)]
pub struct DynamicBinding {
    pub cell: Cell,
    pub deletable: bool,
}

/// GC-managed: a dynamic environment is shared by frames and closures, and
/// its bindings participate in closure reference cycles.
pub type DynamicEnvironment = Gc<HashMap<String, DynamicBinding>>;

pub fn new_dynamic_environment() -> DynamicEnvironment {
    Gc::new(HashMap::new())
}

/// An ECMAScript identifier Reference retained across evaluation of its RHS.
///
/// This is VM-internal state, not a JavaScript value. Compound assignments,
/// updates and destructuring must perform PutValue using the Environment Record
/// selected when the left-hand side was evaluated, even if a getter or direct
/// eval mutates the environment chain before the write occurs.
#[derive(Clone, Debug)]
pub enum BindingReference {
    Declarative {
        cell: Cell,
        strict: bool,
    },
    Object {
        base: Value,
        name: String,
        strict: bool,
    },
    Unresolvable {
        name: String,
        strict: bool,
    },
}

enum BindingCell {
    Direct(RefCell<BindingState>),
    Indirect(Cell),
}

// GC 堆对象:Phase 1a 为空 trace(GC 关闭);Phase 1b 覆盖
// Direct(BindingState.value) 与 Indirect(target)。
impl crate::gc::Trace for BindingCell {
    fn trace(&self, visitor: &mut dyn crate::gc::Visitor) {
        // 完备性契约:Direct 遍历 BindingState.value,Indirect 穿透目标
        // cell —— 遗漏这里等于切断所有局部变量/闭包捕获的可达性(实锤
        // 过的 UAF:存在 local 里的对象被整片误回收)。
        match self {
            BindingCell::Direct(state) => {
                if let Some(value) = &state.borrow().value {
                    visitor.visit_value(value);
                }
            }
            BindingCell::Indirect(target) => visitor.visit_cell(target),
        }
    }
}
impl crate::gc::GcObject for BindingCell {}

struct BindingState {
    value: Option<Value>,
    mutable: bool,
    /// Declarative Environment Record binding [[Strict]]. This is distinct
    /// from the strictness of the Reference performing a write. `const`
    /// bindings set it, while a named function expression's inner immutable
    /// name binding deliberately does not.
    strict: bool,
}

#[derive(Clone, Debug)]
pub enum BindingError {
    Uninitialized,
    Immutable,
    /// Throw an arbitrary completion value (e.g. the TypeError produced by the
    /// strict-mode `arguments.callee` / `arguments.caller` thrower accessor).
    Throw(Value),
}

impl Cell {
    pub fn initialized(value: Value, mutable: bool) -> Self {
        Self(Gc::new(BindingCell::Direct(RefCell::new(BindingState {
            value: Some(value),
            mutable,
            strict: !mutable,
        }))))
    }

    /// Create an initialized immutable binding with an explicit [[Strict]]
    /// bit. Named function-expression bindings use `strict = false`; ordinary
    /// lexical constants and imports use the default strict immutable helper.
    pub fn initialized_immutable(value: Value, strict: bool) -> Self {
        Self(Gc::new(BindingCell::Direct(RefCell::new(BindingState {
            value: Some(value),
            mutable: false,
            strict,
        }))))
    }

    pub fn mutable(value: Value) -> Self {
        Self::initialized(value, true)
    }

    pub fn uninitialized(mutable: bool) -> Self {
        Self(Gc::new(BindingCell::Direct(RefCell::new(BindingState {
            value: None,
            mutable,
            strict: !mutable,
        }))))
    }

    pub fn uninitialized_immutable(strict: bool) -> Self {
        Self(Gc::new(BindingCell::Direct(RefCell::new(BindingState {
            value: None,
            mutable: false,
            strict,
        }))))
    }

    pub fn immutable_import(target: Cell) -> Self {
        Self(Gc::new(BindingCell::Indirect(target)))
    }

    /// 该 cell 的 GC header 指针(标记用)。
    pub(crate) fn header_ptr(&self) -> std::ptr::NonNull<crate::gc::GcHeader> {
        self.0.header_ptr()
    }

    pub fn get(&self) -> Result<Value, BindingError> {
        let guard = self.0.borrow();
        match &*guard {
            BindingCell::Direct(state) => state
                .borrow()
                .value
                .clone()
                .ok_or(BindingError::Uninitialized),
            BindingCell::Indirect(target) => target.get(),
        }
    }

    /// InitializeBinding semantics: write the *first* value into a freshly
    /// created binding — the path that finalizes a `let`/`const` initializer,
    /// a destructuring binding pattern, a parameter, or an import.
    ///
    /// This is **one-shot**: once the binding holds a value, a second
    /// `initialize` is rejected (`Immutable`) rather than silently overwriting.
    /// Reaching an already-initialized cell here would mean the bytecode layer
    /// reused one slot across block scopes or loop iterations instead of
    /// minting a fresh cell for each binding — each `let`/`const` in a nested
    /// block and each `for`/`for-in`/`for-of` iteration must get its own cell,
    /// so a second initialize is a bug to surface, not paper over. `const`
    /// single-assignment is still independently enforced by `set_mutable`
    /// rejecting assignment writes to an immutable cell. Indirect import
    /// bindings are always immutable.
    pub fn initialize(&self, value: Value) -> Result<(), BindingError> {
        let guard = self.0.borrow();
        match &*guard {
            BindingCell::Direct(state) => {
                let mut state = state.borrow_mut();
                if state.value.is_some() {
                    return Err(BindingError::Immutable);
                }
                state.value = Some(value);
                // 写屏障:内层 RefCell 的写入绕过 `Gc::borrow_mut` —— old
                // cell 写入 young 值必须进 remembered set,否则下轮 minor
                // 丢失 old→young 边(local 槽里的迭代器/对象被误回收,
                // 2026-08 for-of 大数组实锤 SEGV 的根因)。
                crate::gc::heap::write_barrier(self.0.header_ptr());
                Ok(())
            }
            BindingCell::Indirect(_) => Err(BindingError::Immutable),
        }
    }

    /// SetMutableBinding semantics: assign to an already-initialized mutable
    /// binding. Uninitialized (TDZ) bindings reject with `Uninitialized`;
    /// immutable bindings (a finalized `const`) reject with `Immutable`.
    pub fn set_mutable(&self, value: Value) -> Result<(), BindingError> {
        self.set_mutable_with_strict(value, false)
    }

    /// SetMutableBinding with the strictness carried by the Reference. An
    /// immutable binding rejects when either the binding's own [[Strict]] bit
    /// or the Reference's strict flag is true; otherwise the assignment is a
    /// silent no-op. This distinction is observable for named function
    /// expression bindings (`function f(){ f = 1 }`), whose [[Strict]] is false.
    pub fn set_mutable_with_strict(
        &self,
        value: Value,
        reference_strict: bool,
    ) -> Result<(), BindingError> {
        let guard = self.0.borrow();
        match &*guard {
            BindingCell::Direct(state) => {
                let mut state = state.borrow_mut();
                if state.value.is_none() {
                    return Err(BindingError::Uninitialized);
                }
                if !state.mutable {
                    return if state.strict || reference_strict {
                        Err(BindingError::Immutable)
                    } else {
                        Ok(())
                    };
                }
                state.value = Some(value);
                // 写屏障:同 initialize —— 内层 RefCell 绕过 Gc::borrow_mut,
                // old cell 的 old→young 边必须显式进 remembered set。
                crate::gc::heap::write_barrier(self.0.header_ptr());
                Ok(())
            }
            BindingCell::Indirect(_) => Err(BindingError::Immutable),
        }
    }

    /// Backwards-compatible alias: callers previously routed both
    /// InitializeBinding and SetMutableBinding through `set`. New code should
    /// call [`initialize`](Self::initialize) or [`set_mutable`](Self::set_mutable)
    /// explicitly so the binding semantics are unambiguous. This resolves to
    /// SetMutableBinding (the assignment path), matching the historical
    /// behavior for the still-migrated call sites.
    pub fn set(&self, value: Value) -> Result<(), BindingError> {
        self.set_mutable(value)
    }

    pub fn is_initialized(&self) -> bool {
        let guard = self.0.borrow();
        match &*guard {
            BindingCell::Direct(state) => state.borrow().value.is_some(),
            BindingCell::Indirect(target) => target.is_initialized(),
        }
    }

    pub fn ptr_eq(left: &Cell, right: &Cell) -> bool {
        let lg = left.0.borrow();
        let rg = right.0.borrow();
        match (&*lg, &*rg) {
            (BindingCell::Indirect(left), _) => Cell::ptr_eq(left, right),
            (_, BindingCell::Indirect(right)) => Cell::ptr_eq(left, right),
            _ => Gc::ptr_eq(&left.0, &right.0),
        }
    }
}

impl fmt::Debug for Cell {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.get() {
            Ok(value) => f.debug_tuple("Cell").field(&value).finish(),
            Err(BindingError::Uninitialized) => f.write_str("Cell(<uninitialized>)"),
            // `Cell::get` never produces Immutable/Throw — those originate only
            // in argument-exotic accessor paths, not from reading a binding cell.
            Err(BindingError::Immutable) | Err(BindingError::Throw(_)) => unreachable!(),
        }
    }
}

/// An opaque, cheaply-clonable JavaScript value.
///
/// `Value` is intentionally a thin wrapper: it clones in O(1) (object handles
/// are refcounted/GC-managed). Equality and type tests go through methods so
/// that the NaN-boxing rewrite doesn't break call sites.
#[derive(Clone)]
pub struct Value {
    data: ValueData,
}

impl Value {
    pub fn new(data: ValueData) -> Value {
        Value { data }
    }
    pub fn data(&self) -> &ValueData {
        &self.data
    }

    // --- constructors ----------------------------------------------------
    pub fn undefined() -> Value {
        Value::new(ValueData::Undefined)
    }
    pub fn null() -> Value {
        Value::new(ValueData::Null)
    }
    pub fn boolean(b: bool) -> Value {
        Value::new(ValueData::Boolean(b))
    }
    pub fn integer(i: i32) -> Value {
        Value::new(ValueData::Integer(i))
    }
    pub fn number(n: f64) -> Value {
        Value::new(ValueData::Number(n))
    }
    pub fn string(s: impl Into<JsString>) -> Value {
        Value::new(ValueData::String(s.into()))
    }
    pub fn symbol(symbol: JsSymbol) -> Value {
        Value::new(ValueData::Symbol(symbol))
    }
    pub fn bigint(value: JsBigInt) -> Value {
        Value::new(ValueData::BigInt(value))
    }
    pub fn object(o: JsObject) -> Value {
        Value::new(ValueData::Object(o))
    }
    pub fn function(f: JsFunction) -> Value {
        // 冗余 object 句柄:在包装前从 JsFunction 取出最终值(proxy/bind 已
        // 先于此处完成对 object 的改写)。
        let object = f.object.clone();
        Value::new(ValueData::Function(Gc::new(f), object))
    }
    pub fn generator(g: Gc<GeneratorState>) -> Value {
        Value::generator_with_object(g, ObjectData::new_handle())
    }
    pub fn generator_with_object(g: Gc<GeneratorState>, object: JsObject) -> Value {
        Value::new(ValueData::Generator(g, object))
    }

    // --- type tests ------------------------------------------------------
    pub fn is_undefined(&self) -> bool {
        matches!(self.data, ValueData::Undefined)
    }
    pub fn is_null(&self) -> bool {
        matches!(self.data, ValueData::Null)
    }
    pub fn is_nullish(&self) -> bool {
        self.is_null() || self.is_undefined()
    }
    pub fn is_object(&self) -> bool {
        matches!(
            self.data,
            ValueData::Object(_) | ValueData::Function(..) | ValueData::Generator(_, _)
        )
    }
    /// ECMAScript `ToBoolean`. This conversion never invokes user code.
    pub fn to_boolean(&self) -> bool {
        match &self.data {
            ValueData::Undefined | ValueData::Null => false,
            ValueData::Boolean(value) => *value,
            ValueData::Integer(value) => *value != 0,
            ValueData::Number(value) => *value != 0.0 && !value.is_nan(),
            ValueData::String(value) => !value.is_empty(),
            ValueData::BigInt(value) => value.0 != "0",
            ValueData::Symbol(_)
            | ValueData::Object(_)
            | ValueData::Function(..)
            | ValueData::Generator(_, _) => true,
        }
    }
    pub fn is_function(&self) -> bool {
        matches!(self.data, ValueData::Function(..))
    }
    pub fn as_function(&self) -> Option<crate::gc::GcRef<'_, JsFunction>> {
        match &self.data {
            ValueData::Function(f, _) => Some(f.borrow()),
            _ => None,
        }
    }
    /// 借用可变的函数闭包。GC 模型下函数是共享对象,修改对所有引用可见
    /// (旧 `Rc::make_mut` 的 COW 克隆语义已被移除;独占性由 RefCell 运行
    /// 时检查兜底 —— 该方法只在函数创建/初始化路径使用)。
    pub fn as_function_mut(&self) -> Option<crate::gc::GcRefMut<'_, JsFunction>> {
        match &self.data {
            ValueData::Function(f, _) => Some(f.borrow_mut()),
            _ => None,
        }
    }

    pub fn is_generator(&self) -> bool {
        matches!(self.data, ValueData::Generator(_, _))
    }

    pub fn as_generator(&self) -> Option<&Gc<GeneratorState>> {
        match &self.data {
            ValueData::Generator(g, _) => Some(g),
            _ => None,
        }
    }

    /// Return the standard Error brand, or a legacy/user object's own string
    /// `.name`. Used by the runtime conformance runner to classify
    /// `negative: { type: <Name> }` expectations without requiring standard
    /// errors to duplicate `%XxxErrorPrototype%.name` on every instance.
    pub fn error_name(&self) -> Option<String> {
        let obj = match &self.data {
            ValueData::Object(o) => o,
            _ => return None,
        };
        let b = obj.borrow();
        if b.class.ends_with("Error") {
            return Some(b.class.to_string());
        }
        match b.properties.get("name")? {
            crate::object::PropertyDescriptor::Data { value, .. } => match &value.data {
                ValueData::String(s) => Some(s.as_str().to_string()),
                _ => None,
            },
            _ => None,
        }
    }
}

impl std::fmt::Debug for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.data {
            ValueData::Undefined => f.write_str("Undefined"),
            ValueData::Null => f.write_str("Null"),
            ValueData::Boolean(value) => f.debug_tuple("Boolean").field(value).finish(),
            ValueData::Integer(value) => f.debug_tuple("Integer").field(value).finish(),
            ValueData::Number(value) => f.debug_tuple("Number").field(value).finish(),
            ValueData::String(value) => f.debug_tuple("String").field(value).finish(),
            ValueData::Symbol(value) => f.debug_tuple("Symbol").field(value).finish(),
            ValueData::BigInt(value) => f.debug_tuple("BigInt").field(value).finish(),
            ValueData::Object(object) => f
                .debug_struct("Object")
                .field("class", &object.borrow().class)
                .finish_non_exhaustive(),
            ValueData::Function(function, _) => f
                .debug_struct("Function")
                .field("name", &function.borrow().name)
                .finish_non_exhaustive(),
            ValueData::Generator(generator, _) => {
                let generator = generator.borrow();
                f.debug_struct("Generator")
                    .field("done", &generator.done)
                    .field("async", &generator.is_async)
                    .finish_non_exhaustive()
            }
        }
    }
}

impl Default for Value {
    fn default() -> Value {
        Value::undefined()
    }
}

/// The concrete payload of a [`Value`].
///
/// TODO(future): replace `Value { data: ValueData }` with a NaN-boxed `u64`.
#[derive(Clone, Debug)]
pub enum ValueData {
    Undefined,
    Null,
    Boolean(bool),
    /// A small integer. Kept separate from `Number` so the interpreter can
    /// skip floating-point math for the common case.
    Integer(i32),
    Number(f64),
    String(JsString),
    Symbol(JsSymbol),
    BigInt(JsBigInt),
    Object(JsObject),
    /// A callable function. For bytecode functions, [`JsFunction::id`] is the
    /// index used by the VM's function table (0 = top-level `<main>`).
    /// 注意:object 句柄与 `JsFunction.object` **冗余镜像**。两者指向同一个
    /// `GcBox<ObjectData>`,使 `obj_as_object` 能在无 Ref guard 的情况下返回
    /// `&JsObject`(供 ~185 处调用点零摩擦)。安全前提:`JsFunction.object`
    /// 仅在 `Value::function` 包装**之前**可能被改写(proxy / bind 路径),
    /// 之后冻结 —— 见 value.rs `Value::function`。
    Function(Gc<JsFunction>, JsObject),
    /// A generator object. The first field is its suspended execution state;
    /// the second is its ordinary object identity, which owns properties and
    /// `[[Prototype]]` independently of the resumable frame.
    Generator(Gc<GeneratorState>, JsObject),
}

/// The suspended state of a generator: the pieces of a call frame that persist
/// between `.next()` calls. Lives in `js-runtime` (no `js-vm` types) so it can
/// be a `Value` variant; the VM converts to/from its `CallFrame` on resume.
#[derive(Debug)]
pub struct GeneratorState {
    /// Realm Record of the generator function. Resumption may happen from a
    /// different realm or a later execution, so the suspended execution
    /// context retains this independently of graph/code identity.
    pub realm_id: crate::code::RealmId,
    /// The Module Record instance this generator was born in (`None` for a
    /// generator created from Script/eval code, which has no Module Record).
    /// Stable identity for the instance — NOT a graph slot (the graph is gone
    /// by the time a generator is resumed across executions); the VM resolves
    /// it to the current graph slot at checkout. See `crate::code::ModuleInstanceId`.
    pub module_instance: Option<crate::code::ModuleInstanceId>,
    /// Stable, store-scoped identity of the defining bytecode. Identifies
    /// bytecode ONLY, never a module instance / realm / graph slot.
    pub code: crate::code::CodeId,
    pub func_index: u32,
    pub pc: usize,
    pub locals: Vec<Cell>,
    pub stack: Vec<Value>,
    /// Original call arguments, retained so the arguments exotic object can be
    /// rebuilt when a generator frame is checked out (the live object is not
    /// itself serialised across suspension).
    pub arguments: Vec<Value>,
    pub upvalues: Vec<Cell>,
    /// This invocation's extensible VariableEnvironment plus the captured
    /// outer chain, innermost first. Sloppy direct eval adds bindings here.
    pub dynamic_environment: DynamicEnvironment,
    pub outer_dynamic_environments: Vec<DynamicEnvironment>,
    /// Object Environment Records captured at generator creation.
    pub with_environments: Vec<Value>,
    /// Prepared identifier References that are live across a suspension in the
    /// RHS of an assignment/update expression.
    pub binding_references: HashMap<u16, BindingReference>,
    /// Most recent non-empty ECMAScript statement completion value. This VM
    /// control state survives suspension independently of the operand stack.
    pub statement_completion: Option<Value>,
    pub private_brands: HashMap<u32, u64>,
    pub private_environment_stack: Vec<HashMap<u32, u64>>,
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
pub struct GeneratorTryState {
    pub catch_pc: Option<u16>,
    pub finally_pc: Option<u16>,
}

/// A JavaScript function value.
///
/// `id` is an opaque handle resolved by whichever backend executes the call.
/// For the interpreter it indexes into the [`js_bytecode::BytecodeModule`]
/// function table; native builtins use the `Native` variant instead.
///
/// `upvalues` are the captured local-variable cells from the function's
/// defining environment (closures), and `this_cell` optionally captures the
/// enclosing `this` for arrow functions (which have no own `this`).
#[derive(Clone, Debug)]
pub struct JsFunction {
    pub name: String,
    /// Ordinary object state carried by every callable. Keeping this handle on
    /// the function value gives functions stable object identity and lets
    /// property operations use the same descriptor machinery as objects.
    pub object: JsObject,
    /// The Module Record instance this function was born in (`None` for a
    /// function declared in Script/eval code, which has no Module Record).
    /// Stable identity for the instance — NOT a graph slot (the graph is gone
    /// once the function escapes to a later execution); the VM resolves it to
    /// the current graph slot at the call boundary. See
    /// `crate::code::ModuleInstanceId`.
    pub module_instance: Option<crate::code::ModuleInstanceId>,
    /// Stable, store-scoped identity of the defining *bytecode* (registered in
    /// the engine's `CodeStore`). Resolves the function's bytecode across
    /// executions — the key that lets a helper declared in one Script be called
    /// from a later Script/Module. Identifies bytecode ONLY, never a module
    /// instance / realm / graph slot.
    pub code: crate::code::CodeId,
    pub id: u32,
    pub param_count: u16,
    pub upvalues: Vec<Cell>,
    /// Declarative Environment Records visible at function creation,
    /// innermost first. A fresh own record is created for each invocation.
    pub dynamic_environments: Vec<DynamicEnvironment>,
    /// Object Environment Records captured at function creation.
    pub with_environments: Vec<Value>,
    /// For arrow functions: the lexically captured `this`. `None` for ordinary
    /// functions (which get `this` from their call site).
    pub this_cell: Option<Cell>,
    /// Lexically captured `new.target` for arrow functions. Ordinary functions
    /// receive a fresh value from their own [[Call]]/[[Construct]].
    pub lexical_new_target: Option<Box<Value>>,
    /// Constructor environment captured by an arrow containing `super()`.
    /// This survives after the defining constructor frame has returned, just
    /// like the arrow's lexical `this` cell and `new.target`.
    pub lexical_constructor: Option<Box<Value>>,
    /// Index into the VM's native-function table, if this is a builtin (e.g.
    /// generator `.next`). `None` for bytecode functions.
    pub native: Option<u16>,
    /// For native generator methods: the generator this `.next`/`.return`/
    /// `.throw` was extracted from. `None` for ordinary calls.
    pub bound_generator: Option<Gc<GeneratorState>>,
    /// Host/native functions may retain one object as internal bound state
    /// (currently Promise resolving functions).
    pub bound_object: Option<JsObject>,
    /// Shared CreateResolvingFunctions "already resolved" flag for a Promise
    /// resolving-function pair: the first invocation of either member sets
    /// it, making every later call a no-op — including a reject that follows
    /// resolve-with-thenable while the promise is still pending.
    pub promise_resolving: Option<std::rc::Rc<std::cell::RefCell<bool>>>,
    /// Internal closure state for a Promise.all resolve-element function.
    pub promise_all_resolve: Option<crate::object::PromiseAllResolveElement>,
    /// Internal closure state for a Promise.allSettled resolve/reject-element
    /// function.
    pub promise_all_settled: Option<crate::object::PromiseAllSettledElement>,
    /// Internal closure state for a Promise.any reject-element function.
    pub promise_any: Option<crate::object::PromiseAnyElement>,
    /// Internal closure state for a Promise.allKeyed/allSettledKeyed
    /// resolve/reject-element function (PerformPromiseAllKeyed).
    pub promise_all_keyed: Option<crate::object::PromiseAllKeyedElement>,
    /// Internal continuation state for an `Array.fromAsync` resume element.
    pub from_async: Option<crate::object::FromAsyncElement>,
    /// Bound-function internal slots.
    pub bound_target: Option<Box<Value>>,
    pub bound_this: Option<Box<Value>>,
    pub bound_args: Vec<Value>,
    /// Constructor referenced by `extends`, evaluated when the class is defined.
    pub superclass: Option<Box<Value>>,
    /// ECMAScript method [[HomeObject]]. `super` resolves through this object's
    /// prototype while retaining the call-time `this` as the receiver.
    pub home_object: Option<Box<Value>>,
    pub reject_eval_arguments: bool,
    /// Hidden closure that evaluates this class's instance field definitions.
    pub instance_initializer: Option<Box<Value>>,
    /// Computed class element keys evaluated once per class definition. The
    /// constructor and its hidden initializers share this table.
    pub class_field_keys: Rc<RefCell<Vec<Value>>>,
    /// Runtime private environments captured by this closure, keyed by the
    /// class constructor's bytecode id in this function's module.
    pub private_brands: HashMap<u32, u64>,
    /// `true` for `function*` — calling it produces a generator object.
    pub is_generator: bool,
    /// Realm intrinsic used by GetPrototypeFromConstructor when this generator
    /// function's public `.prototype` value is not an object. Stored on the
    /// closure so a function called from another realm still uses the realm in
    /// which it was created.
    pub generator_default_proto: Option<JsObject>,
    /// Whether the function has an ECMAScript [[Construct]] internal method.
    /// Callability and constructability are independent (arrows, methods,
    /// generators and most native functions are callable but not constructors).
    pub is_constructor: bool,
}

impl JsFunction {
    pub fn new(name: impl Into<String>, id: u32, param_count: u16) -> JsFunction {
        Self::new_with_length(name, id, param_count, param_count)
    }

    pub fn new_with_length(
        name: impl Into<String>,
        id: u32,
        param_count: u16,
        function_length: u16,
    ) -> JsFunction {
        let name = name.into();
        let object = ObjectData::new_handle();
        {
            let mut data = object.borrow_mut();
            data.class = "Function";
            data.callable = true;
            data.insert_string_property(
                "length".into(),
                PropertyDescriptor::Data {
                    value: Value::integer(i32::from(function_length)),
                    attr: Attribute {
                        writable: false,
                        enumerable: false,
                        configurable: true,
                    },
                },
            );
            data.insert_string_property(
                "name".into(),
                PropertyDescriptor::Data {
                    value: Value::string(name.clone()),
                    attr: Attribute {
                        writable: false,
                        enumerable: false,
                        configurable: true,
                    },
                },
            );
            data.insert_string_property(
                "prototype".into(),
                PropertyDescriptor::Data {
                    value: Value::object(ObjectData::new_handle()),
                    attr: Attribute {
                        writable: true,
                        enumerable: false,
                        configurable: false,
                    },
                },
            );
        }
        JsFunction {
            name,
            object,
            module_instance: None,
            code: crate::code::CodeId::NULL,
            id,
            param_count,
            upvalues: Vec::new(),
            dynamic_environments: Vec::new(),
            with_environments: Vec::new(),
            this_cell: None,
            lexical_new_target: None,
            lexical_constructor: None,
            native: None,
            bound_generator: None,
            bound_object: None,
            promise_resolving: None,
            promise_all_resolve: None,
            promise_all_settled: None,
            promise_any: None,
            promise_all_keyed: None,
            from_async: None,
            bound_target: None,
            bound_this: None,
            bound_args: Vec::new(),
            superclass: None,
            home_object: None,
            reject_eval_arguments: false,
            instance_initializer: None,
            class_field_keys: Rc::new(RefCell::new(Vec::new())),
            private_brands: HashMap::new(),
            is_generator: false,
            generator_default_proto: None,
            is_constructor: false,
        }
    }
}

// --- string / symbol / bigint --------------------------------------------

pub use js_syntax::Utf16String as JsString;

/// A unique Symbol value. Identity is by address (the `Arc` pointer), matching
/// the spec's "distinct symbol" semantics.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct JsSymbol {
    pub id: u64,
    pub description: Option<String>,
}

impl JsSymbol {
    pub fn new(description: Option<String>) -> JsSymbol {
        use std::sync::atomic::{AtomicU64, Ordering};
        // Keep dynamically allocated identities disjoint from the fixed
        // well-known-symbol range below.
        static NEXT_ID: AtomicU64 = AtomicU64::new(1 << 16);
        JsSymbol {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            description,
        }
    }

    pub fn registered(description: String) -> JsSymbol {
        JsSymbol::new(Some(description))
    }

    pub fn to_string_tag() -> JsSymbol {
        JsSymbol {
            id: 1,
            description: Some("Symbol.toStringTag".into()),
        }
    }

    pub fn iterator() -> JsSymbol {
        JsSymbol {
            id: 2,
            description: Some("Symbol.iterator".into()),
        }
    }

    pub fn async_iterator() -> JsSymbol {
        JsSymbol {
            id: 3,
            description: Some("Symbol.asyncIterator".into()),
        }
    }

    pub fn to_primitive() -> JsSymbol {
        JsSymbol {
            id: 4,
            description: Some("Symbol.toPrimitive".into()),
        }
    }

    pub fn unscopables() -> JsSymbol {
        JsSymbol {
            id: 5,
            description: Some("Symbol.unscopables".into()),
        }
    }

    pub fn dispose() -> JsSymbol {
        JsSymbol {
            id: 6,
            description: Some("Symbol.dispose".into()),
        }
    }

    pub fn async_dispose() -> JsSymbol {
        JsSymbol {
            id: 7,
            description: Some("Symbol.asyncDispose".into()),
        }
    }

    pub fn has_instance() -> JsSymbol {
        JsSymbol {
            id: 8,
            description: Some("Symbol.hasInstance".into()),
        }
    }

    pub fn species() -> JsSymbol {
        JsSymbol {
            id: 9,
            description: Some("Symbol.species".into()),
        }
    }

    pub fn is_concat_spreadable() -> JsSymbol {
        JsSymbol {
            id: 10,
            description: Some("Symbol.isConcatSpreadable".into()),
        }
    }

    pub fn r#match() -> JsSymbol {
        JsSymbol {
            id: 11,
            description: Some("Symbol.match".into()),
        }
    }

    pub fn match_all() -> JsSymbol {
        JsSymbol {
            id: 12,
            description: Some("Symbol.matchAll".into()),
        }
    }

    pub fn replace() -> JsSymbol {
        JsSymbol {
            id: 13,
            description: Some("Symbol.replace".into()),
        }
    }

    pub fn search() -> JsSymbol {
        JsSymbol {
            id: 14,
            description: Some("Symbol.search".into()),
        }
    }

    pub fn split() -> JsSymbol {
        JsSymbol {
            id: 15,
            description: Some("Symbol.split".into()),
        }
    }
}

/// ECMA-262 §11.2 `StrWhiteSpace` predicate (the union of `WhiteSpace`
/// §11.2 and `LineTerminator` §11.3): the characters `StringToNumber`
/// (§7.1.4.1.1) and `StringToBigInt` (§7.1.4.1.2) trim from both ends.
///
/// Deliberately EXCLUDES `U+0085` (NEL): it is in the Unicode `White_Space`
/// property — which Rust's `char::is_whitespace` accepts — but it is NOT a
/// member of either ECMAScript production, so `Number("\u{0085}")` is `NaN`
/// (not `+0`). Includes `U+FEFF` (ZWNBSP / BOM), which IS a `<WhiteSpace>`
/// production member but is absent from Unicode `White_Space`.
pub fn is_str_white_space(c: char) -> bool {
    matches!(
        c,
        // LineTerminator: LF, CR, LS, PS
        '\u{000A}' | '\u{000D}' | '\u{2028}' | '\u{2029}'
        // WhiteSpace <TAB>, <VT>, <FF>, <SP>
        | '\u{0009}' | '\u{000B}' | '\u{000C}' | '\u{0020}'
        // <NBSP> and <ZWNBSP> (BOM)
        | '\u{00A0}' | '\u{FEFF}'
        // <USP> — the Unicode "Space_Separator" (Zs) code points
        | '\u{1680}' | '\u{202F}' | '\u{205F}' | '\u{3000}'
    ) || ('\u{2000}'..='\u{200A}').contains(&c)
}

/// An arbitrary-precision integer.
#[derive(Clone, Debug, Default, Eq, Hash, PartialEq)]
pub struct JsBigInt(pub String);

impl JsBigInt {
    /// The mathematical value modulo 2^64, used by BigInt typed-array stores.
    pub fn low_u64(&self) -> u64 {
        let (negative, digits) = self
            .0
            .strip_prefix('-')
            .map_or((false, self.0.as_str()), |digits| (true, digits));
        let magnitude = digits.bytes().fold(0u64, |acc, digit| {
            acc.wrapping_mul(10)
                .wrapping_add((digit.saturating_sub(b'0')) as u64)
        });
        if negative {
            magnitude.wrapping_neg()
        } else {
            magnitude
        }
    }

    pub fn from_i64(n: i64) -> JsBigInt {
        JsBigInt(n.to_string())
    }

    /// Parse an already-validated ECMAScript BigInt literal into an exact,
    /// radix-independent decimal representation.
    pub fn from_literal(raw: &str) -> JsBigInt {
        let cleaned = raw.strip_suffix('n').unwrap_or(raw).replace('_', "");
        let (radix, digits) = if let Some(digits) = cleaned
            .strip_prefix("0x")
            .or_else(|| cleaned.strip_prefix("0X"))
        {
            (16, digits)
        } else if let Some(digits) = cleaned
            .strip_prefix("0o")
            .or_else(|| cleaned.strip_prefix("0O"))
        {
            (8, digits)
        } else if let Some(digits) = cleaned
            .strip_prefix("0b")
            .or_else(|| cleaned.strip_prefix("0B"))
        {
            (2, digits)
        } else {
            (10, cleaned.as_str())
        };

        let mut decimal = vec![0u8];
        for digit in digits.chars() {
            let value = digit
                .to_digit(radix)
                .expect("BigInt literal must be validated before compilation");
            let mut carry = value;
            for place in &mut decimal {
                let next = u32::from(*place) * radix + carry;
                *place = (next % 10) as u8;
                carry = next / 10;
            }
            while carry != 0 {
                decimal.push((carry % 10) as u8);
                carry /= 10;
            }
        }
        while decimal.len() > 1 && decimal.last() == Some(&0) {
            decimal.pop();
        }
        JsBigInt(
            decimal
                .into_iter()
                .rev()
                .map(|digit| char::from(b'0' + digit))
                .collect(),
        )
    }

    /// StringToBigInt (ECMA-262 §7.1.4.1.2): parse a `StringNumericLiteral` to
    /// an exact BigInt. Accepts leading/trailing whitespace and the
    /// `0x`/`0o`/`0b`/decimal integer forms. A leading `+`/`-` sign is part of
    /// the `StrDecimalLiteral` production ONLY — the
    /// Hex/Octal/BinaryIntegerLiteral productions take no sign — so a signed
    /// `"+0x.."`/`"-0o.."` is NOT a BigInt string (→ `None`, matching V8).
    /// Returns `None` for any other input (the spec's NaN outcome), including a
    /// sign with no following digits, a bare `"-"`, or `"1e0"` (exponent syntax
    /// is not an integer literal). An empty/whitespace-only string parses to
    /// `0n`.
    pub fn parse(text: &str) -> Option<JsBigInt> {
        // StringToBigInt trims the same §11.2 `StrWhiteSpace` as StringToNumber
        // (WhiteSpace ∪ LineTerminator), which Rust's `str::trim` over-accepts
        // (it admits U+0085) and under-accepts (it leaves U+FEFF).
        let t = text.trim_matches(is_str_white_space);
        if t.is_empty() {
            return Some(Self::zero());
        }
        let (signed, neg, body) = match t.as_bytes().first() {
            Some(b'-') => (true, true, &t[1..]),
            Some(b'+') => (true, false, &t[1..]),
            _ => (false, false, t),
        };
        if body.is_empty() {
            return None;
        }
        let mag = if let Some(d) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
            if signed {
                return None;
            }
            Self::parse_radix(d, 16)?
        } else if let Some(d) = body.strip_prefix("0o").or_else(|| body.strip_prefix("0O")) {
            if signed {
                return None;
            }
            Self::parse_radix(d, 8)?
        } else if let Some(d) = body.strip_prefix("0b").or_else(|| body.strip_prefix("0B")) {
            if signed {
                return None;
            }
            Self::parse_radix(d, 2)?
        } else if body.bytes().all(|b| b.is_ascii_digit()) {
            body.to_string()
        } else {
            return None;
        };
        Some(Self::with_sign(mag, neg))
    }

    /// Convert a run of `digits` in `radix` to a normalized non-negative
    /// decimal magnitude string. Returns `None` on any digit outside the radix
    /// or an empty body. Shared by `parse` and the compiler's `from_literal`.
    fn parse_radix(digits: &str, radix: u32) -> Option<String> {
        if digits.is_empty() {
            return None;
        }
        let mut decimal = vec![0u8];
        for c in digits.chars() {
            let value = c.to_digit(radix)?;
            let mut carry = value;
            for place in &mut decimal {
                let next = u32::from(*place) * radix + carry;
                *place = (next % 10) as u8;
                carry = next / 10;
            }
            while carry != 0 {
                decimal.push((carry % 10) as u8);
                carry /= 10;
            }
        }
        while decimal.len() > 1 && decimal.last() == Some(&0) {
            decimal.pop();
        }
        Some(
            decimal
                .into_iter()
                .rev()
                .map(|d| char::from(b'0' + d))
                .collect(),
        )
    }

    // ---- arithmetic (the inner String is a normalized signed decimal: "0",
    // or "-" + magnitude with no leading zeros) -----------------------------

    pub fn zero() -> Self {
        JsBigInt("0".into())
    }

    pub fn is_zero(&self) -> bool {
        self.0 == "0"
    }
    pub fn is_negative(&self) -> bool {
        self.0.starts_with('-')
    }
    /// The magnitude as a non-negative decimal string (no sign, no leading
    /// zeros except `"0"`).
    pub fn magnitude_str(&self) -> &str {
        self.0.strip_prefix('-').unwrap_or(&self.0)
    }

    pub fn abs(&self) -> Self {
        JsBigInt(self.magnitude_str().to_string())
    }
    pub fn negated(&self) -> Self {
        if self.is_zero() {
            JsBigInt::zero()
        } else if self.is_negative() {
            JsBigInt(self.magnitude_str().to_string())
        } else {
            JsBigInt(format!("-{}", self.0))
        }
    }

    /// Attach a sign to a magnitude string, normalizing away "-0" and leading
    /// zeros (so every arithmetic result is canonical).
    fn with_sign(mag: String, neg: bool) -> JsBigInt {
        let mag = mag.trim_start_matches('0');
        if mag.is_empty() {
            JsBigInt::zero()
        } else if neg {
            JsBigInt(format!("-{mag}"))
        } else {
            JsBigInt(mag.to_string())
        }
    }

    /// Compare two non-negative decimal magnitude strings by numeric value.
    fn cmp_mag(a: &str, b: &str) -> std::cmp::Ordering {
        let a = a.trim_start_matches('0');
        let b = b.trim_start_matches('0');
        match a.len().cmp(&b.len()) {
            std::cmp::Ordering::Equal => a.cmp(b),
            ord => ord,
        }
    }

    /// Signed comparison (`self` minus `other`).
    pub fn cmp_signed(&self, other: &JsBigInt) -> std::cmp::Ordering {
        let mag = Self::cmp_mag(self.magnitude_str(), other.magnitude_str());
        match (self.is_negative(), other.is_negative()) {
            (false, false) => mag,
            (true, true) => mag.reverse(),
            (false, true) => std::cmp::Ordering::Greater,
            (true, false) => std::cmp::Ordering::Less,
        }
    }

    /// Magnitude add of two non-negative digit strings → non-negative sum.
    fn add_mag(a: &str, b: &str) -> String {
        let a: Vec<u8> = a.bytes().map(|c| c - b'0').collect();
        let b: Vec<u8> = b.bytes().map(|c| c - b'0').collect();
        let mut out = Vec::with_capacity(a.len().max(b.len()) + 1);
        let (mut i, mut j, mut carry) = (a.len() as isize - 1, b.len() as isize - 1, 0u8);
        while i >= 0 || j >= 0 || carry > 0 {
            let da = if i >= 0 { a[i as usize] } else { 0 };
            let db = if j >= 0 { b[j as usize] } else { 0 };
            let s = da + db + carry;
            out.push(s % 10);
            carry = s / 10;
            i -= 1;
            j -= 1;
        }
        out.iter().rev().map(|d| (b'0' + d) as char).collect()
    }

    /// Magnitude subtract `b` from `a` (assumes `a >= b`, both non-negative).
    fn sub_mag(a: &str, b: &str) -> String {
        let a: Vec<u8> = a.bytes().map(|c| c - b'0').collect();
        let b: Vec<u8> = b.bytes().map(|c| c - b'0').collect();
        let mut out = Vec::with_capacity(a.len());
        let (mut i, mut j, mut borrow) = (a.len() as isize - 1, b.len() as isize - 1, 0i32);
        while i >= 0 {
            let da = a[i as usize] as i32;
            let db = if j >= 0 { b[j as usize] as i32 } else { 0 };
            let mut d = da - db - borrow;
            if d < 0 {
                d += 10;
                borrow = 1;
            } else {
                borrow = 0;
            }
            out.push(d as u8);
            i -= 1;
            j -= 1;
        }
        while out.len() > 1 && *out.last().unwrap() == 0 {
            out.pop();
        }
        out.iter().rev().map(|d| (b'0' + d) as char).collect()
    }

    pub fn add(&self, other: &JsBigInt) -> JsBigInt {
        if self.is_negative() == other.is_negative() {
            Self::with_sign(
                Self::add_mag(self.magnitude_str(), other.magnitude_str()),
                self.is_negative(),
            )
        } else {
            let (am, bm) = (self.magnitude_str(), other.magnitude_str());
            match Self::cmp_mag(am, bm) {
                std::cmp::Ordering::Equal => JsBigInt::zero(),
                std::cmp::Ordering::Greater => {
                    Self::with_sign(Self::sub_mag(am, bm), self.is_negative())
                }
                std::cmp::Ordering::Less => {
                    Self::with_sign(Self::sub_mag(bm, am), other.is_negative())
                }
            }
        }
    }

    pub fn sub(&self, other: &JsBigInt) -> JsBigInt {
        self.add(&other.negated())
    }

    fn mul_mag(a: &str, b: &str) -> String {
        if Self::cmp_mag(a, "0") == std::cmp::Ordering::Equal
            || Self::cmp_mag(b, "0") == std::cmp::Ordering::Equal
        {
            return "0".to_string();
        }
        let a: Vec<u8> = a.bytes().map(|c| c - b'0').collect();
        let b: Vec<u8> = b.bytes().map(|c| c - b'0').collect();
        let mut prod = vec![0u32; a.len() + b.len()];
        for i in (0..a.len()).rev() {
            let mut carry = 0u32;
            for j in (0..b.len()).rev() {
                let p = prod[i + j + 1] + a[i] as u32 * b[j] as u32 + carry;
                prod[i + j + 1] = p % 10;
                carry = p / 10;
            }
            prod[i] += carry;
        }
        let s: String = prod.iter().map(|&d| (b'0' + d as u8) as char).collect();
        s.trim_start_matches('0').to_string()
    }

    pub fn mul(&self, other: &JsBigInt) -> JsBigInt {
        Self::with_sign(
            Self::mul_mag(self.magnitude_str(), other.magnitude_str()),
            self.is_negative() != other.is_negative(),
        )
    }

    /// Quotient and remainder, truncated toward ZERO (ECMA-262 BigInt `/` and
    /// `%`); the remainder takes the sign of the dividend. Returns `None` for a
    /// zero divisor (the caller raises a RangeError).
    pub fn div_rem(&self, other: &JsBigInt) -> Option<(JsBigInt, JsBigInt)> {
        if other.is_zero() {
            return None;
        }
        let (q_mag, r_mag) = Self::divrem_mag(self.magnitude_str(), other.magnitude_str());
        let q = Self::with_sign(q_mag, self.is_negative() != other.is_negative());
        let r = Self::with_sign(r_mag, self.is_negative());
        Some((q, r))
    }

    /// Schoolbook long division of two non-negative magnitude strings.
    fn divrem_mag(a: &str, b: &str) -> (String, String) {
        if Self::cmp_mag(b, "1") == std::cmp::Ordering::Equal {
            return (a.to_string(), "0".to_string());
        }
        let mut rem = String::new();
        let mut quo = String::new();
        for ch in a.chars() {
            rem.push(ch);
            rem = rem.trim_start_matches('0').to_string();
            if rem.is_empty() {
                rem = "0".to_string();
            }
            let mut qdigit = 0u8;
            let mut prod = "0".to_string();
            for cand in 1u8..=9 {
                let p = Self::mul_mag(b, &cand.to_string());
                if Self::cmp_mag(&p, &rem) != std::cmp::Ordering::Greater {
                    qdigit = cand;
                    prod = p;
                } else {
                    break;
                }
            }
            quo.push((b'0' + qdigit) as char);
            rem = Self::sub_mag(&rem, &prod);
            if rem.is_empty() {
                rem = "0".to_string();
            }
        }
        let quo = quo.trim_start_matches('0').to_string();
        (if quo.is_empty() { "0".to_string() } else { quo }, rem)
    }

    /// `self ** exp`. Returns `None` for a negative exponent (the caller raises
    /// a RangeError); a huge exponent that does not fit a `u64` also yields
    /// `None`.
    pub fn pow(&self, exp: &JsBigInt) -> Option<JsBigInt> {
        if exp.is_negative() {
            return None;
        }
        let mut k: u64 = exp.magnitude_str().parse().ok()?;
        let mut result = JsBigInt("1".into());
        let mut base = self.clone();
        while k > 0 {
            if k & 1 == 1 {
                result = result.mul(&base);
            }
            k >>= 1;
            if k > 0 {
                base = base.mul(&base);
            }
        }
        Some(result)
    }

    /// Lossy conversion to `f64` (the value of `Number(bigint)`): huge
    /// magnitudes saturate to ±Infinity, matching IEEE-754 rounding.
    pub fn to_f64(&self) -> f64 {
        self.0.parse::<f64>().unwrap_or_else(|_| {
            if self.is_negative() {
                f64::NEG_INFINITY
            } else {
                f64::INFINITY
            }
        })
    }

    /// Radix string representation (ECMA-262 §6.1.6.2.23 /
    /// `BigInt.prototype.toString` radix algorithm) for an integer radix in
    /// `2..=36`. Pure integer arithmetic on the decimal magnitude — it NEVER
    /// goes through `f64`, so values far beyond `Number.MAX_SAFE_INTEGER` render
    /// exactly. Letters `a`-`z` are the digits 10-35; a negative value is
    /// prefixed with `-`; `0` renders as `"0"`. The caller validates the radix.
    pub fn to_radix(&self, radix: u32) -> String {
        debug_assert!((2..=36).contains(&radix));
        if self.is_zero() {
            return "0".to_string();
        }
        let negative = self.is_negative();
        let mut magnitude = self.abs();
        let divisor = JsBigInt::from_i64(i64::from(radix));
        let mut digits: Vec<u32> = Vec::new();
        while !magnitude.is_zero() {
            // divisor ∈ 2..=36 (never zero) → div_rem always Some; the
            // remainder is non-negative (magnitude ≥ 0) and strictly < radix.
            let (quotient, remainder) = magnitude.div_rem(&divisor).unwrap();
            digits.push(remainder.magnitude_str().parse().unwrap_or(0));
            magnitude = quotient;
        }
        let mut s: String = digits
            .iter()
            .rev()
            .map(|&d| char::from_digit(d, radix).unwrap_or('?'))
            .collect();
        if negative {
            s.insert(0, '-');
        }
        s
    }

    // ---- bitwise (two's complement of arbitrary width) --------------------

    /// Number of magnitude bits (≥1; `"0"` → 1).
    fn bit_len(&self) -> usize {
        Self::to_bits_mag(self.magnitude_str()).len()
    }

    /// Magnitude → LSB-first bit vector (non-negative value).
    fn to_bits_mag(mag: &str) -> Vec<bool> {
        let mut digits: Vec<u8> = mag.bytes().map(|c| c - b'0').collect();
        if digits.iter().all(|&d| d == 0) {
            return vec![false];
        }
        let mut bits = Vec::new();
        while !digits.iter().all(|&d| d == 0) {
            let mut rem = 0u8;
            for d in digits.iter_mut() {
                let cur = rem * 10 + *d;
                *d = cur / 2;
                rem = cur % 2;
            }
            bits.push(rem == 1);
        }
        bits
    }

    /// LSB-first bit vector → magnitude decimal string.
    fn from_bits_mag(bits: &[bool]) -> String {
        let mut val = "0".to_string();
        let mut pow2 = "1".to_string();
        for &b in bits {
            if b {
                val = Self::add_mag(&val, &pow2);
            }
            pow2 = Self::add_mag(&pow2, &pow2);
        }
        val
    }

    /// Two's-complement representation in `width` bits (LSB-first), sign-extended.
    fn to_twos_complement(&self, width: usize) -> Vec<bool> {
        let mag = Self::to_bits_mag(self.magnitude_str());
        let mut bits = vec![false; width];
        // Place the magnitude (|self|) into the low bits, zeros above.
        for (i, &b) in mag.iter().take(width).enumerate() {
            bits[i] = b;
        }
        if self.is_negative() {
            // 2^width - |self|: invert the FULL width-wide representation, then +1.
            for b in bits.iter_mut() {
                *b = !*b;
            }
            let mut carry = true;
            for b in bits.iter_mut() {
                if carry {
                    if *b {
                        *b = false;
                    } else {
                        *b = true;
                        carry = false;
                    }
                }
            }
        }
        bits
    }

    /// Interpret an LSB-first two's-complement bit vector back into a BigInt.
    fn from_twos_complement(bits: &[bool]) -> JsBigInt {
        let n = bits.len();
        if n == 0 {
            return JsBigInt::zero();
        }
        if *bits.last().unwrap() {
            // negative: |value| = invert + 1
            let mut inv: Vec<bool> = bits.iter().map(|&b| !b).collect();
            let mut carry = true;
            for b in inv.iter_mut() {
                if carry {
                    if *b {
                        *b = false;
                    } else {
                        *b = true;
                        carry = false;
                    }
                }
            }
            JsBigInt(format!("-{}", Self::from_bits_mag(&inv)))
        } else {
            JsBigInt(Self::from_bits_mag(bits))
        }
    }

    pub fn bit_and(&self, other: &JsBigInt) -> JsBigInt {
        let w = self.bit_len().max(other.bit_len()) + 1;
        let a = self.to_twos_complement(w);
        let b = other.to_twos_complement(w);
        Self::from_twos_complement(
            &a.iter()
                .zip(b.iter())
                .map(|(x, y)| *x & *y)
                .collect::<Vec<_>>(),
        )
    }
    pub fn bit_or(&self, other: &JsBigInt) -> JsBigInt {
        let w = self.bit_len().max(other.bit_len()) + 1;
        let a = self.to_twos_complement(w);
        let b = other.to_twos_complement(w);
        Self::from_twos_complement(
            &a.iter()
                .zip(b.iter())
                .map(|(x, y)| *x | *y)
                .collect::<Vec<_>>(),
        )
    }
    pub fn bit_xor(&self, other: &JsBigInt) -> JsBigInt {
        let w = self.bit_len().max(other.bit_len()) + 1;
        let a = self.to_twos_complement(w);
        let b = other.to_twos_complement(w);
        Self::from_twos_complement(
            &a.iter()
                .zip(b.iter())
                .map(|(x, y)| *x ^ *y)
                .collect::<Vec<_>>(),
        )
    }
    /// `~self = -(self + 1)`.
    pub fn bit_not(&self) -> JsBigInt {
        self.add(&JsBigInt("1".into())).negated()
    }

    /// Maximum bit length of a BigInt produced by a shift, guarding against
    /// runaway allocation (`1n << 1_000_000_000_000n` would otherwise try to
    /// allocate ~125 GB). In the spirit of V8's `kMaxBigIntBits` (1,000,000).
    pub const MAX_BIGINT_BITS: u64 = 1 << 20; // 1,048,576 bits ≈ 128 KiB

    /// `self << count` (multiply by 2^count). A negative `count` reverses
    /// direction (a left shift by `-n` is a right shift by `n`), matching
    /// ECMA-262 §13.15: `1n << -1n` is `0n`. `None` for an unbounded count or a
    /// shift that would exceed [`MAX_BIGINT_BITS`] (a runaway `1n <<
    /// 1_000_000_000_000n` must not allocate ~125 GB); the caller raises
    /// RangeError.
    pub fn shl(&self, count: &JsBigInt) -> Option<JsBigInt> {
        if count.is_negative() {
            return self.shr(&count.negated());
        }
        // `0n << anything` is `0n` regardless of the (possibly unbounded)
        // count, and avoids allocating a colossal zero buffer.
        if self.is_zero() {
            return Some(JsBigInt::zero());
        }
        // A count that overflows `u64` implies a result astronomically beyond
        // the bit cap; the caller raises RangeError.
        let n: u64 = count.magnitude_str().parse().ok()?;
        // The result's bit length is `bit_len(self) + n`; cap on the OUTPUT
        // size, not on `n` alone (a value already near the cap shifted by a
        // modest `n` would otherwise bust it).
        let self_bits = self.bit_len() as u64;
        if n > Self::MAX_BIGINT_BITS || self_bits + n > Self::MAX_BIGINT_BITS {
            return None;
        }
        let mut bits = Self::to_bits_mag(self.magnitude_str());
        let mut out = vec![false; n as usize];
        out.append(&mut bits);
        Some(Self::with_sign(
            Self::from_bits_mag(&out),
            self.is_negative(),
        ))
    }

    /// `self >> count` (arithmetic — floor division by 2^count, per ECMA-262
    /// §13.5.7.1). A negative `count` reverses direction (a right shift by
    /// `-n` is a left shift by `n`): `8n >> -1n` is `16n`. `None` only for an
    /// unbounded count.
    pub fn shr(&self, count: &JsBigInt) -> Option<JsBigInt> {
        if count.is_negative() {
            return self.shl(&count.negated());
        }
        // Arithmetic right shift on the two's-complement rep = floor(/ 2^n).
        let value_width = self.bit_len().max(1) + 1;
        // A count that overflows `usize` is, by construction, ≥ `value_width`,
        // so the shift sign-extends fully: `1n >> huge` → `0n`, `-1n >> huge`
        // → `-1n`. Parsing it into `usize` would fail and (via `?`) wrongly
        // surface as a RangeError.
        let n = match count.magnitude_str().parse::<usize>() {
            Ok(n) => n,
            Err(_) => {
                return Some(if self.is_negative() {
                    JsBigInt("-1".into())
                } else {
                    JsBigInt::zero()
                });
            }
        };
        if n == 0 {
            return Some(self.clone());
        }
        // Shifting by at least the value's width sign-extends fully: 0 for a
        // non-negative value, -1 for a negative one. Short-circuit before
        // allocating a `value_width + n` two's-complement buffer for a runaway
        // shift count (which would otherwise OOM).
        if n >= value_width {
            return Some(if self.is_negative() {
                JsBigInt("-1".into())
            } else {
                JsBigInt::zero()
            });
        }
        let w = value_width + n;
        let bits = self.to_twos_complement(w);
        let sign = *bits.last().unwrap();
        let mut out = vec![false; w];
        for i in 0..(w - n) {
            out[i] = bits[i + n];
        }
        for b in out.iter_mut().skip(w - n) {
            *b = sign;
        }
        Some(Self::from_twos_complement(&out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constructors_and_tests() {
        assert!(Value::undefined().is_undefined());
        assert!(Value::null().is_null());
        assert!(!Value::integer(5).is_object());
        // String value round-trips through the constructor.
        match Value::string("hi").data() {
            ValueData::String(s) => assert_eq!(s.as_str(), "hi"),
            other => panic!("expected string, got {other:?}"),
        }
    }

    #[test]
    fn immutable_binding_strictness_combines_binding_and_reference_flags() {
        let function_name = Cell::initialized_immutable(Value::integer(1), false);
        assert!(function_name
            .set_mutable_with_strict(Value::integer(2), false)
            .is_ok());
        assert!(matches!(
            function_name.get().unwrap().data(),
            ValueData::Integer(1)
        ));
        assert!(matches!(
            function_name.set_mutable_with_strict(Value::integer(2), true),
            Err(BindingError::Immutable)
        ));

        let lexical_const = Cell::initialized(Value::integer(1), false);
        assert!(matches!(
            lexical_const.set_mutable_with_strict(Value::integer(2), false),
            Err(BindingError::Immutable)
        ));
    }

    #[test]
    fn to_boolean_covers_all_primitive_categories() {
        assert!(!Value::undefined().to_boolean());
        assert!(!Value::null().to_boolean());
        assert!(!Value::boolean(false).to_boolean());
        assert!(!Value::integer(0).to_boolean());
        assert!(!Value::number(f64::NAN).to_boolean());
        assert!(!Value::string("").to_boolean());
        assert!(!Value::bigint(JsBigInt::from_i64(0)).to_boolean());

        assert!(Value::boolean(true).to_boolean());
        assert!(Value::integer(1).to_boolean());
        assert!(Value::number(-1.0).to_boolean());
        assert!(Value::string("0").to_boolean());
        assert!(Value::bigint(JsBigInt::from_i64(-1)).to_boolean());
    }

    // Deterministic small-integer cross-checks for the hand-written BigInt
    // arithmetic (the engine-level samples don't exercise these directly).
    fn b(s: &str) -> JsBigInt {
        JsBigInt(s.to_string())
    }

    #[test]
    fn bigint_parse_and_normalization() {
        assert_eq!(JsBigInt::parse("0").unwrap().0.as_str(), "0");
        assert_eq!(JsBigInt::parse("-0").unwrap().0.as_str(), "0"); // -0 → 0
        assert_eq!(JsBigInt::parse("007").unwrap().0.as_str(), "7"); // leading zeros
        assert_eq!(JsBigInt::parse("-42").unwrap().0.as_str(), "-42");
        assert_eq!(JsBigInt::parse("  100  ").unwrap().0.as_str(), "100"); // whitespace
        assert_eq!(JsBigInt::parse("0x10").unwrap().0.as_str(), "16");
        assert_eq!(JsBigInt::parse("0xff").unwrap().0.as_str(), "255");
        assert_eq!(JsBigInt::parse("0o17").unwrap().0.as_str(), "15");
        assert_eq!(JsBigInt::parse("0b101").unwrap().0.as_str(), "5");
        // A leading sign is a StrDecimalLiteral production ONLY; Hex/Octal/
        // BinaryIntegerLiteral take no sign, so signed radix forms are rejected
        // (→ None), matching V8: `1n == "+0x1"` is false.
        assert!(JsBigInt::parse("-0xff").is_none());
        assert!(JsBigInt::parse("+0x1").is_none());
        assert!(JsBigInt::parse("-0o17").is_none());
        assert!(JsBigInt::parse("+0b11").is_none());
        // Signed DECIMAL is still valid.
        assert_eq!(JsBigInt::parse("+123").unwrap().0.as_str(), "123");
        assert_eq!(JsBigInt::parse("  -5  ").unwrap().0.as_str(), "-5");
        assert_eq!(JsBigInt::parse("").unwrap().0.as_str(), "0");
        // Not a BigInt integer literal → None (the NaN outcome).
        assert!(JsBigInt::parse("1e0").is_none());
        assert!(JsBigInt::parse("1.5").is_none());
        assert!(JsBigInt::parse("0x").is_none());
        assert!(JsBigInt::parse("-").is_none());
        assert!(JsBigInt::parse("abc").is_none());
        assert!(JsBigInt::parse("Infinity").is_none());
    }

    #[test]
    fn bigint_add_sub_mul() {
        assert_eq!(b("5").add(&b("3")).0.as_str(), "8");
        assert_eq!(b("-5").add(&b("3")).0.as_str(), "-2");
        assert_eq!(b("-5").add(&b("-3")).0.as_str(), "-8");
        assert_eq!(b("5").add(&b("-3")).0.as_str(), "2");
        assert_eq!(b("-5").add(&b("5")).0.as_str(), "0"); // cancellation
        assert_eq!(b("100").sub(&b("1")).0.as_str(), "99");
        assert_eq!(b("1").sub(&b("100")).0.as_str(), "-99");
        assert_eq!(b("-1").sub(&b("-1")).0.as_str(), "0");
        assert_eq!(b("12").mul(&b("12")).0.as_str(), "144");
        assert_eq!(b("-12").mul(&b("12")).0.as_str(), "-144");
        assert_eq!(b("-3").mul(&b("-3")).0.as_str(), "9");
    }

    #[test]
    fn bigint_div_rem_and_cmp() {
        let (q, r) = b("7").div_rem(&b("2")).unwrap();
        assert_eq!((q.0.as_str(), r.0.as_str()), ("3", "1"));
        let (q, r) = b("-7").div_rem(&b("2")).unwrap();
        assert_eq!((q.0.as_str(), r.0.as_str()), ("-3", "-1")); // trunc toward 0
        let (q, r) = b("7").div_rem(&b("-2")).unwrap();
        assert_eq!((q.0.as_str(), r.0.as_str()), ("-3", "1"));
        assert!(b("5").div_rem(&b("0")).is_none()); // division by zero
        assert_eq!(b("5").cmp_signed(&b("5")), std::cmp::Ordering::Equal);
        assert_eq!(b("5").cmp_signed(&b("3")), std::cmp::Ordering::Greater);
        assert_eq!(b("-5").cmp_signed(&b("-3")), std::cmp::Ordering::Less);
        assert_eq!(b("3").cmp_signed(&b("-3")), std::cmp::Ordering::Greater);
    }

    #[test]
    fn bigint_bitwise() {
        assert_eq!(b("5").bit_and(&b("3")).0.as_str(), "1");
        assert_eq!(b("5").bit_or(&b("2")).0.as_str(), "7");
        assert_eq!(b("5").bit_xor(&b("1")).0.as_str(), "4");
        assert_eq!(b("0").bit_not().0.as_str(), "-1");
        assert_eq!(b("5").bit_not().0.as_str(), "-6");
        assert_eq!(b("-1").bit_and(&b("3")).0.as_str(), "3"); // sign extension
    }

    #[test]
    fn bigint_shift_both_directions() {
        assert_eq!(b("1").shl(&b("4")).unwrap().0.as_str(), "16");
        assert_eq!(b("256").shr(&b("4")).unwrap().0.as_str(), "16");
        // A negative shift reverses direction.
        assert_eq!(b("1").shl(&b("-1")).unwrap().0.as_str(), "0");
        assert_eq!(b("8").shr(&b("-1")).unwrap().0.as_str(), "16");
        // Arithmetic right shift rounds toward -∞ on negatives.
        assert_eq!(b("-8").shr(&b("1")).unwrap().0.as_str(), "-4");
        assert_eq!(b("-1").shr(&b("100")).unwrap().0.as_str(), "-1");
    }

    #[test]
    fn value_remains_a_small_handle_even_for_functions() {
        // Operand stacks move Values on every bytecode. Function payloads must
        // stay behind a shared handle; embedding JsFunction here previously
        // made every Value roughly 300 bytes and turned stack traffic into a
        // dominant memmove cost. Leave headroom for enum layout changes while
        // pinning the handle-sized architecture.
        assert!(std::mem::size_of::<Value>() <= 64);
        let function = Value::function(JsFunction::new("f", 1, 0));
        let clone = function.clone();
        let (ValueData::Function(left, _), ValueData::Function(right, _)) =
            (function.data(), clone.data())
        else {
            panic!("function values must retain their function payload");
        };
        assert!(Gc::ptr_eq(left, right));
    }

    #[test]
    fn bigint_differential_vs_native() {
        // Cross-check every BigInt op against the native i64/i128 result over a
        // grid of small integers (positive, negative, zero), pinning sign
        // handling, truncation-toward-zero, two's-complement bitwise and
        // arithmetic shift, and the div-by-zero outcome.
        let vals: &[i64] = &[
            0, 1, -1, 2, -2, 3, -3, 7, -7, 8, -8, 15, -15, 16, -16, 255, -255, 1000, -1000,
        ];
        let to_b = |n: i64| b(&n.to_string());
        for &x in vals {
            for &y in vals {
                let bx = to_b(x);
                let by = to_b(y);
                assert_eq!(
                    bx.add(&by).0.as_str(),
                    (x as i128 + y as i128).to_string(),
                    "add {x} {y}"
                );
                assert_eq!(
                    bx.sub(&by).0.as_str(),
                    (x as i128 - y as i128).to_string(),
                    "sub {x} {y}"
                );
                assert_eq!(
                    bx.mul(&by).0.as_str(),
                    (x as i128 * y as i128).to_string(),
                    "mul {x} {y}"
                );
                assert_eq!(bx.cmp_signed(&by), x.cmp(&y), "cmp {x} {y}");
                // i64 IS the two's-complement rep these ops are defined over.
                assert_eq!(
                    bx.bit_and(&by).0.as_str(),
                    (x & y).to_string(),
                    "and {x} {y}"
                );
                assert_eq!(bx.bit_or(&by).0.as_str(), (x | y).to_string(), "or {x} {y}");
                assert_eq!(
                    bx.bit_xor(&by).0.as_str(),
                    (x ^ y).to_string(),
                    "xor {x} {y}"
                );
                if y != 0 {
                    let (q, r) = bx.div_rem(&by).unwrap();
                    assert_eq!(q.0.as_str(), (x / y).to_string(), "div {x} {y}");
                    assert_eq!(r.0.as_str(), (x % y).to_string(), "rem {x} {y}");
                } else {
                    assert!(bx.div_rem(&by).is_none(), "div-by-zero {x} {y}");
                }
            }
            // ~x = -(x+1)
            assert_eq!(to_b(x).bit_not().0.as_str(), (!x).to_string(), "not {x}");
        }
        // Shifts vs an i128 reference (both directions, small counts).
        for &x in vals {
            for &n in &[0i64, 1, 2, 3, 4, 5, 8, 15] {
                let shl_result = to_b(x).shl(&to_b(n)).unwrap();
                assert_eq!(
                    shl_result.0.parse::<i128>().unwrap(),
                    (x as i128) << n,
                    "shl {x} {n}"
                );
                // Arithmetic right shift = floor(x / 2^n) = Rust's i64 `>>`.
                assert_eq!(
                    to_b(x).shr(&to_b(n)).unwrap().0.as_str(),
                    (x >> n).to_string(),
                    "shr {x} {n}"
                );
                // A negative shift reverses direction: `x << -n` == `x >> n`.
                assert_eq!(
                    to_b(x).shl(&to_b(-n)).unwrap().0.as_str(),
                    to_b(x).shr(&to_b(n)).unwrap().0.as_str(),
                    "shl<-n>==shr<n> {x} {n}"
                );
            }
        }
    }
}
