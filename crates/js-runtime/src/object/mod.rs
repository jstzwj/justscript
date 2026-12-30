//! Objects: the heap representation + property storage.
//!
//! 属性存储分两路：普通赋值产生的默认属性走 hidden-class 快形态
//! （`Properties` 内的 shape + 槽位表，见 `shape.rs`，阶段 9a）；非
//! 默认属性/删除/冻结等降级为 by-name 字典（`Small`/`Large`）。

pub mod property;
mod properties;
pub use properties::Properties;
pub mod shape;

pub use property::{Attribute, PropertyDescriptor, PropertyKey};

mod promise;
pub use promise::*;
mod iterator;
pub use iterator::*;
mod storage;
pub use storage::*;
mod typed_array;
pub use typed_array::*;
mod weak;
pub use weak::WeakEntries;

use crate::gc::Gc;
use crate::value::Value;
use rustc_hash::FxHashMap;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

/// A shared, mutable handle to an object on the GC heap.
///
/// `Gc<ObjectData>`: a stable, non-moving tracing-GC pointer. `borrow()` /
/// `borrow_mut()` forward to the internal `RefCell`, matching the old
/// `Rc<RefCell<ObjectData>>` API exactly.
pub type JsObject = Gc<ObjectData>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ConstructorIdentity {
    /// The Module Record instance the constructor was born in (`None` for
    /// native constructors and Script/eval-defined classes, which have no
    /// Module Record). Stable identity for the instance — NOT a graph slot.
    /// See `crate::code::ModuleInstanceId`.
    pub module_instance: Option<crate::code::ModuleInstanceId>,
    /// Stable, store-scoped identity of the defining bytecode. Identifies
    /// bytecode ONLY, never a module instance / realm / graph slot.
    pub code: crate::code::CodeId,
    pub function_id: u32,
    pub native_id: Option<u16>,
}

/// Runtime identity of a private name. A fresh brand is allocated every time a
/// class definition is evaluated; the description only distinguishes private
/// names declared by that class.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct PrivateName {
    pub brand: u64,
    pub description: String,
}

#[derive(Clone, Debug)]
pub struct ProxyData {
    pub target: Value,
    pub handler: Value,
    /// Revocation is an internal slot on the Proxy exotic object. The revoke
    /// function retains the same object handle, so every internal method sees
    /// this transition without exposing mutable state as a JavaScript property.
    pub revoked: bool,
}

/// Disposal state of a DisposableStack / AsyncDisposableStack instance
/// (ECMA-262 §27.3.1 `[[Disposed]]`, §27.4.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum DisposableState {
    #[default]
    Pending,
    Disposed,
}

/// Non-reflectable internal slots shared by DisposableStack and
/// AsyncDisposableStack instances: the LIFO `[[DisposableResourceStack]]` and
/// the `[[Disposed]]` flag. Records use [`crate::value::DisposableResourceRecord`]
/// (`kind: Sync` for DisposableStack, `Async` for AsyncDisposableStack).
#[derive(Clone, Debug, Default)]
pub struct DisposableStackData {
    pub state: DisposableState,
    pub resources: Vec<crate::value::DisposableResourceRecord>,
}

/// `[[ShadowRealm]]` internal slot of a ShadowRealm instance (§29.8.1): the
/// captured child `RealmContext` in which `evaluate` / `importValue` run, plus
/// the realm id of the CALLER that constructed this realm (used to pick the
/// realm whose `%TypeError%` wraps a failed value / foreign newTarget).
#[derive(Clone)]
pub struct ShadowRealmData {
    pub realm: crate::context::RealmContext,
    pub ctor_realm_id: crate::code::RealmId,
}

impl std::fmt::Debug for ShadowRealmData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShadowRealmData")
            .field("realm", &self.realm.realm.borrow().realm_id)
            .field("ctor_realm_id", &self.ctor_realm_id)
            .finish()
    }
}

/// Which primitive family owns a wrapper object's `primitive_value` internal
/// slot (ECMA-262 §20.1–§21.1: `[[NumberData]]`, `[[StringData]]`,
/// `[[BooleanData]]`, `[[SymbolData]]`, `[[BigIntData]]`). Each wrapper object
/// carries exactly one such slot; a family's prototype methods consult it via
/// the corresponding `ThisXxxValue` abstraction, which checks the brand so a
/// method invoked on a receiver of the wrong family throws (e.g.
/// `Number.prototype.valueOf.call(new Boolean(true))` → TypeError).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PrimitiveBrand {
    Number,
    String,
    Boolean,
    Symbol,
    BigInt,
}

/// A primitive wrapper object's non-reflectable `[[XxxData]]` internal slot.
/// Unlike a property, this is invisible to `[[OwnPropertyKeys]]` /
/// `getOwnPropertyNames` / `[]` access — it is observed only by the owning
/// family's prototype methods. `brand` distinguishes the five spec-internal
/// slots; `value` is the boxed primitive a correct `valueOf` / `toString`
/// returns.
#[derive(Clone, Debug)]
pub struct PrimitiveSlot {
    pub brand: PrimitiveBrand,
    pub value: Value,
}

