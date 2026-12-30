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

mod bigint;
pub use bigint::*;

/// 阶段 6:`ValueData::BigInt(Gc<JsBigInt>)` 的载荷读取(冷路径)。
/// `JsBigInt` 是逻辑不可变的 String 包装,as_immutable 逃逸安全。
pub fn bigint_ref(b: &Gc<JsBigInt>) -> &JsBigInt {
    unsafe { b.as_immutable() }
}

thread_local! {
    /// 常量池 BigInt 字面量的保活表。BytecodeModule 是 GC 图外的 Rc,
    /// 其 `items: Vec<Value>` 里的 `Gc<JsBigInt>` 不被任何根扫描 ——
    /// 必须经此表注册为 GC 根(与字符串常量的 INTERN 表同构;BigInt
    /// Gc 化引入的持有形态,阶段 4 同型教训)。
    static BIGINT_CONSTS: RefCell<rustc_hash::FxHashMap<String, Gc<JsBigInt>>> =
        RefCell::new(rustc_hash::FxHashMap::default());
    /// 注册标志必须 thread-local:测试 harness 每测试一线程,全局
    /// once 会让后续线程的表永远没有 root(阶段 4 实证)。
    static BIGINT_ROOTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// 登记一个常量 BigInt(按十进制串查重,命中零分配),返回共享句柄。
pub fn intern_bigint_const(digits: String, value: JsBigInt) -> Gc<JsBigInt> {
    BIGINT_CONSTS.with(|table| {
        if let Some(existing) = table.borrow().get(&digits) {
            return existing.clone();
        }
        let handle = Gc::new(value);
        BIGINT_ROOTED.with(|r| {
            if !r.get() {
                r.set(true);
                crate::gc::heap::add_extra_root_tracer(|visitor| {
                    BIGINT_CONSTS.with(|table| {
                        for handle in table.borrow().values() {
                            visitor.visit_gc(handle.header_ptr());
                        }
                    });
                });
            }
        });
        table.borrow_mut().insert(digits, handle.clone());
        handle
    })
}

// 方法调用直接走自动 deref(`bigint.add(...)` 无需显式 bigint_ref);
// `.clone()` 仍解析到 Gc 的指针拷贝 —— 需要值的拷贝处用 bigint_ref。
impl std::ops::Deref for Gc<JsBigInt> {
    type Target = JsBigInt;
    fn deref(&self) -> &JsBigInt {
        unsafe { self.as_immutable() }
    }
}
mod binding;
pub use binding::*;
mod generator;
pub use generator::*;

/// Decimal spelling shared by computed keys, static property names
/// and the VM's Number::toString operation.
pub fn number_to_string(n: f64) -> String {
    if n == 0.0 {
        "0".to_owned()
    } else if n.is_nan() {
        "NaN".to_owned()
    } else if n == f64::INFINITY {
        "Infinity".to_owned()
    } else if n == f64::NEG_INFINITY {
        "-Infinity".to_owned()
    } else if !(1e-6..1e21).contains(&n.abs()) {
        let scientific = format!("{n:e}");
        if let Some((mantissa, exponent)) = scientific.split_once('e') {
            if !exponent.starts_with('-') {
                return format!("{mantissa}e+{exponent}");
            }
        }
        scientific
    } else {
        n.to_string()
    }
}

/// An opaque, cheaply-clonable JavaScript value.
///
/// `Value` is intentionally a thin wrapper: it clones in O(1) (object handles
/// are refcounted/GC-managed). Equality and type tests go through methods so
/// that the NaN-boxing rewrite doesn't break call sites.
#[repr(transparent)]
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
    /// The private array-hole sentinel marking a deleted index inside an
    /// `ObjectData.elements` vector. Never observable from JS: property
    /// operations treat a hole as "no own property at this index". Uses the
    /// fixed [`JsSymbol::ARRAY_HOLE_ID`] identity so the check is a plain
    /// integer compare and cloning stays allocation-free.
    pub fn array_hole() -> Value {
        Value::new(ValueData::Symbol(JsSymbol {
            id: JsSymbol::ARRAY_HOLE_ID,
        }))
    }
    pub fn is_array_hole(&self) -> bool {
        matches!(
            self.data(),
            ValueData::Symbol(s) if s.id == JsSymbol::ARRAY_HOLE_ID
        )
    }
    pub fn bigint(value: JsBigInt) -> Value {
        Value::new(ValueData::BigInt(Gc::new(value)))
    }
    /// 复用一个已保活的 BigInt 句柄(常量池驻留路径)。
    pub fn bigint_handle(handle: Gc<JsBigInt>) -> Value {
        Value::new(ValueData::BigInt(handle))
    }
    pub fn object(o: JsObject) -> Value {
        Value::new(ValueData::Object(o))
    }
    pub fn function(f: JsFunction) -> Value {
        Value::new(ValueData::Function(Gc::new(f)))
    }
    pub fn generator(g: Gc<GeneratorState>) -> Value {
        Value::generator_with_object(g, ObjectData::new_handle())
    }
    /// 装配生成器值:object 身份写入 `GeneratorState.object`(此后冻结,
    /// 见 `ValueData::Generator` 的契约注释)。
    pub fn generator_with_object(g: Gc<GeneratorState>, object: JsObject) -> Value {
        g.borrow_mut().object = object;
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
            ValueData::Object(_) | ValueData::Function(..) | ValueData::Generator(..)
        )
    }
    /// Only the host callable carrying [[IsHTMLDDA]] emulates undefined.
    /// It remains an object for strict comparison, GetMethod and nullish tests.
    pub fn is_html_dda(&self) -> bool {
        matches!(&self.data, ValueData::Function(f) if f.borrow().is_html_dda)
    }

    /// ECMAScript `ToBoolean`. This conversion never invokes user code.
    pub fn to_boolean(&self) -> bool {
        match &self.data {
            ValueData::Undefined | ValueData::Null => false,
            ValueData::Boolean(value) => *value,
            ValueData::Integer(value) => *value != 0,
            ValueData::Number(value) => *value != 0.0 && !value.is_nan(),
            ValueData::String(value) => !value.is_empty(),
            ValueData::BigInt(value) => unsafe { value.as_immutable() }.0 != "0",
            ValueData::Function(f) => !f.borrow().is_html_dda,
            ValueData::Symbol(_) | ValueData::Object(_) | ValueData::Generator(..) => true,
        }
    }
    pub fn is_function(&self) -> bool {
        matches!(self.data, ValueData::Function(..))
    }
    pub fn as_function(&self) -> Option<crate::gc::GcRef<'_, JsFunction>> {
        match &self.data {
            ValueData::Function(f) => Some(f.borrow()),
            _ => None,
        }
    }
    /// 借用可变的函数闭包。GC 模型下函数是共享对象,修改对所有引用可见
    /// (旧 `Rc::make_mut` 的 COW 克隆语义已被移除;独占性由 RefCell 运行
    /// 时检查兜底 —— 该方法只在函数创建/初始化路径使用)。
    pub fn as_function_mut(&self) -> Option<crate::gc::GcRefMut<'_, JsFunction>> {
        match &self.data {
            ValueData::Function(f) => Some(f.borrow_mut()),
            _ => None,
        }
    }

    pub fn is_generator(&self) -> bool {
        matches!(self.data, ValueData::Generator(..))
    }

    pub fn as_generator(&self) -> Option<&Gc<GeneratorState>> {
        match &self.data {
            ValueData::Generator(g) => Some(g),
            _ => None,
        }
    }

    /// Read a diagnostic string without invoking accessors, proxies or
    /// coercion hooks on a thrown value.
    pub fn error_message(&self) -> Option<String> {
        let ValueData::Object(object) = self.data() else {
            return None;
        };
        let data = object.borrow();
        let crate::object::PropertyDescriptor::Data { value, .. } =
            data.properties.get("message")?
        else {
            return None;
        };
        let ValueData::String(message) = value.data() else {
            return None;
        };
        Some(message.as_str().to_owned())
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
        use crate::object::PropertyDescriptor;
        if let Some(PropertyDescriptor::Data { value, .. }) = b.properties.get("name") {
            if let ValueData::String(name) = value.data() {
                return Some(name.as_str().to_owned());
            }
        }
        // JavaScript error constructors such as the upstream Test262Error
        // need not set a name on each instance. Inspect the prototype's
        // data property only, without calling any user code.
        let ValueData::Object(proto) = b.proto.as_ref()?.data() else {
            return None;
        };
        let proto = proto.borrow();
        let PropertyDescriptor::Data { value, .. } = proto.properties.get("constructor")? else {
            return None;
        };
        let ctor = value.as_function()?;
        ctor.name.ends_with("Error").then(|| ctor.name.clone())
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
                .field("name", &function.borrow().name)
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

/// Stable primitive tags for the native register ABI. With repr(u8), each
/// variant has the layout of a repr(C) struct with the tag as its first
/// field. Only the payload of the active variant may be accessed.
#[doc(hidden)]
pub mod register {
    pub const UNDEFINED: u8 = 0;
    pub const NULL: u8 = 1;
    pub const BOOLEAN: u8 = 2;
    pub const INTEGER: u8 = 3;
    pub const NUMBER: u8 = 4;
    pub const FUNCTION: u8 = 9;
}

/// The concrete payload of a [`Value`].
///
/// TODO(future): replace `Value { data: ValueData }` with a NaN-boxed `u64`.
#[repr(u8)]
#[derive(Clone, Debug)]
pub enum ValueData {
    Undefined = register::UNDEFINED,
    Null = register::NULL,
    Boolean(bool) = register::BOOLEAN,
    /// A small integer. Kept separate from `Number` so the interpreter can
    /// skip floating-point math for the common case.
    Integer(i32) = register::INTEGER,
    Number(f64) = register::NUMBER,
    String(JsString),
    Symbol(JsSymbol),
    /// 阶段 6:BigInt 本体移入 GC 堆(`JsBigInt` 是纯 String,无 GC 子引用),
    /// 变体缩至单指针 —— 否则 24B 的 String 载荷会把 Value 撑在 24B。
    /// 访问经 `bigint_ref`(as_immutable 逃逸:String 逻辑不可变)。
    BigInt(Gc<JsBigInt>),
    Object(JsObject),
    /// A callable function. For bytecode functions, [`JsFunction::id`] is the
    /// index used by the VM's function table (0 = top-level `<main>`).
    ///
    /// 阶段 6:去掉与 `JsFunction.object` 冗余的第二句柄(单指针化 16B
    /// Value 的一半)。`obj_as_object` 改从 `Gc<JsFunction>` 经
    /// `as_immutable()` 逃逸读取 object 字段 —— 契约(阶段 4 起成立):
    /// `JsFunction.object` 仅在 `Value::function` 包装**之前**可能被改写
    /// (proxy / bind 路径),包装后该字段句柄冻结。
    Function(Gc<JsFunction>) = register::FUNCTION,
    /// A generator object: its suspended execution state. The ordinary
    /// object identity lives on `GeneratorState.object`(初始化时写入,
    /// 之后冻结),拥有属性与 `[[Prototype]]`,独立于可恢复帧。
    Generator(Gc<GeneratorState>),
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
    /// A live function or suspended generator keeps its defining code registered.
    /// Native functions have no bytecode. The marker has no GC edges.
    pub code_owner: Option<std::rc::Rc<()>>,
    pub id: u32,
    pub param_count: u16,
    /// `Rc` 共享给每次调用的 CallFrame(免每调用一次 Vec 深拷贝);
    /// 构造后不再变异(捕获在函数创建时定型)。
    pub upvalues: std::rc::Rc<Vec<Cell>>,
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
    pub private_brands: rustc_hash::FxHashMap<u32, u64>,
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
    /// The Annex B [[IsHTMLDDA]] host marker. Wrappers do not inherit it.
    pub is_html_dda: bool,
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
            data.set_callable(true);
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
            code_owner: None,
            id,
            param_count,
            upvalues: std::rc::Rc::new(Vec::new()),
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
            private_brands: Default::default(),
            is_generator: false,
            generator_default_proto: None,
            is_constructor: false,
            is_html_dda: false,
        }
    }
}

