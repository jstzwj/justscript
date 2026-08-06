//! JavaScript values.
//!
//! Today [`Value`] is a plain tagged union (`enum ValueData` inside a
//! transparent newtype). A future optimization is **NaN-boxing**: packing
//! pointers, ints and the singleton values into the 51 spare bits of a
//! quiet-NaN `f64` (à la SpiderMonkey / JSC). The public API is shaped so that
//! swap can happen behind the scenes: callers go through [`Value::data`] /
//! the constructors and never match on the raw enum.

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
#[derive(Clone)]
pub struct Cell(Rc<BindingCell>);

enum BindingCell {
    Direct(RefCell<BindingState>),
    Indirect(Cell),
}

struct BindingState {
    value: Option<Value>,
    mutable: bool,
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
        Self(Rc::new(BindingCell::Direct(RefCell::new(BindingState {
            value: Some(value),
            mutable,
        }))))
    }

    pub fn mutable(value: Value) -> Self {
        Self::initialized(value, true)
    }

    pub fn uninitialized(mutable: bool) -> Self {
        Self(Rc::new(BindingCell::Direct(RefCell::new(BindingState {
            value: None,
            mutable,
        }))))
    }

    pub fn immutable_import(target: Cell) -> Self {
        Self(Rc::new(BindingCell::Indirect(target)))
    }

    pub fn get(&self) -> Result<Value, BindingError> {
        match self.0.as_ref() {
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
        match self.0.as_ref() {
            BindingCell::Direct(state) => {
                let mut state = state.borrow_mut();
                if state.value.is_some() {
                    return Err(BindingError::Immutable);
                }
                state.value = Some(value);
                Ok(())
            }
            BindingCell::Indirect(_) => Err(BindingError::Immutable),
        }
    }

    /// SetMutableBinding semantics: assign to an already-initialized mutable
    /// binding. Uninitialized (TDZ) bindings reject with `Uninitialized`;
    /// immutable bindings (a finalized `const`) reject with `Immutable`.
    pub fn set_mutable(&self, value: Value) -> Result<(), BindingError> {
        match self.0.as_ref() {
            BindingCell::Direct(state) => {
                let mut state = state.borrow_mut();
                if state.value.is_none() {
                    return Err(BindingError::Uninitialized);
                }
                if !state.mutable {
                    return Err(BindingError::Immutable);
                }
                state.value = Some(value);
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
        match self.0.as_ref() {
            BindingCell::Direct(state) => state.borrow().value.is_some(),
            BindingCell::Indirect(target) => target.is_initialized(),
        }
    }

    pub fn ptr_eq(left: &Cell, right: &Cell) -> bool {
        match (left.0.as_ref(), right.0.as_ref()) {
            (BindingCell::Indirect(left), _) => Cell::ptr_eq(left, right),
            (_, BindingCell::Indirect(right)) => Cell::ptr_eq(left, right),
            _ => Rc::ptr_eq(&left.0, &right.0),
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
        Value::new(ValueData::Function(f))
    }
    pub fn generator(g: Rc<RefCell<GeneratorState>>) -> Value {
        Value::new(ValueData::Generator(g))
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
            ValueData::Object(_) | ValueData::Function(_) | ValueData::Generator(_)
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
            | ValueData::Function(_)
            | ValueData::Generator(_) => true,
        }
    }
    pub fn is_function(&self) -> bool {
        matches!(self.data, ValueData::Function(_))
    }
    pub fn as_function(&self) -> Option<&JsFunction> {
        match &self.data {
            ValueData::Function(f) => Some(f),
            _ => None,
        }
    }
    pub fn as_function_mut(&mut self) -> Option<&mut JsFunction> {
        match &mut self.data {
            ValueData::Function(f) => Some(f),
            _ => None,
        }
    }

    pub fn is_generator(&self) -> bool {
        matches!(self.data, ValueData::Generator(_))
    }

    pub fn as_generator(&self) -> Option<&Rc<RefCell<GeneratorState>>> {
        match &self.data {
            ValueData::Generator(g) => Some(g),
            _ => None,
        }
    }

    /// If this is an object carrying a string `.name` property (as thrown Error
    /// values do), return that name. Used by the runtime conformance runner to
    /// classify `negative: { type: <Name> }` expectations.
    pub fn error_name(&self) -> Option<String> {
        let obj = match &self.data {
            ValueData::Object(o) => o,
            _ => return None,
        };
        let b = obj.borrow();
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
            ValueData::Function(function) => f
                .debug_struct("Function")
                .field("name", &function.name)
                .finish_non_exhaustive(),
            ValueData::Generator(generator) => {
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
    Function(JsFunction),
    /// A generator object: a suspended execution of a `function*` body. Holds
    /// the paused frame state; the VM checks it out on `.next()` and saves it
    /// back on `yield` / completion.
    Generator(Rc<RefCell<GeneratorState>>),
}

/// The suspended state of a generator: the pieces of a call frame that persist
/// between `.next()` calls. Lives in `js-runtime` (no `js-vm` types) so it can
/// be a `Value` variant; the VM converts to/from its `CallFrame` on resume.
#[derive(Debug)]
pub struct GeneratorState {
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
    /// Object Environment Records captured at generator creation.
    pub with_environments: Vec<Value>,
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
/// - `ReturnValue` / `CloseResult`: `yield*` awaited the value/close result
///   during `.return()` / `.throw()`; resume continues the close path.
#[derive(Clone, Debug)]
pub enum AsyncGeneratorAwaitSite {
    YieldValue,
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
    pub intrinsic_next: bool,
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
    /// Object Environment Records captured at function creation.
    pub with_environments: Vec<Value>,
    /// For arrow functions: the lexically captured `this`. `None` for ordinary
    /// functions (which get `this` from their call site).
    pub this_cell: Option<Cell>,
    /// Index into the VM's native-function table, if this is a builtin (e.g.
    /// generator `.next`). `None` for bytecode functions.
    pub native: Option<u16>,
    /// For native generator methods: the generator this `.next`/`.return`/
    /// `.throw` was extracted from. `None` for ordinary calls.
    pub bound_generator: Option<Rc<RefCell<GeneratorState>>>,
    /// Host/native functions may retain one object as internal bound state
    /// (currently Promise resolving functions).
    pub bound_object: Option<JsObject>,
    /// Bound-function internal slots.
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
}

impl JsFunction {
    pub fn new(name: impl Into<String>, id: u32, param_count: u16) -> JsFunction {
        let name = name.into();
        let object = ObjectData::new_handle();
        {
            let mut data = object.borrow_mut();
            data.class = "Function";
            data.callable = true;
            data.properties.insert(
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
            data.properties.insert(
                "length".into(),
                PropertyDescriptor::Data {
                    value: Value::integer(i32::from(param_count)),
                    attr: Attribute {
                        writable: false,
                        enumerable: false,
                        configurable: true,
                    },
                },
            );
            data.properties.insert(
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
            with_environments: Vec::new(),
            this_cell: None,
            native: None,
            bound_generator: None,
            bound_object: None,
            bound_this: None,
            bound_args: Vec::new(),
            superclass: None,
            home_object: None,
            reject_eval_arguments: false,
            instance_initializer: None,
            class_field_keys: Rc::new(RefCell::new(Vec::new())),
            private_brands: HashMap::new(),
            is_generator: false,
        }
    }
}

// --- string / symbol / bigint --------------------------------------------

/// A JavaScript string is a sequence of UTF-16 code units. We use Rust `String`
/// (UTF-8) for storage in the skeleton; lone surrogates are a known limitation.
#[derive(Clone, Debug, Default)]
pub struct JsString(pub String);

impl JsString {
    pub fn new(s: impl Into<String>) -> JsString {
        JsString(s.into())
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<String> for JsString {
    fn from(s: String) -> JsString {
        JsString(s)
    }
}

impl From<&str> for JsString {
    fn from(s: &str) -> JsString {
        JsString(s.to_string())
    }
}

impl std::ops::Deref for JsString {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}

impl PartialEq for JsString {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}
impl Eq for JsString {}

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
        static NEXT_ID: AtomicU64 = AtomicU64::new(6);
        JsSymbol {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            description,
        }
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
}

/// An arbitrary-precision integer.
#[derive(Clone, Debug, Default, Eq, Hash, PartialEq)]
pub struct JsBigInt(pub String);

impl JsBigInt {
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
}