/// Ordered collection storage for Map and Set exotic objects. Deleted entries
/// remain as tombstones so an iterator that is already in flight keeps its
/// cursor position, while a delete followed by an add appends a new entry that
/// the live iterator can still observe (ECMA-262 24.1/24.2 iteration rules).
#[derive(Clone, Debug)]
pub enum CollectionData {
    Map(Vec<Option<(Value, Value)>>),
    Set(Vec<Option<Value>>),
    WeakMap(WeakEntries<Value>),
    WeakSet(WeakEntries<()>),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CollectionIteratorKind {
    Key,
    Value,
    KeyValue,
}

/// The source retained by an iterator object's non-reflectable internal slot.
/// Indexed iterators are generic (Array.prototype methods also accept ordinary
/// array-like objects); collection iterators retain the actual collection
/// object so they observe mutations after iterator creation.

/// `Arguments Exotic Object` internal slots (ECMA-262 §10.4.4).
///
/// When `mapped` is true (sloppy mode + simple parameter list) the numeric
/// indices `[0, parameter_cells.len())` share their `Cell` with the matching
/// formal-parameter local binding, so mutating `arguments[i]` also mutates the
/// named parameter and vice versa. Unmapped arguments (strict mode or
/// non-simple parameters) store values as ordinary own data properties.
///
/// `callee` is the invoked function in sloppy mapped mode (a real writable
/// data property holding the function); in strict or non-simple (unmapped) mode
/// the `callee` / `caller` own properties are `%ThrowTypeError%` accessor
/// functions — reading or writing either throws `TypeError` (§10.4.4.6 /
/// OrdinaryCallBindArguments step 7). `thrower` holds that shared function
/// object, installed as the getter AND setter of both own accessors.
///
/// `deleted` tracks, per formal-parameter index in `[0, parameter_cells.len())`,
/// whether `delete arguments[i]` has broken that index's mapping (ECMA-262
/// §10.4.4-args-exotic). After a delete, reads/writes of that index no longer
/// touch the shared parameter cell — the index becomes an ordinary own
/// property (and reads return `undefined` if no value was reinstalled). Only
/// populated for mapped arguments; unmapped arguments leave it empty.
#[derive(Clone, Debug)]
pub struct ArgumentsData {
    /// Per-index shared `Cell` for mapped arguments, `None` when that index is
    /// NOT mapped. An index is unmapped when: it lies at/after `min(argCount,
    /// formalsCount)`, it is a duplicate parameter name (only the last
    /// occurrence maps — ECMA-262 CreateMappedArgumentsObject skips names
    /// already in `mappedNames`), or its formal is a non-identifier pattern.
    /// Empty for unmapped arguments.
    pub parameter_cells: Vec<Option<crate::value::Cell>>,
    /// The number of arguments actually passed (the value of the `length`
    /// data property). Distinct from `parameter_cells.len()` (the formal
    /// parameter count) when fewer/more args were supplied than declared.
    pub length: usize,
    pub mapped: bool,
    pub callee: Value,
    pub strict: bool,
    /// The shared `%ThrowTypeError%` accessor function used as the getter and
    /// setter of the unmapped `callee` / `caller` own accessors. `None` for
    /// sloppy mapped arguments (which expose `callee` as a writable data prop
    /// and have no own `caller`).
    pub thrower: Option<crate::value::Value>,
    /// Per-formal-parameter "mapping broken" flags for mapped arguments. Length
    /// equals `parameter_cells.len()`; `deleted[i] == true` means a subsequent
    /// read/write of index `i` skips the parameter cell (the mapping was broken
    /// by `delete arguments[i]` or a `defineProperty` to an accessor /
    /// `writable:false`).
    pub deleted: Vec<bool>,
}

/// One FinalizationRegistry cell. Targets are retained strongly until the
/// runtime gains a tracing garbage collector; register/unregister identity and
/// all validation semantics remain exact and the state is never reflectable.
#[derive(Clone, Debug)]
pub struct FinalizationRegistration {
    pub target: Value,
    pub held_value: Value,
    pub unregister_token: Option<Value>,
}

/// `%FinalizationRegistry%` internal slots implemented without exposing them
/// as ordinary properties.
#[derive(Clone, Debug)]
pub struct FinalizationRegistryData {
    pub cleanup_callback: Value,
    pub registrations: Vec<FinalizationRegistration>,
}

/// Non-reflectable Temporal internal slots. Each variant corresponds to one
/// Temporal intrinsic family; the enum grows as families are wired into the
/// VM while preserving a single, type-safe object slot.
#[derive(Clone, Debug)]
pub enum TemporalValue {
    PlainDate(temporal_rs::PlainDate),
    PlainMonthDay(temporal_rs::PlainMonthDay),
    PlainYearMonth(temporal_rs::PlainYearMonth),
    PlainDateTime(temporal_rs::PlainDateTime),
    PlainTime(temporal_rs::PlainTime),
    Instant(temporal_rs::Instant),
    Duration(temporal_rs::Duration),
    ZonedDateTime(temporal_rs::ZonedDateTime),
}

/// Non-reflectable RegExp matcher state. The public `source`, `flags`, and
/// boolean flag properties are prototype accessors in ECMAScript; keeping the
/// matcher input here prevents them from appearing as instance own properties.
#[derive(Clone, Debug)]
pub struct RegExpData {
    /// RegExp.prototype.compile requires a legacy-enabled RegExp created
    /// in its own realm. A changed prototype cannot change this identity.
    pub legacy_realm: Option<crate::code::RealmId>,
    pub pattern: crate::value::JsString,
    pub flags: String,
    /// 编译产物缓存(`Rc<js-vm RegexProgram>` 经 `Any` 擦除;js-runtime 不能
    /// 依赖 js-vm 类型)。source/flags 按 spec 不可变,Annex B `compile()`
    /// 整槽替换时缓存随之作废。`RegexProgram` 是纯数据(无 Gc 边),
    /// `Rc` 持有不经 GC trace。
    pub cached_program: Option<std::rc::Rc<dyn std::any::Any>>,
}

/// 热布局位段:高频读的布尔标志(快路径每属性访问都查
/// is_exotic_array,合并进一个 u8 避免散布的 bool 字段)。
#[derive(Clone, Copy, Debug, Default)]
pub struct ObjectFlags(u8);
impl ObjectFlags {
    const EXOTIC_ARRAY: u8 = 1 << 0;
    const CALLABLE: u8 = 1 << 1;
    const NON_EXTENSIBLE: u8 = 1 << 2;
    const EXPLICIT_NULL_PROTO: u8 = 1 << 3;
    const WEAK_REF_BRAND: u8 = 1 << 4;
    const IS_RAW_JSON: u8 = 1 << 5;
}

/// 冷槽:全部 exotic 数据槽(某一时刻普通对象一个都不带,而它们以
/// `Option<T>` 内联形式把 ObjectData 撑到 1264B —— payload 密集负载
/// (Splay 76 万活对象)的 major/带宽成本被放大 ~6×)。整体装进单个
/// `Option<Box<..>>`(普通对象 8B,exotic 对象一次 Box 分配)。
#[derive(Debug, Default)]
pub struct ExoticSlots {
    /// Private fields/methods/accessors, intentionally outside ordinary own
    /// property storage so reflection and string/symbol property operations
    /// cannot observe them.
    pub private_elements: std::collections::HashMap<PrivateName, PropertyDescriptor>,
    /// Private methods/accessors created once during class evaluation and
    /// installed at that class's base/derived instance-initialization boundary.
    pub private_instance_elements: std::collections::HashMap<PrivateName, PropertyDescriptor>,
    /// The ECMAScript function object's `[[Realm]]`. Present only on callable
    /// objects and shared by every clone of the corresponding `JsFunction`
    /// through this stable object handle. Native and bytecode calls use it to
    /// select the callee's Realm Record rather than the caller's realm.
    pub function_realm: Option<crate::code::RealmId>,
    /// Sorted live bindings exposed by a Module Namespace Exotic Object.
    /// Presence identifies the exotic object; namespace objects have a null
    /// prototype and are non-extensible at the VM object-operation boundary.
    pub module_namespace: Option<BTreeMap<String, crate::value::Cell>>,
    /// A deferred namespace triggers evaluation of this module index before
    /// its first observable property operation.
    pub deferred_module: Option<usize>,
    /// `Some` only for Promise instances.
    pub promise: Option<PromiseData>,
    /// Proxy exotic-object internal slots.
    pub proxy: Option<ProxyData>,
    /// `Some` only for Arguments exotic objects.
    pub arguments: Option<Rc<ArgumentsData>>,
    /// VM-internal Iterator Record. The wrapper object is never exposed by a
    /// language operation; it lets bytecode locals retain the record fields.
    pub iterator_record: Option<crate::value::IteratorRecord>,
    /// The non-reflectable primitive internal slot (`[[XxxData]]`) of a
    /// primitive wrapper object, tagged by [`PrimitiveBrand`]. Invisible to
    /// property enumeration and `[]` access; read only by the family's
    /// prototype methods via the brand-checked `ThisXxxValue` abstraction.
    pub primitive_slot: Option<PrimitiveSlot>,
    /// `[[DateValue]]` in milliseconds since the ECMAScript epoch (`None` =
    /// not a Date object; `Some(NaN)` = valid-but-invalid-time).
    pub date_value: Option<f64>,
    /// `[[OriginalSource]]` and `[[OriginalFlags]]` for RegExp instances.
    pub regexp: Option<RegExpData>,
    /// Temporal's specification values are backed by the maintained
    /// `temporal_rs` algorithms. Brand checks inspect this slot so reflection
    /// cannot forge or observe Temporal state.
    pub temporal: Option<TemporalValue>,
    /// Native state, never exposed as ordinary JavaScript properties.
    pub intl: Option<Rc<IntlData>>,
    /// The cached format/compare function, or its original receiver.
    pub intl_bound: Option<Value>,
    /// ShadowRealm [[WrappedTargetFunction]] must survive ordinary bind chains.
    pub wrapped_target: Option<Box<Value>>,
    /// `[[WeakRefTarget]]`. `None` after the tracing GC clears the weak edge
    /// (target died) — `deref()` then returns `undefined`. Non-reflectable.
    pub weak_ref_target: Option<Value>,
    /// `[[CleanupCallback]]` plus `[[Cells]]` for FinalizationRegistry.
    pub finalization_registry: Option<FinalizationRegistryData>,
    /// Map/Set ordered data. This is a true internal slot, never an ordinary
    /// property, so reflection cannot observe or replace collection state.
    pub collection: Option<CollectionData>,
    /// Array/String/Map/Set iterator state. Replaces the old reflectable
    /// `__it_src`/`__it_idx` properties and is validated by the intrinsic
    /// iterator `next` method.
    pub iterator: Option<IteratorData>,
    /// `%RegExpStringIteratorPrototype%` state for `RegExp.prototype[@@matchAll]`.
    pub regexp_string_iterator: Option<RegExpStringIteratorData>,
    /// `[[UnderlyingIterators]]` plus generator-style execution state for
    /// Iterator Helper objects (`map`, `filter`, `take`, ...).
    pub iterator_helper: Option<IteratorHelperData>,
    /// `[[Iterated]]` / captured `[[NextMethod]]` for objects produced by
    /// `Iterator.from` when the source is not already an Iterator instance.
    pub wrapped_iterator: Option<WrappedIteratorData>,
    /// ArrayBuffer backing bytes, present only on ArrayBuffer instances.
    pub array_buffer: Option<ArrayBufferStore>,
    /// Integer-indexed exotic view state, present only on TypedArray instances.
    pub typed_array: Option<TypedArrayData>,
    /// Byte-oriented view state, present only on DataView instances.
    pub data_view: Option<DataViewData>,
    /// `%AsyncFromSyncIterator%` internal slot: the SYNCHRONOUS `IteratorRecord`
    /// this async-from-sync iterator wrapper adapts. Present only on wrapper
    /// objects whose `[[Prototype]]` is `%AsyncFromSyncIteratorPrototype%`.
    pub async_from_sync: Option<Box<crate::value::IteratorRecord>>,
    /// `[[DisposableResourceStack]]` + `[[Disposed]]` for DisposableStack
    /// instances (ECMA-262 §27.3.1). `None` on non-DisposableStack objects.
    pub disposable_stack: Option<DisposableStackData>,
    /// Same for AsyncDisposableStack instances (§27.4.1). A SEPARATE field
    /// from `disposable_stack` so the two families brand-check independently.
    pub async_disposable_stack: Option<DisposableStackData>,
    /// `[[ShadowRealm]]` for ShadowRealm instances (§29.8.1): the captured
    /// child `RealmContext`. `None` on non-ShadowRealm objects.
    pub shadow_realm: Option<ShadowRealmData>,
    /// Constructor and inherited constructors used by `instanceof`.
    pub constructor_chain: Vec<ConstructorIdentity>,
}

/// The concrete object payload. 热字段只保留属性存储/原型/类名/标志位
/// (普通对象 ≈216B);全部 exotic 数据槽在 [`ObjectData::cold`]
/// (`Option<Box<ExoticSlots>>`)。
#[derive(Debug, Default)]
pub struct ObjectData {
    /// Dense array-element storage (fast path). `Some` only on Array exotic
    /// objects in "dense mode": canonical indices `0..len` live here and are
    /// NOT mirrored in `properties`; a deleted index keeps its slot as the
    /// private [`crate::value::Value::array_hole`] sentinel. `elements.len()`
    /// always equals the array `length`. Dictionary-mode arrays (`None`) keep
    /// using `properties` exactly as before.
    pub elements: Option<Vec<Value>>,
    /// Slow-path / dictionary-mode properties, used when an object transitions
    /// to "dictionary mode" or stores accessors / non-standard attributes.
    /// 阶段 7b:双形态容器 —— ≤8 项线性 Vec(小对象主形态,Splay 节点
    /// 2-4 属性:无哈希、trace 连续扫描),超过升 FxHashMap(方法签名
    /// 与 HashMap 兼容,113 处调用点零改动)。
    pub properties: Properties,
    /// Insertion order of string property names, mirroring the spec's
    /// `[[OwnPropertyKeys]]` ordering for ordinary objects.
    pub property_order: Vec<String>,
    /// Insertion order of symbol ids, mirroring the spec's symbol-key ordering.
    pub symbol_order: Vec<u64>,
    pub symbol_properties: rustc_hash::FxHashMap<u64, PropertyDescriptor>,
    /// Private fields/methods/accessors, intentionally outside ordinary own
    /// property storage so reflection and string/symbol property operations
    /// cannot observe them.
    pub private_elements: std::collections::HashMap<PrivateName, PropertyDescriptor>,
    /// Private methods/accessors created once during class evaluation and
    /// installed at that class's base/derived instance-initialization boundary.
    pub private_instance_elements: std::collections::HashMap<PrivateName, PropertyDescriptor>,
    /// The internal prototype (`[[Prototype]]`), or `None` for the null proto.
    pub proto: Option<Value>,
    /// The object's class name (`[[Class]]`), e.g. `"Object"`, `"Array"`.
    pub class: &'static str,
    /// 热布尔标志位段(见 [`ObjectFlags`])。
    pub flags: ObjectFlags,
    /// 全部 exotic 数据槽(惰性物化:普通对象恒 None)。
    pub cold: Option<Box<ExoticSlots>>,
}

/// 生成 ExoticSlots 槽访问器对(读 `f()` / 写 `set_f`),全部经
/// `cold` 的 Option 链。读 None 冷槽返回 None/默认;写 None 冷槽先物化。
macro_rules! cold_slot {
    ($getter:ident, $mut_getter:ident, $setter:ident, $field:ident, $ty:ty) => {
        pub fn $getter(&self) -> Option<&$ty> {
            self.cold.as_ref()?.$field.as_ref()
        }
        pub fn $mut_getter(&mut self) -> Option<&mut $ty> {
            self.cold.as_mut()?.$field.as_mut()
        }
        pub fn $setter(&mut self, value: Option<$ty>) {
            self.cold_mut().$field = value;
        }
    };
}

impl ObjectData {
    cold_slot!(function_realm, function_realm_mut, set_function_realm, function_realm, crate::code::RealmId);
    cold_slot!(module_namespace_slot, module_namespace_slot_mut, set_module_namespace, module_namespace, BTreeMap<String, crate::value::Cell>);
    cold_slot!(deferred_module, deferred_module_mut, set_deferred_module, deferred_module, usize);
    cold_slot!(promise_slot, promise_slot_mut, set_promise, promise, PromiseData);
    cold_slot!(proxy, proxy_mut, set_proxy, proxy, ProxyData);
    cold_slot!(arguments, arguments_mut, set_arguments, arguments, Rc<ArgumentsData>);
    cold_slot!(iterator_record, iterator_record_mut, set_iterator_record, iterator_record, crate::value::IteratorRecord);
    cold_slot!(primitive_slot, primitive_slot_mut, set_primitive_slot, primitive_slot, PrimitiveSlot);
    cold_slot!(date_value, date_value_mut, set_date_value, date_value, f64);
    cold_slot!(regexp, regexp_mut, set_regexp, regexp, RegExpData);
    cold_slot!(intl_bound, intl_bound_mut, set_intl_bound, intl_bound, Value);
    cold_slot!(wrapped_target, wrapped_target_mut, set_wrapped_target, wrapped_target, Box<Value>);
    cold_slot!(intl, intl_mut, set_intl, intl, Rc<IntlData>);
    cold_slot!(temporal, temporal_mut, set_temporal, temporal, TemporalValue);
    cold_slot!(weak_ref_target, weak_ref_target_mut, set_weak_ref_target, weak_ref_target, Value);
    cold_slot!(finalization_registry, finalization_registry_mut, set_finalization_registry, finalization_registry, FinalizationRegistryData);
    cold_slot!(collection, collection_mut, set_collection, collection, CollectionData);
    cold_slot!(iterator, iterator_mut, set_iterator, iterator, IteratorData);
    cold_slot!(regexp_string_iterator, regexp_string_iterator_mut, set_regexp_string_iterator, regexp_string_iterator, RegExpStringIteratorData);
    cold_slot!(iterator_helper, iterator_helper_mut, set_iterator_helper, iterator_helper, IteratorHelperData);
    cold_slot!(wrapped_iterator, wrapped_iterator_mut, set_wrapped_iterator, wrapped_iterator, WrappedIteratorData);
    cold_slot!(array_buffer, array_buffer_mut, set_array_buffer, array_buffer, ArrayBufferStore);
    cold_slot!(typed_array, typed_array_mut, set_typed_array, typed_array, TypedArrayData);
    cold_slot!(data_view, data_view_mut, set_data_view, data_view, DataViewData);
    cold_slot!(async_from_sync, async_from_sync_mut, set_async_from_sync, async_from_sync, Box<crate::value::IteratorRecord>);
    cold_slot!(disposable_stack, disposable_stack_mut, set_disposable_stack, disposable_stack, DisposableStackData);
    cold_slot!(async_disposable_stack, async_disposable_stack_mut, set_async_disposable_stack, async_disposable_stack, DisposableStackData);
    cold_slot!(shadow_realm, shadow_realm_mut, set_shadow_realm, shadow_realm, ShadowRealmData);

