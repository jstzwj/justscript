//! 绑定域：`Cell` / `BindingCell`（闭包/模块导入共享绑定单元，GC 管理）、
//! `DynamicEnvironment`（sloppy direct eval 的声明式环境）、`BindingReference`、
//! `BindingError`。阶段 4 从原 value.rs 机械搬出。

use super::*;
/// A shared ECMAScript binding cell, captured by closures and module imports.
///
/// An indirect cell is a read-only view of another binding. This models module
/// import bindings without making the exporting binding itself immutable.
///
#[repr(transparent)]
#[derive(Clone)]
pub struct Cell(CellInner);

/// Cell 的两种物化形态（阶段 2b 按需 Cell 化）。
///
/// `Inline`：未捕获的帧局部绑定，状态直接内联在帧的 `locals: Vec<Cell>`
/// 里 —— 构造零 GC 分配、写零屏障（帧在每轮 GC 作为根全量扫描；被挂起
/// 生成器的帧在 checkout 期间无人写入）。只有 `build_locals` / `RenewLocal`
/// 诞生 Inline cell。一旦引用要离开当前帧的 locals 向量（闭包捕获 /
/// mapped arguments / BindingReference / direct eval 外层绑定），捕获点
/// 必须先 [`Cell::ensure_shared`] 提升为 `Shared` 再克隆 —— 否则提升后双
/// 方各持独立副本，写入互相不可见（闭包共享/TDZ 语义回归）。
///
/// `Shared`：GC 堆上的共享单元 —— 天生共享的模块绑定、动态环境、this
/// 绑定、import 间接视图，以及一切被提升过的帧局部。闭包环
/// （cell 值引用的函数又捕获同一 cell）只可能经由 Shared 形成，所以
/// 只有 Shared 需要 GC 堆驻留。
#[repr(u8)]
#[derive(Clone)]
enum CellInner {
    Inline(InlineFlags, LocalValue) = local_abi::INLINE,
    Shared(Gc<BindingCell>),
}

// Frame-private locals never lend out references. Use a Cell so that we
// can read and replace them without a dynamic borrow or a GC write barrier.
// Shared bindings keep their independent, barriered representation.
#[repr(C)]
#[derive(Clone)]
struct InlineFlags {
    initialized: std::cell::Cell<bool>,
    mutable: bool,
    strict: bool,
}

#[repr(transparent)]
struct LocalValue(std::cell::Cell<Value>);

impl LocalValue {
    #[inline]
    fn get(&self) -> Value {
        // SAFETY: this private, single-threaded cell never lends out the
        // stored value. Cloning a Value copies its tag and handles without
        // callbacks, allocation or a safepoint. No borrow escapes the copy.
        unsafe { (*self.0.as_ptr()).clone() }
    }
}

impl Clone for LocalValue {
    fn clone(&self) -> Self {
        Self(std::cell::Cell::new(self.get()))
    }
}

/// Native code may access these offsets only on an active frame and after
/// checking the tag. The variant layout follows Rust's repr(u8) contract.
#[doc(hidden)]
pub mod local_abi {
    use super::*;
    use std::mem::{offset_of, size_of};

    #[repr(C)]
    struct Inline(u8, InlineFlags, LocalValue);

    pub const INLINE: u8 = 0;
    pub const STRIDE: usize = size_of::<Cell>();
    pub const INITIALIZED: usize = offset_of!(Inline, 1) + offset_of!(InlineFlags, initialized);
    pub const MUTABLE: usize = offset_of!(Inline, 1) + offset_of!(InlineFlags, mutable);
    pub const VALUE: usize = offset_of!(Inline, 2);

    const _: () = {
        assert!(STRIDE == size_of::<Inline>());
        assert!(size_of::<LocalValue>() == size_of::<Value>());
    };
}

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

/// Identifier references survive arbitrary code on the RHS, including
/// suspension. Keep the common single global reference inline. The name
/// is the original bytecode string, never a cached property descriptor.
#[derive(Clone, Debug, Default)]
pub struct PreparedBindings(References);

#[derive(Clone, Debug, Default)]
enum References {
    #[default]
    Empty,
    Global(u16, JsObject, JsString, bool),
    Map(Box<rustc_hash::FxHashMap<u16, BindingReference>>),
}