// --- string / symbol / bigint --------------------------------------------

mod string;
pub use string::{intern_str, intern_units, JsString, JsStr};

/// A unique Symbol value. Identity is the `id`.
///
/// 阶段 6:Value 24B→16B 的瘦身之一 —— description 移入进程级 String 表
///（仅显示用,冷路径）,`JsSymbol` 本体缩至 8B,使 `ValueData::Symbol`
/// 不再撑大 Value。id 单调分配永不回收,表条目随 id 终生存在(单次
/// 执行内 Symbol 创建量有限;cargo-test 每测试一线程,表随线程消亡)。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct JsSymbol {
    pub id: u64,
}

thread_local! {
    /// Symbol id → description(仅 `Symbol.prototype.toString/description`
    /// 等显示路径读取;普通 `Rc<str>` 存储,无 GC 牵连)。
    static SYMBOL_DESCRIPTIONS: RefCell<rustc_hash::FxHashMap<u64, String>> =
        RefCell::new(rustc_hash::FxHashMap::default());
}

impl JsSymbol {
    pub fn new(description: Option<String>) -> JsSymbol {
        use std::sync::atomic::{AtomicU64, Ordering};
        // Keep dynamically allocated identities disjoint from the fixed
        // well-known-symbol range below.
        static NEXT_ID: AtomicU64 = AtomicU64::new(1 << 16);
        let symbol = JsSymbol {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
        };
        if let Some(description) = description {
            SYMBOL_DESCRIPTIONS.with(|table| {
                table.borrow_mut().insert(symbol.id, description);
            });
        }
        symbol
    }