    /// 冷槽可变引用(惰性物化)。
    pub fn cold_mut(&mut self) -> &mut ExoticSlots {
        self.cold.get_or_insert_with(Box::default)
    }

    /// Constructor chain(`instanceof` 用,Vec 而非 Option)。
    pub fn constructor_chain(&self) -> &[ConstructorIdentity] {
        self.cold.as_ref().map_or(&[], |c| c.constructor_chain.as_slice())
    }
    pub fn constructor_chain_mut(&mut self) -> &mut Vec<ConstructorIdentity> {
        &mut self.cold_mut().constructor_chain
    }

    // ---- flags 位段访问 ----
    pub fn is_exotic_array(&self) -> bool {
        self.flags.0 & ObjectFlags::EXOTIC_ARRAY != 0
    }
    pub fn set_is_exotic_array(&mut self, v: bool) {
        if v { self.flags.0 |= ObjectFlags::EXOTIC_ARRAY } else { self.flags.0 &= !ObjectFlags::EXOTIC_ARRAY }
    }
    pub fn callable(&self) -> bool {
        self.flags.0 & ObjectFlags::CALLABLE != 0
    }
    pub fn set_callable(&mut self, v: bool) {
        if v { self.flags.0 |= ObjectFlags::CALLABLE } else { self.flags.0 &= !ObjectFlags::CALLABLE }
    }
    pub fn non_extensible(&self) -> bool {
        self.flags.0 & ObjectFlags::NON_EXTENSIBLE != 0
    }
    pub fn set_non_extensible(&mut self, v: bool) {
        if v {
            self.flags.0 |= ObjectFlags::NON_EXTENSIBLE;
            // seal/freeze 冻结属性集：freeze 随后改写全部 attr，shape 的
            // "恒默认属性"假设不再成立。此处统一降级字典（物化插入序），
            // 也为 StoreIC 的 extensibility 快速判定兜底。
            if self.properties.is_shape() {
                self.materialize_property_order();
                self.properties.to_dict();
            }
        } else {
            self.flags.0 &= !ObjectFlags::NON_EXTENSIBLE
        }
    }
    pub fn explicit_null_prototype(&self) -> bool {
        self.flags.0 & ObjectFlags::EXPLICIT_NULL_PROTO != 0
    }    pub fn set_explicit_null_prototype(&mut self, v: bool) {
        if v { self.flags.0 |= ObjectFlags::EXPLICIT_NULL_PROTO } else { self.flags.0 &= !ObjectFlags::EXPLICIT_NULL_PROTO }
    }
    /// hidden-class 快形态的 shape 稳定堆地址（non-moving：地址即
    /// 身份）。属性 IC（阶段 9b）以"对象 shape 地址 == 缓存 shape 地址"
    /// 为命中条件；字典形态返回 `None`。
    #[inline]
    pub fn shape_addr(&self) -> Option<usize> {
        self.properties.shape_addr()
    }