impl PreparedBindings {
    #[inline]
    pub fn prepare_global(&mut self, slot: u16, object: JsObject, name: JsString, strict: bool) {
        match &self.0 {
            References::Empty => {}
            References::Global(id, ..) if *id == slot => {}
            _ => {
                self.insert(slot, Self::object_reference(&object, &name, strict));
                return;
            }
        }
        self.0 = References::Global(slot, object, name, strict);
    }

    #[inline]
    pub fn global(&self, slot: u16) -> Option<(&JsObject, &str)> {
        match &self.0 {
            References::Global(id, object, name, _) if *id == slot => Some((object, name.as_str())),
            References::Map(map) => {
                let BindingReference::Object { base, name, .. } = map.get(&slot)? else {
                    return None;
                };
                let ValueData::Object(object) = base.data() else { return None };
                Some((object, name))
            }
            _ => None,
        }
    }

    pub fn finish_global(&mut self, slot: u16) {
        match &mut self.0 {
            References::Global(id, ..) if *id == slot => self.0 = References::Empty,
            References::Map(map) => { map.remove(&slot); }
            _ => unreachable!("no matching prepared global"),
        }
    }

    fn object_reference(object: &JsObject, name: &JsString, strict: bool) -> BindingReference {
        BindingReference::Object {
            base: Value::object(object.clone()),
            name: name.as_str().to_owned(),
            strict,
        }
    }

    pub fn insert(&mut self, slot: u16, reference: BindingReference) {
        if let References::Map(map) = &mut self.0 {
            map.insert(slot, reference);
            return;
        }
        let mut map = Box::<rustc_hash::FxHashMap<_, _>>::default();
        if let References::Global(id, object, name, strict) = &self.0 {
            map.insert(*id, Self::object_reference(object, name, *strict));
        }
        map.insert(slot, reference);
        self.0 = References::Map(map);
    }

    pub fn get_cloned(&self, slot: u16) -> Option<BindingReference> {
        match &self.0 {
            References::Global(id, object, name, strict) if *id == slot =>
                Some(Self::object_reference(object, name, *strict)),
            References::Map(map) => map.get(&slot).cloned(),
            _ => None,
        }
    }

    pub fn remove(&mut self, slot: u16) -> Option<BindingReference> {
        if let References::Map(map) = &mut self.0 {
            return map.remove(&slot);
        }
        let reference = self.get_cloned(slot)?;
        self.0 = References::Empty;
        Some(reference)
    }
}