    /// The symbol's description (a fresh clone; display-only cold path).
    pub fn description_text(&self) -> Option<String> {
        SYMBOL_DESCRIPTIONS.with(|table| table.borrow().get(&self.id).cloned())
    }

    /// well-known symbol:固定 id + 登记固定描述。
    fn well_known(id: u64, description: &'static str) -> JsSymbol {
        SYMBOL_DESCRIPTIONS.with(|table| {
            table
                .borrow_mut()
                .entry(id)
                .or_insert_with(|| description.to_string());
        });
        JsSymbol { id }
    }

    pub fn registered(description: String) -> JsSymbol {
        JsSymbol::new(Some(description))
    }

    /// Identity of the private array-hole sentinel (see [`Value::array_hole`]).
    /// Dynamically allocated ids start at `1 << 16`, so this fixed id can
    /// never collide with a real symbol.
    pub const ARRAY_HOLE_ID: u64 = u64::MAX;

    pub fn to_string_tag() -> JsSymbol {
        Self::well_known(1, "Symbol.toStringTag")
    }

    pub fn iterator() -> JsSymbol {
        Self::well_known(2, "Symbol.iterator")
    }

    pub fn async_iterator() -> JsSymbol {
        Self::well_known(3, "Symbol.asyncIterator")
    }