    /// 属性 IC 的可缓存判定：无任何 exotic 冷槽（一次排除 Proxy /
    /// typedArray / arguments / namespace / deferred / 包装对象…）、
    /// 非数组 exotic、无稠密元素向量、可扩展。IC 只缓存 own 槽位
    /// 读写，原型链无关。字面量与构造实例的 `class` 为空串（从不
    /// 设置），故不做 class 判定而用结构判定。
    #[inline]
    pub fn plain_for_ic(&self) -> bool {
        self.cold.is_none()
            && self.elements.is_none()
            && !self.is_exotic_array()
            && !self.non_extensible()
    }

    /// A constructed Array may also carry constructor identities. These
    /// do not intercept element reads or writes. Only use an existing,
    /// non-hole dense slot, whose descriptor has default data attributes.
    pub fn dense_for_ic(&self) -> bool {
        self.is_exotic_array() && !self.non_extensible()
            && self.cold.as_ref().is_none_or(|extra| {
                extra.proxy.is_none() && extra.arguments.is_none()
                    && extra.typed_array.is_none() && extra.module_namespace.is_none()
                    && extra.deferred_module.is_none()
            })
    }

    pub fn weak_ref_brand(&self) -> bool {
        self.flags.0 & ObjectFlags::WEAK_REF_BRAND != 0
    }
    pub fn set_weak_ref_brand(&mut self, v: bool) {
        if v { self.flags.0 |= ObjectFlags::WEAK_REF_BRAND } else { self.flags.0 &= !ObjectFlags::WEAK_REF_BRAND }
    }
    pub fn is_raw_json(&self) -> bool {
        self.flags.0 & ObjectFlags::IS_RAW_JSON != 0
    }
    pub fn set_is_raw_json(&mut self, v: bool) {
        if v { self.flags.0 |= ObjectFlags::IS_RAW_JSON } else { self.flags.0 &= !ObjectFlags::IS_RAW_JSON }
    }
}

impl ObjectData {
    pub fn new() -> ObjectData {
        ObjectData::default()
    }