impl crate::gc::Trace for PreparedBindings {
    fn trace(&self, v: &mut dyn crate::gc::Visitor) {
        match &self.0 {
            References::Empty => {}
            References::Global(_, object, name, _) => {
                v.visit_object(object);
                v.visit_js_string(name);
            }
            References::Map(map) => {
                for reference in map.values() {
                    reference.trace(v);
                }
            }
        }
    }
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

#[derive(Clone)]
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
        Self(CellInner::Shared(Gc::new(BindingCell::Direct(
            RefCell::new(BindingState {
                value: Some(value),
                mutable,
                strict: !mutable,
            }),
        ))))
    }

    /// Create an initialized immutable binding with an explicit [[Strict]]
    /// bit. Named function-expression bindings use `strict = false`; ordinary
    /// lexical constants and imports use the default strict immutable helper.
    pub fn initialized_immutable(value: Value, strict: bool) -> Self {
        Self(CellInner::Shared(Gc::new(BindingCell::Direct(
            RefCell::new(BindingState {
                value: Some(value),
                mutable: false,
                strict,
            }),
        ))))
    }

    pub fn mutable(value: Value) -> Self {
        Self::initialized(value, true)
    }

    pub fn uninitialized(mutable: bool) -> Self {
        Self(CellInner::Shared(Gc::new(BindingCell::Direct(
            RefCell::new(BindingState {
                value: None,
                mutable,
                strict: !mutable,
            }),
        ))))
    }

    pub fn uninitialized_immutable(strict: bool) -> Self {
        Self(CellInner::Shared(Gc::new(BindingCell::Direct(
            RefCell::new(BindingState {
                value: None,
                mutable: false,
                strict,
            }),
        ))))
    }

    pub fn immutable_import(target: Cell) -> Self {
        Self(CellInner::Shared(Gc::new(BindingCell::Indirect(target))))
    }

    // ---- Inline（未捕获帧局部）构造器：语义与 Shared 版本逐字段一致 ----

    fn inline(value: Option<Value>, mutable: bool, strict: bool) -> Self {
        Self(CellInner::Inline(
            InlineFlags {
                initialized: std::cell::Cell::new(value.is_some()),
                mutable,
                strict,
            },
            LocalValue(std::cell::Cell::new(value.unwrap_or_default())),
        ))
    }

    /// Initialized mutable inline binding (`Var`/`Parameter`/scratch slots).
    pub fn inline_mutable(value: Value) -> Self {
        Self::inline(Some(value), true, false)
    }

    /// TDZ-uninitialized inline binding. `mutable` follows the declaration
    /// flavor (`let` → true, `const` → false); `strict = !mutable`.
    pub fn inline_uninitialized(mutable: bool) -> Self {
        Self::inline(None, mutable, !mutable)
    }

    /// TDZ-uninitialized immutable inline binding with an explicit [[Strict]]
    /// bit (named function-expression name slots use `strict = false`).
    pub fn inline_uninitialized_immutable(strict: bool) -> Self {
        Self::inline(None, false, strict)
    }

    /// 就地把 `Inline` 提升为 `Shared` 并返回共享克隆；已是 `Shared`
    /// 直接克隆（幂等，无额外分配）。捕获点（闭包 / mapped arguments /
    /// BindingReference / direct eval）在把 cell 克隆带出帧的 locals 向量
    /// 之前必须调用本方法，之后所有持有者共享同一 GC 单元。
    pub fn ensure_shared(&mut self) -> Cell {
        if let CellInner::Inline(flags, slot) = &self.0 {
            let snapshot = BindingState {
                value: flags.initialized.get().then(|| slot.get()),
                mutable: flags.mutable,
                strict: flags.strict,
            };
            self.0 = CellInner::Shared(Gc::new(BindingCell::Direct(RefCell::new(
                snapshot,
            ))));
        }
        self.clone()
    }

    /// GC 追踪入口：`Inline` 无 header，直接追内联值（帧 locals 作为根
    /// 全量扫描时经由 `visit_cell` 到达）；`Shared` 标记 GC header。
    pub(crate) fn visit_with<V: crate::gc::Visitor + ?Sized>(&self, visitor: &mut V) {
        match &self.0 {
            CellInner::Inline(flags, slot) => {
                if flags.initialized.get() {
                    visitor.visit_value(&slot.get());
                }
            }
            CellInner::Shared(g) => visitor.visit_gc(g.header_ptr()),
        }
    }

    /// 该 cell 的 GC header 指针（标记/写屏障用）。仅 `Shared` 形态有
    /// header —— `Inline` 调用本方法是内部不变量违规（write_barrier 与
    /// visit_cell 都只在 Shared arm 内到达此处）。
    pub(crate) fn header_ptr(&self) -> std::ptr::NonNull<crate::gc::GcHeader> {
        match &self.0 {
            CellInner::Shared(g) => g.header_ptr(),
            CellInner::Inline(..) => unreachable!("inline cell has no GC header"),
        }
    }

    pub fn get(&self) -> Result<Value, BindingError> {
        match &self.0 {
            CellInner::Inline(flags, slot) => flags.initialized.get()
                .then(|| slot.get())
                .ok_or(BindingError::Uninitialized),
            CellInner::Shared(g) => {
                let guard = g.borrow();
                match &*guard {
                    BindingCell::Direct(state) => state
                        .borrow()
                        .value
                        .clone()
                        .ok_or(BindingError::Uninitialized),
                    BindingCell::Indirect(target) => target.get(),
                }
            }
        }
    }

    /// `LdaLocal` 快路径：Inline 且已初始化的 cell 直接克隆值，跳过
    /// Shared/Indirect 分支与 Result 包装。`None` = 不满足快路径（TDZ、
    /// 已捕获提升、间接 cell），调用方走 [`Self::get`] 的完整语义。
    /// 无用户代码、无分配失败路径 —— 纯读取。
    #[inline]
    pub fn get_inline(&self) -> Option<Value> {
        match &self.0 {
            CellInner::Inline(flags, slot) => flags.initialized.get().then(|| slot.get()),
            CellInner::Shared(_) => None,
        }
    }

    /// Advance only an initialized, mutable and unshared integer cell.
    /// Failed checks, including overflow, leave the old value intact.
    #[inline]
    pub fn update_inline_integer(&self, delta: i32) -> Option<i32> {
        let CellInner::Inline(flags, slot) = &self.0 else { return None };
        if !flags.mutable || !flags.initialized.get() {
            return None;
        }
        let current = slot.get();
        let ValueData::Integer(n) = current.data() else { return None };
        let next = n.checked_add(delta)?;
        slot.0.set(Value::integer(next));
        Some(next)
    }

    /// Guard a local before a non-reentrant numeric loop. No writes on
    /// refusal, including for captured or uninitialized bindings.
    #[inline]
    pub fn get_inline_mutable(&self) -> Option<Value> {
        let CellInner::Inline(flags, slot) = &self.0 else { return None };
        (flags.mutable && flags.initialized.get()).then(|| slot.get())
    }

    /// Snapshot an initialized, directly writable capture. An import can
    /// alias a writable export but assigning through the import must throw.
    /// Use `set_mutable` to publish a result with the usual write barrier.
    pub fn get_shared_mutable(&self) -> Option<Value> {
        let CellInner::Shared(g) = &self.0 else { return None };
        let guard = g.borrow();
        let BindingCell::Direct(state) = &*guard else { return None };
        let state = state.borrow();
        if state.mutable { state.value.clone() } else { None }
    }

    /// `StaLocal` 快路径：Inline、可变且已初始化的 cell 直接写入并返回
    /// `true`。`false` = 走 [`Self::set_mutable_with_strict`] 的完整语义
    /// （TDZ 报错、不可变绑定的 strict 判定、Shared 写屏障）。
    #[inline]
    pub fn set_inline_mutable(&self, value: Value) -> bool {
        match &self.0 {
            CellInner::Inline(flags, slot) => {
                if flags.mutable && flags.initialized.get() {
                    slot.0.set(value);
                    true
                } else {
                    false
                }
            }
            CellInner::Shared(_) => false,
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
        match &self.0 {
            // Inline：不驻 GC 堆，无屏障 —— 所在帧每轮 GC 作为根全量扫描
            //（被挂起生成器的帧在 checkout 期间无人写入）。
            CellInner::Inline(flags, slot) => {
                if flags.initialized.get() {
                    return Err(BindingError::Immutable);
                }
                slot.0.set(value);
                flags.initialized.set(true);
                Ok(())
            }
            CellInner::Shared(g) => {
                let guard = g.borrow();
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
                        crate::gc::heap::write_barrier(g.header_ptr());
                        Ok(())
                    }
                    BindingCell::Indirect(_) => Err(BindingError::Immutable),
                }
            }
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
        match &self.0 {
            // Inline：见 initialize —— 帧根全量扫描，无需屏障。
            CellInner::Inline(state, slot) => {
                if !state.initialized.get() {
                    return Err(BindingError::Uninitialized);
                }
                if !state.mutable {
                    return if state.strict || reference_strict {
                        Err(BindingError::Immutable)
                    } else {
                        Ok(())
                    };
                }
                slot.0.set(value);
                Ok(())
            }
            CellInner::Shared(g) => {
                let guard = g.borrow();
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
                        crate::gc::heap::write_barrier(g.header_ptr());
                        Ok(())
                    }
                    BindingCell::Indirect(_) => Err(BindingError::Immutable),
                }
            }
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
        match &self.0 {
            CellInner::Inline(flags, _) => flags.initialized.get(),
            CellInner::Shared(g) => {
                let guard = g.borrow();
                match &*guard {
                    BindingCell::Direct(state) => state.borrow().value.is_some(),
                    BindingCell::Indirect(target) => target.is_initialized(),
                }
            }
        }
    }

    pub fn ptr_eq(left: &Cell, right: &Cell) -> bool {
        // Inline 是帧局部私有形态，从不参与身份比较（唯一调用方是模块
        // 绑定/namespace cell 的同一性检查，它们天生 Shared）；含 Inline
        // 的比较保守返回 false（Indirect 递归到底也是 false）。
        let (CellInner::Shared(lg), CellInner::Shared(rg)) = (&left.0, &right.0) else {
            return false;
        };
        let (lguard, rguard) = (lg.borrow(), rg.borrow());
        match (&*lguard, &*rguard) {
            (BindingCell::Indirect(inner), _) => Cell::ptr_eq(inner, right),
            (_, BindingCell::Indirect(inner)) => Cell::ptr_eq(left, inner),
            _ => Gc::ptr_eq(lg, rg),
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