    pub fn to_primitive() -> JsSymbol {
        Self::well_known(4, "Symbol.toPrimitive")
    }

    pub fn unscopables() -> JsSymbol {
        Self::well_known(5, "Symbol.unscopables")
    }

    pub fn dispose() -> JsSymbol {
        Self::well_known(6, "Symbol.dispose")
    }

    pub fn async_dispose() -> JsSymbol {
        Self::well_known(7, "Symbol.asyncDispose")
    }

    pub fn has_instance() -> JsSymbol {
        Self::well_known(8, "Symbol.hasInstance")
    }

    pub fn species() -> JsSymbol {
        Self::well_known(9, "Symbol.species")
    }

    pub fn is_concat_spreadable() -> JsSymbol {
        Self::well_known(10, "Symbol.isConcatSpreadable")
    }

    pub fn r#match() -> JsSymbol {
        Self::well_known(11, "Symbol.match")
    }

    pub fn match_all() -> JsSymbol {
        Self::well_known(12, "Symbol.matchAll")
    }

    pub fn replace() -> JsSymbol {
        Self::well_known(13, "Symbol.replace")
    }

    pub fn search() -> JsSymbol {
        Self::well_known(14, "Symbol.search")
    }

    pub fn split() -> JsSymbol {
        Self::well_known(15, "Symbol.split")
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
        // 阶段 6:全部变体单指针化后 24B → 16B。
        assert!(std::mem::size_of::<Value>() <= 16);
        let function = Value::function(JsFunction::new("f", 1, 0));
        let clone = function.clone();
        let (ValueData::Function(left), ValueData::Function(right)) =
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

pub(crate) fn clear_intern_tables() {
    string::clear_intern_tables();
    BIGINT_CONSTS.with(|values| values.borrow_mut().clear());
}