    pub fn with_proto(mut self, proto: Option<Value>) -> ObjectData {
        self.proto = proto;
        self
    }

    /// Construct a fresh `JsObject` handle.
    pub fn new_handle() -> JsObject {
        Gc::new(ObjectData::new())
    }

    pub fn module_namespace(exports: BTreeMap<String, crate::value::Cell>) -> JsObject {
        Self::module_namespace_with_deferred(exports, None)
    }

    pub fn module_namespace_with_deferred(
        exports: BTreeMap<String, crate::value::Cell>,
        deferred_module: Option<usize>,
    ) -> JsObject {
        let mut object = ObjectData::new();
        object.class = "Module";
        object.set_module_namespace(Some(exports));
        object.set_deferred_module(deferred_module);
        object.set_non_extensible(true);
        object.symbol_properties.insert(
            crate::value::JsSymbol::to_string_tag().id,
            PropertyDescriptor::Data {
                value: Value::string(if deferred_module.is_some() {
                    "Deferred Module"
                } else {
                    "Module"
                }),
                attr: Attribute::read_only(),
            },
        );
        Gc::new(object)
    }

    pub fn promise() -> JsObject {
        let mut object = ObjectData::new();
        object.class = "Promise";
        object.set_promise(Some(PromiseData {
            state: PromiseState::Pending,
            reactions: Vec::new(),
        }));
        Gc::new(object)
    }

    /// Insert (or replace) a string-keyed property while keeping
    /// `property_order` consistent with the spec's `[[OwnPropertyKeys]]`
    /// ordering for ordinary objects:
    ///
    /// - a new key is appended at the end of the non-index tail;
    /// - a replacement of an existing key preserves its position;
    /// - canonical array-index strings (`"0"`, `"1"`, …) are sorted in front
    ///   of the non-index tail by numeric value, matching
    ///   `OrdinaryOwnPropertyKeys`.
    ///
    /// Callers that mutate `properties` directly (legacy bootstrap paths) leave
    /// `property_order` empty; readers detect this and rebuild the order from
    /// the map on demand, so behavior is always deterministic.
    pub fn insert_string_property(&mut self, name: String, descriptor: PropertyDescriptor) {
        // Dense-mode routing: canonical indices on Array exotic objects with
        // default data attributes land in `elements` (staying out of
        // `properties` and `property_order`, which `own_property_keys_ordered`
        // regenerates from the vector). Non-default attributes or accessors
        // degrade to dictionary mode first so the descriptor lands in
        // `properties` exactly as before.
        if self.is_exotic_array() {
            if let Some(index) = canonical_array_index(&name) {
                let default_data = matches!(
                    &descriptor,
                    PropertyDescriptor::Data { attr, .. } if *attr == Attribute::writable()
                );
                if default_data {
                    if let PropertyDescriptor::Data { value, .. } = &descriptor {
                        if self.set_dense_element(index, value.clone()) {
                            // A dictionary key at the same index (written
                            // before the array densified) is now shadowed
                            // stale state; drop it so the vector stays the
                            // single source of truth.
                            if self.properties.remove(&name).is_some() {
                                self.property_order.retain(|key| key != &name);
                            }
                            return;
                        }
                    }
                }
                if self.elements.is_some() {
                    self.degrade_elements();
                }
            }
        }
        // `property_order` mirrors the key set of `properties` (removal drops
        // from both; rebuilds derive from the map), so an O(1) map lookup is
        // an exact substitute for the O(n) vector `contains`. The shape fast
        // form skips the mirror entirely (order is the shared shape's
        // entries); a shape→dict degrade inside `insert` materializes the
        // insertion order back into the vector below.
        self.insert_ordered_property(name, descriptor);
    }

    fn insert_ordered_property(&mut self, name: String, descriptor: PropertyDescriptor) {
        if !self.properties.is_shape() && !self.properties.contains_key(&name) {
            self.property_order.push(name.clone());
        }
        self.properties
            .insert_ordered(name, descriptor, Some(&mut self.property_order));
    }

    /// 快形态降级为字典后，把插入序（降级物化保留的顺序）填回
    /// `property_order`，避免后续枚举触发 rebuild 的字典序降级。
    fn materialize_property_order(&mut self) {
        self.property_order = self
            .properties
            .keys()
            .map(|key| key.to_string())
            .collect();
    }

    /// Write a canonical index into the dense element vector, growing the
    /// array `length` property to cover the index (grow only). The vector is
    /// a lazily-materialized PREFIX of the logical array: `elements.len()`
    /// may trail `length` (`new Array(1e9)` allocates nothing), so a write
    /// past the vector hole-fills up to `index` (bounded by
    /// [`SPARSE_DEGRADE_GAP`]). Returns `false` — without mutating anything —
    /// when that materialization span is too large, telling the caller the
    /// object should stay/become dictionary-mode for this write.
    pub fn set_dense_element(&mut self, index: usize, value: Value) -> bool {
        let len = self.elements.as_deref().map_or(0, <[Value]>::len);
        if index > len {
            if index - len > SPARSE_DEGRADE_GAP {
                return false;
            }
            let elements = self.elements.get_or_insert_with(Vec::new);
            elements.resize(index, Value::array_hole());
            elements.push(value);
        } else {
            let elements = self.elements.get_or_insert_with(Vec::new);
            if index == len {
                elements.push(value);
            } else {
                elements[index] = value;
            }
        }
        // Grow `length` to cover the new index (never shrink here: shrinks
        // happen only through the dedicated length-write path).
        let new_length = index as u32 + 1;
        if let Some(PropertyDescriptor::Data { value, .. }) = self.properties.get_mut("length") {
            let current = match value.data() {
                crate::value::ValueData::Integer(i) => (*i as i64).max(0),
                crate::value::ValueData::Number(n) if n.is_finite() => (*n as i64).max(0),
                _ => 0,
            };
            if new_length as i64 > current {
                *value = if let Ok(small) = i32::try_from(new_length) {
                    crate::value::Value::integer(small)
                } else {
                    crate::value::Value::number(new_length as f64)
                };
            }
        }
        true
    }

    /// Pour dense elements back into `properties` (dictionary mode). The
    /// elements' live values win over any stale directly-inserted keys, since
    /// every read path consulted the vector first.
    pub fn degrade_elements(&mut self) {
        let Some(elements) = self.elements.take() else {
            return;
        };
        for (index, value) in elements.into_iter().enumerate() {
            if value.is_array_hole() {
                continue;
            }
            self.insert_ordered_property(index.to_string(), PropertyDescriptor::data(value));
        }
    }

    /// Remove a string-keyed property, also dropping it from the order vector.
    /// Returns the previous descriptor, if any. On a dense array a canonical
    /// index removal turns its element slot into the hole sentinel (the
    /// `length` is untouched) while a concurrently-present dictionary key at
    /// the same index is also dropped.
    pub fn remove_string_property(&mut self, name: &str) -> Option<PropertyDescriptor> {
        if self.properties.is_shape() && self.properties.contains_key(name) {
            self.materialize_property_order();
        }
        let mut previous = self.properties.remove(name);
        if previous.is_some() {
            self.property_order.retain(|candidate| candidate != name);
        }
        if self.is_exotic_array() {
            if let Some(index) = canonical_array_index(name) {
                if let Some(elements) = &mut self.elements {
                    if let Some(slot) = elements.get_mut(index) {
                        if !slot.is_array_hole() {
                            // The dense slot is the live value (every read path
                            // consults the vector first); a same-index
                            // dictionary key removed above was stale.
                            let value = std::mem::replace(slot, Value::array_hole());
                            return Some(PropertyDescriptor::data(value));
                        }
                    }
                }
            }
        }
        previous
    }

    /// Insert (or replace) a symbol-keyed property while keeping
    /// `symbol_order` consistent with the creation order required by
    /// `OrdinaryOwnPropertyKeys`.
    pub fn insert_symbol_property(&mut self, id: u64, descriptor: PropertyDescriptor) {
        if !self.symbol_order.contains(&id) {
            self.symbol_order.push(id);
        }
        self.symbol_properties.insert(id, descriptor);
    }

    /// Remove a symbol-keyed property and its creation-order entry together.
    pub fn remove_symbol_property(&mut self, id: u64) -> Option<PropertyDescriptor> {
        let previous = self.symbol_properties.remove(&id);
        if previous.is_some() {
            self.symbol_order.retain(|candidate| *candidate != id);
        }
        previous
    }

    /// Re-sort `property_order` so that canonical array-index strings appear
    /// first in ascending numeric order, followed by the remaining keys in
    /// insertion order. This is the deterministic order mandated by
    /// `OrdinaryOwnPropertyKeys` for ordinary objects.
    fn normalize_property_order(&mut self) {
        if self.property_order.len() <= 1 {
            return;
        }
        // Partition: indices first (numeric ascending), then the rest in
        // insertion order. We preserve the relative creation order of the
        // non-index tail by walking the vector once.
        let mut indices: Vec<(usize, String)> = Vec::new();
        let mut tail: Vec<String> = Vec::new();
        for (pos, name) in self.property_order.drain(..).enumerate() {
            if is_array_index_string(&name) {
                indices.push((pos, name));
            } else {
                tail.push(name);
            }
        }
        indices.sort_by_key(|(pos, name)| {
            // numeric value first; ties (impossible for canonical indices)
            // keep their earlier position.
            let n: usize = name.parse().unwrap_or(usize::MAX);
            (n, *pos)
        });
        self.property_order
            .extend(indices.into_iter().map(|(_, name)| name));
        self.property_order.extend(tail);
    }

    /// Returns the ordered list of own property keys (strings then symbols)
    /// following `OrdinaryOwnPropertyKeys`: array indices ascending, then
    /// non-index strings in creation order, then symbols in creation order.
    ///
    /// When `property_order` was not maintained (legacy direct mutation of
    /// `properties`), it is rebuilt deterministically from the current map so
    /// the result is always stable.
    pub fn own_property_keys_ordered(&mut self) -> Vec<PropertyKey> {
        if self.properties.is_shape() {
            // 快形态不维护 `property_order`：entries 即插入序，懒物化后
            // 与字典形态统一走 normalize（index 数值分区排序）。
            self.materialize_property_order();
            self.normalize_property_order();
        } else if self.property_order.len() != self.properties.len() {
            self.rebuild_property_order();
        } else {
            self.normalize_property_order();
        }
        if self.symbol_order.len() != self.symbol_properties.len() {
            self.rebuild_symbol_order();
        }
        let typed_length = self
            .typed_array()
            .and_then(TypedArrayData::current_length)
            .unwrap_or(0);
        let mut keys: Vec<PropertyKey> = (0..typed_length)
            .map(|index| PropertyKey::String(index.to_string()))
            .collect();
        // Dense element storage: canonical indices ascending, skipping holes.
        let dense_len = self.elements.as_deref().map_or(0, <[Value]>::len);
        if let Some(elements) = &self.elements {
            keys.extend(
                elements
                    .iter()
                    .enumerate()
                    .filter(|(_, value)| !value.is_array_hole())
                    .map(|(index, _)| PropertyKey::String(index.to_string())),
            );
        }
        keys.extend(
            self.property_order
                .iter()
                .filter(|name| {
                    is_array_index_string(name)
                        .then(|| name.parse::<usize>().ok())
                        .flatten()
                        .map_or(true, |index| {
                            index >= typed_length
                                // A dictionary key shadowed by a live dense
                                // slot was already reported above; one at a
                                // hole position (or past the dense vector)
                                // is a distinct own property.
                                && !(index < dense_len
                                    && self
                                        .elements
                                        .as_ref()
                                        .is_some_and(|e| !e[index].is_array_hole()))
                        })
                })
                .map(|name| PropertyKey::String(name.clone())),
        );
        for id in &self.symbol_order {
            keys.push(PropertyKey::Symbol(crate::value::JsSymbol { id: *id }));
        }
        keys
    }

    fn rebuild_property_order(&mut self) {
        let names: Vec<String> = self.properties.keys().collect();
        self.property_order.clear();
        // First the canonical array indices ascending.
        let mut indices: Vec<String> = names
            .iter()
            .filter(|n| is_array_index_string(n))
            .cloned()
            .collect();
        indices.sort_by_key(|n| n.parse::<usize>().unwrap_or(usize::MAX));
        let tail: Vec<String> = names
            .into_iter()
            .filter(|n| !is_array_index_string(n))
            .collect();
        self.property_order.extend(indices);
        // The non-index tail cannot recover original insertion order from a
        // plain HashMap; we degrade to lexicographic order so behavior is at
        // least deterministic across runs. New objects created through the
        // runtime always carry a faithful `property_order`.
        let mut sorted_tail: Vec<String> = tail;
        sorted_tail.sort();
        self.property_order.extend(sorted_tail);
    }

    fn rebuild_symbol_order(&mut self) {
        let mut ids: Vec<u64> = self.symbol_properties.keys().copied().collect();
        ids.sort();
        self.symbol_order = ids;
    }
}

/// A canonical array-index string per ECMA-262: `String(n)` where `n` is a
/// non-negative integer less than 2^32 − 1 (no leading zeros, no sign).
pub fn is_array_index_string(name: &str) -> bool {
    canonical_array_index(name).is_some()
}

/// Allocation-free canonical array-index parse (the hot-path form of
/// `is_array_index_string`): `Some(n)` iff `name == n.to_string()` and
/// `n < 2^32 - 1`. Hand-rolled to avoid `to_string` comparisons on every
/// element access.
pub fn canonical_array_index(name: &str) -> Option<usize> {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > 10 {
        return None;
    }
    let mut value: u32 = 0;
    for &b in bytes {
        if !b.is_ascii_digit() {
            return None;
        }
        value = value.checked_mul(10)?.checked_add((b - b'0') as u32)?;
    }
    if value == u32::MAX {
        return None;
    }
    // Canonical means no leading zeros ("0" itself is fine): the digits
    // already spell out `ToString(value)`.
    if bytes[0] == b'0' && bytes.len() > 1 {
        return None;
    }
    Some(value as usize)
}

/// Max forward gap a dense array tolerates before `set_dense_element`
/// declines and the array degrades to dictionary mode. Bounds the hole-fill
/// cost (gap slots × `size_of::<Value>()`) of writes like `a[len + 1e6] = x`.
pub const SPARSE_DEGRADE_GAP: usize = 1024;

/// A user-facing object reference, with the common ergonomic constructors.
pub struct Object;

impl Object {
    pub fn new_handle() -> JsObject {
        ObjectData::new_handle()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试断言辅助：Data 描述符的 Integer 值。
    fn int_prop(properties: &Properties, name: &str) -> Option<i32> {
        match properties.get(name)? {
            PropertyDescriptor::Data { value, .. } => match value.data() {
                crate::value::ValueData::Integer(i) => Some(*i),
                _ => None,
            },
            _ => None,
        }
    }

    #[test]
    fn object_round_trip() {
        let o = ObjectData::new_handle();
        assert!(o.borrow().properties.is_empty());
    }

    fn data_desc(v: i32) -> PropertyDescriptor {
        PropertyDescriptor::data(Value::integer(v))
    }

    /// 默认属性的插入序列进入快形态；同序列对象共享同一 shape 地址。
    #[test]
    fn shape_form_transition_and_sharing() {
        let a = ObjectData::new_handle();
        a.borrow_mut()
            .insert_string_property("x".into(), data_desc(1));
        a.borrow_mut()
            .insert_string_property("y".into(), data_desc(2));
        assert!(a.borrow().properties.is_shape());
        assert_eq!(a.borrow().shape_addr(), a.borrow().shape_addr()); // 稳定
        // 同插入序列的第二个对象共享同一条 shape 链（canonical）。
        let b = ObjectData::new_handle();
        b.borrow_mut()
            .insert_string_property("x".into(), data_desc(9));
        b.borrow_mut()
            .insert_string_property("y".into(), data_desc(8));
        assert_eq!(a.borrow().shape_addr(), b.borrow().shape_addr());
        // 读回与覆写。
        assert_eq!(
            int_prop(&a.borrow().properties, "y"),
            Some(2)
        );
        a.borrow_mut()
            .insert_string_property("y".into(), data_desc(5));
        assert_eq!(
            int_prop(&a.borrow().properties, "y"),
            Some(5)
        );
        assert!(a.borrow().properties.is_shape());
        assert_eq!(a.borrow().shape_addr(), b.borrow().shape_addr()); // 覆写不转移
    }

    /// 删除与非默认属性降级为字典形态，插入序保留。
    #[test]
    fn shape_degrade_on_remove_and_non_default() {
        let o = ObjectData::new_handle();
        for (name, v) in [("a", 1), ("b", 2), ("c", 3)] {
            o.borrow_mut()
                .insert_string_property(name.into(), data_desc(v));
        }
        assert!(o.borrow().properties.is_shape());
        // 删除 → 降级，物化插入序。
        o.borrow_mut().remove_string_property("b");
        assert!(!o.borrow().properties.is_shape());
        let keys = o.borrow_mut().own_property_keys_ordered();
        assert_eq!(keys.len(), 2);
        // 非默认属性 defineProperty → 降级。
        let p = ObjectData::new_handle();
        p.borrow_mut()
            .insert_string_property("k".into(), data_desc(1));
        assert!(p.borrow().properties.is_shape());
        p.borrow_mut().insert_string_property(
            "frozen".into(),
            PropertyDescriptor::Data {
                value: Value::integer(0),
                attr: Attribute {
                    writable: false,
                    enumerable: true,
                    configurable: true,
                },
            },
        );
        assert!(!p.borrow().properties.is_shape());
        assert!(p.borrow().properties.contains_key("frozen"));
    }

    /// 冻结（非可扩展）降级，避免 shape 的 append-only 假设被破坏。
    #[test]
    fn shape_degrade_on_non_extensible() {
        let o = ObjectData::new_handle();
        o.borrow_mut()
            .insert_string_property("a".into(), data_desc(1));
        assert!(o.borrow().properties.is_shape());
        o.borrow_mut().set_non_extensible(true);
        assert!(!o.borrow().properties.is_shape());
        // 枚举顺序在降级后保持。
        let keys = o.borrow_mut().own_property_keys_ordered();
        assert_eq!(keys.len(), 1);
    }

    /// 超过 [`crate::object::shape` 上限] 的属性数降级字典，全部可读。
    #[test]
    fn shape_degrade_beyond_shape_max() {
        let o = ObjectData::new_handle();
        let mut data = o.borrow_mut();
        for i in 0..(super::shape::SHAPE_MAX + 5) {
            data.insert_string_property(format!("p{i}"), data_desc(i as i32));
        }
        assert!(!data.properties.is_shape());
        assert_eq!(data.properties.len(), super::shape::SHAPE_MAX + 5);
        assert_eq!(
            int_prop(&data.properties, "p30"),
            Some(30)
        );
    }
}


/// Internal slots of an Intl object. Shared state can be held across
/// reentrant coercions. The collector traces the original segment input.
#[derive(Clone, Debug)]
pub struct IntlData {
    pub kind: &'static str,
    pub locale: String,
    pub options: Vec<(&'static str, String)>,
    pub segments: Option<Rc<SegmentData>>,
    pub position: std::cell::Cell<usize>,
}

impl IntlData {
    pub fn new(kind: &'static str, locale: String) -> Self {
        Self {
            kind,
            locale,
            options: Vec::new(),
            segments: None,
            position: std::cell::Cell::new(0),
        }
    }

    pub fn get(&self, key: &str) -> &str {
        self.options.iter().find(|(k, _)| *k == key).map(|(_, v)| v.as_str()).unwrap_or_default()
    }
}

/// Boundaries are UTF-16 code unit indices. Each flag describes the word
/// ending at that boundary. All iterators over a Segments object share it.
#[derive(Clone, Debug)]
pub struct SegmentData {
    pub input: Value,
    pub ends: Vec<(usize, bool)>,
    pub word: bool,
}
