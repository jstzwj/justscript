//! 分代式追踪 GC(non-moving mark-sweep)。
//!
//! ## Phase 1(当前):单代 mark-sweep,对象不可移动
//!
//! `GcBox<T>` 布局为 `(GcHeader, RefCell<T>)`(`#[repr(C)]` 保证 header 在
//! offset 0),`Gc<T>` 持有一个稳定 `NonNull<GcBox<T>>`。`borrow()` /
//! `borrow_mut()` 直接转发到内部 `RefCell`,与旧的 `Rc<RefCell<T>>` 公共 API
//! 完全一致 —— 解释器里约 950 处借用调用因此**无需改动**。
//!
//! `Clone` 复制指针(无引用计数)、`Drop` 不释放:对象存活性完全由 GC 可达性
//! 决定,这正是追踪式 GC 相对 `Rc` 能回收循环引用的根因。
//!
//! 刻意不对外暴露"对象永不移动"这一内部细节:`GcRef` / `GcRefMut` 是独立的
//! 公开类型名(Phase 1a 暂为 `Ref` / `RefMut` 的类型别名以保证零摩擦;Phase 2
//! 升级为 newtype,挂载 write/move barrier 钩子,为演进到 moving scavenger
//! 保留空间)。解释器一律通过 `Gc<T>` / `GcRef` / `GcRefMut` 访问堆对象,不
//! 持有裸 `*mut T`。

pub mod heap;
pub mod root;
pub mod trace_impl;

#[cfg(test)]
mod tests;

use std::alloc::Layout;
use std::cell::{Cell as StdCell, RefCell};
use std::marker::PhantomData;
use std::ptr::NonNull;

// ===== 追踪 trait =====

/// 声明一个类型持有的 GC 子指针。GC 标记阶段会驱动 [`Visitor`] 遍历。
///
/// 实现者必须为每一个可达的 `Gc<T>` / `Value`(对象变体)/ `Cell` /
/// `DynamicEnvironment` 调用 visitor 的对应方法,否则对象会被误回收。
///
/// 弱边(WeakRef target / WeakMap key / WeakSet element /
/// FinalizationRegistration 的 target 与 unregister token)**不参与
/// trace** —— 它们不保活目标;mark 完成后由 [`Trace::process_weak`]
/// 统一清理。
pub trait Trace {
    fn trace(&self, visitor: &mut dyn Visitor);

    /// 弱边清理:mark 完成、sweep 之前,对每个**已标记**对象调用。清空指向
    /// 已死目标(`is_dead` 为真)的弱边,返回需要入 FinalizationRegistry
    /// cleanup 队列的 `(cleanup_callback, held_value)` 对。默认无弱边。
    ///
    /// 只处理活对象:registry 本身不可达时其 cells 随之消亡,不触发回调
    /// (spec 语义 —— 失联的 registry 不再观察目标)。
    fn process_weak(
        &mut self,
        _is_dead: &dyn Fn(&crate::value::Value) -> bool,
    ) -> Vec<PendingCleanup> {
        Vec::new()
    }
}

/// 弱清理产生的一个 FinalizationRegistry cleanup 项:
/// `(cleanup_callback, held_value)`。
pub type PendingCleanup = (crate::value::Value, crate::value::Value);

/// GC 堆对象标记:可被 GC 分配(`Gc::new`)且自身可被追踪的类型。
///
/// 仅由 `trace_impl.rs` 为核心堆类型(`ObjectData` / `JsFunction` /
/// `GeneratorState` / `BindingCell` / `DynamicEnvironment`)实现。
pub trait GcObject: Trace {}

/// GC 标记遍历器。核心是 [`Visitor::visit_gc`]:标记一个 GC 对象 header,
/// 若其此前未标记则入队,稍后驱动该对象的 [`Trace::trace`]。
///
/// 辅助方法(`visit_value` / `visit_object` / `visit_cell` / ...)解包常见
/// 容器后委托给 `visit_gc` —— mark 阶段由收集器用显式工作队列驱动,故
/// `Trace::trace` 的递归深度恒为 1(只走一层字段),深 proto 链 / 长数组
/// 不会爆 Rust 栈。
pub trait Visitor {
    /// 标记一个 GC 对象(以 header 指针表示)。幂等:已标记对象不重复入队。
    fn visit_gc(&mut self, header: NonNull<GcHeader>);

    /// WeakMap values are reachable only when their key is reachable.
    /// Generational write-barrier probes must conservatively see the value.
    fn visit_ephemeron(&mut self, _key: &crate::value::Value, value: &crate::value::Value) {
        self.visit_value(value);
    }

    fn visit_value(&mut self, v: &crate::value::Value) {
        use crate::value::ValueData;
        match v.data() {
            ValueData::Object(o) => self.visit_gc(o.header_ptr()),
            ValueData::BigInt(b) => self.visit_gc(b.header_ptr()),
            ValueData::Function(f) => self.visit_gc(f.header_ptr()),
            // 阶段 6:身份对象移入 GeneratorState.object,由其 trace 标记。
            ValueData::Generator(g) => self.visit_gc(g.header_ptr()),
            // 阶段 4 起 String 是 GC 共享指针;阶段 6 起 Symbol 描述移入
            // 进程级 String 表,Symbol 变体无 GC 子引用。
            ValueData::String(s) => self.visit_js_string(s),
            _ => {}
        }
    }

    /// 标记一个 GC 共享字符串(裸 `JsString` 字段的 trace 入口 —— 阶段 4
    /// 起字符串可以脱离 `Value` 直接作为 Rust 结构体字段存在)。
    fn visit_js_string(&mut self, s: &crate::value::JsString) {
        self.visit_gc(s.gc_handle().header_ptr());
    }
    fn visit_opt_value(&mut self, v: &Option<crate::value::Value>) {
        if let Some(v) = v {
            self.visit_value(v);
        }
    }
    fn visit_value_slice(&mut self, vs: &[crate::value::Value]) {
        for v in vs {
            self.visit_value(v);
        }
    }
    fn visit_object(&mut self, o: &crate::object::JsObject) {
        self.visit_gc(o.header_ptr());
    }
    fn visit_opt_object(&mut self, o: &Option<crate::object::JsObject>) {
        if let Some(o) = o {
            self.visit_object(o);
        }
    }
    fn visit_cell(&mut self, c: &crate::value::Cell) {
        // Cell 有两种物化形态：Shared（GC 堆单元 → 标 header）与 Inline
        //（帧局部内联 → 直接追内联值，无 header）。委托 Cell::visit_with
        // 分派，避免本 trait 依赖 Cell 的私有枚举细节。
        c.visit_with(self);
    }
    fn visit_dynamic_env(&mut self, e: &crate::value::DynamicEnvironment) {
        self.visit_gc(e.header_ptr());
    }
}

// ===== 堆对象布局 =====

/// GC 回收元数据,位于每个 [`GcBox`] 起始(offset 0,靠 `#[repr(C)]`)。
///
/// 通过 `trace_fn` / `drop_fn` 做类型擦除,使 [`heap::GcHeap`] 无需知道具体
/// `T` 即可追踪与释放。
#[repr(C)]
pub struct GcHeader {
    trace_fn: unsafe fn(NonNull<GcHeader>, &mut dyn Visitor),
    drop_fn: unsafe fn(NonNull<GcHeader>),
    weaken_fn: unsafe fn(NonNull<GcHeader>, &dyn Fn(&crate::value::Value) -> bool) -> Vec<PendingCleanup>,
    layout: Layout,
    /// 三色标记(0 = 白/未标记,1 = 精确已入队,3 = 仅栈扫描保留)。
    mark: StdCell<u8>,
    /// 代别:0 = young(nursery page 内 bump 分配),1 = old。
    /// non-moving promotion:对象**不移动**,晋升只改此位 + 页归属。
    gen: StdCell<u8>,
    /// 写屏障:old 对象被 `borrow_mut` 过(可能写入了新的 young 引用),
    /// 已进入 remembered set。minor GC 消费后复位。
    dirty: StdCell<bool>,
    /// young 对象已存活的 minor GC 轮数(达到晋升年龄即晋升 old)。
    age: StdCell<u8>,
}

/// 一个 GC 分配的步进字节数:所有 GcBox 统一 16 字节对齐 —— header
/// 落在 16 的倍数上,页内可由 `size 向上取整` 线性遍历,且指针低 4 位
/// 恒 0(保守栈扫描的廉价预过滤)。
pub(crate) const GC_ALIGN: usize = 16;

impl GcHeader {
    pub(crate) fn mark_white(&self) {
        self.mark.set(0);
    }
    pub(crate) fn is_marked(&self) -> bool {
        self.mark.get() != 0
    }
    pub(crate) fn mark(&self) {
        self.mark.set(1);
    }
    /// 保守栈扫描保留(标记值 3):sweep 不回收(指针可能真实活跃),但
    /// **不构成强可达** —— 弱引用语义只认精确根(栈上的 stale 指针不得
    /// 延长 WeakRef/WeakMap/FinalizationRegistry 目标的寿命,V8 精确
    /// 栈根下的同等行为)。
    pub(crate) fn mark_stack_only(&self) {
        self.mark.set(3);
    }
    /// 精确可达(经根或 trace 闭包标记,标记值 1/2)。
    pub(crate) fn is_strongly_marked(&self) -> bool {
        matches!(self.mark.get(), 1 | 2)
    }
    /// 墓碑:payload 已析构、空间随页等待释放。页遍历跳过。
    pub(crate) fn mark_dead(&self) {
        self.mark.set(4);
    }
    pub(crate) fn is_dead_slot(&self) -> bool {
        self.mark.get() == 4
    }
    pub(crate) fn is_old(&self) -> bool {
        self.gen.get() != 0
    }
    /// 晋升为 old(non-moving:地址不变,仅改代别与页归属)。
    pub(crate) fn make_old(&self) {
        self.gen.set(1);
    }
    pub(crate) fn is_dirty(&self) -> bool {
        self.dirty.get()
    }
    pub(crate) fn set_dirty(&self) {
        self.dirty.set(true);
    }
    pub(crate) fn clear_dirty(&self) {
        self.dirty.set(false);
    }
    pub(crate) fn age(&self) -> u8 {
        self.age.get()
    }
    pub(crate) fn bump_age(&self) {
        self.age.set(self.age.get().saturating_add(1));
    }
    /// 驱动该对象的 `Trace::trace`(类型擦除入口)。
    pub(crate) unsafe fn trace(&self, v: &mut dyn Visitor) {
        let hdr = NonNull::from(self);
        (self.trace_fn)(hdr, v);
    }
    /// 驱动该对象的 `Trace::process_weak`(类型擦除入口,弱边清理)。
    pub(crate) unsafe fn weaken(
        &self,
        is_dead: &dyn Fn(&crate::value::Value) -> bool,
    ) -> Vec<PendingCleanup> {
        (self.weaken_fn)(NonNull::from(self), is_dead)
    }
    /// 析构该对象的 payload(类型擦除入口,**不释放内存**)。释放由调用方
    /// 按代别处理:老年代 sweep 后用 [`GcHeader::dealloc`],nursery 随页。
    pub(crate) unsafe fn drop_in_place(hdr: NonNull<GcHeader>) {
        let f = (hdr.as_ref()).drop_fn;
        f(hdr);
    }
    /// 释放该对象的内存(仅老年代逐对象管理;nursery 页整体释放)。
    pub(crate) unsafe fn dealloc(hdr: NonNull<GcHeader>) {
        let layout = hdr.as_ref().layout;
        std::alloc::dealloc(hdr.as_ptr().cast(), layout);
    }
    /// 该 header 的步进字节数(16 对齐)。
    pub(crate) fn stride(&self) -> usize {
        (self.layout.size() + GC_ALIGN - 1) & !(GC_ALIGN - 1)
    }
}

/// 一个 GC 分配:`header` + `RefCell<T>`。
#[repr(C)]
pub(crate) struct GcBox<T: GcObject + 'static> {
    pub(crate) header: GcHeader,
    pub(crate) cell: RefCell<T>,
}

/// 类型擦除的 trace 入口:从 header 重建 `GcBox<T>` 并驱动 `T::trace`。
///
/// GC 在安全点触发:此时无活跃 `borrow_mut`(自动路径有 native_depth==0
/// 守卫;手动 gc 走延迟请求,统一在 opcode 边界执行 —— native 链已返回,
/// 任何短命 guard 都已释放)。`RefCell::borrow()` 的 flag 检查是纯开销,
/// 经 `as_ptr` 裸访问绕过;debug 构建保留 `try_borrow` 断言兜底(release
/// 零成本),test262 全量 + gctest 从未触发 borrow panic 是不变量的实证。
unsafe fn trace_gcbox<T: GcObject + 'static>(hdr: NonNull<GcHeader>, v: &mut dyn Visitor) {
    let b = hdr.as_ptr().cast::<GcBox<T>>();
    let payload = (*b).cell.as_ptr();
    debug_assert!((*b).cell.try_borrow().is_ok());
    unsafe { (*payload).trace(v) };
}

/// 类型擦除的弱边清理入口。GC 在安全点触发,无活跃借用;手动 `gc()`
/// 可能落在不完美时点,借用冲突时本轮跳过该对象(弱清理推迟到下一轮,
/// 无害 —— 弱语义的时点本就不确定)。
unsafe fn weaken_gcbox<T: GcObject + 'static>(
    hdr: NonNull<GcHeader>,
    is_dead: &dyn Fn(&crate::value::Value) -> bool,
) -> Vec<PendingCleanup> {
    let b = hdr.as_ptr().cast::<GcBox<T>>();
    match (*b).cell.try_borrow_mut() {
        Ok(mut guard) => guard.process_weak(is_dead),
        Err(_) => Vec::new(),
    }
}

/// 类型擦除的析构:只 drop `T`(payload),**不释放内存** —— 内存释放由
/// 调用方决定:老年代逐对象管理在 sweep 后用 header 里的 `layout`
/// dealloc;nursery 对象随页统一释放(见 `heap`)。
unsafe fn drop_gcbox<T: GcObject + 'static>(hdr: NonNull<GcHeader>) {
    let b = hdr.as_ptr().cast::<GcBox<T>>();
    std::ptr::drop_in_place(&mut (*b).cell);
}

// ===== Gc<T> 智能指针 =====

/// 一个指向 GC 堆对象 `T` 的稳定句柄。non-moving:对象地址在其整个生命周期
/// 不变,故 `Gc<T>` 可被自由复制(指针拷贝),Drop 不做引用计数 —— 存活性
/// 完全由 GC 可达性决定。
pub struct Gc<T: GcObject + 'static> {
    ptr: NonNull<GcBox<T>>,
    _marker: PhantomData<*mut GcBox<T>>,
}

impl<T: GcObject + 'static> Gc<T> {
    /// 在 GC 堆上分配 `value`,返回其句柄。可能触发一次回收(Phase 1a 关闭)。
    pub fn new(value: T) -> Gc<T> {
        heap::alloc(value)
    }

    /// 不可变借用(转发到内部 `RefCell`)。
    pub fn borrow(&self) -> GcRef<'_, T> {
        unsafe { self.ptr.as_ref() }.cell.borrow()
    }

    /// 可变借用(转发到内部 `RefCell`)。附**粗粒度写屏障**:old 对象的
    /// 任何可变借用都视为"可能写入了新的 young 引用",进入 remembered
    /// set 供 minor GC 穿透(无 exact-field barrier —— Rust 的 DerefMut
    /// 无法拦截字段级写入,过度保守但完备:所有修改必经 borrow_mut)。
    pub fn borrow_mut(&self) -> GcRefMut<'_, T> {
        heap::write_barrier(self.header_ptr());
        unsafe { self.ptr.as_ref() }.cell.borrow_mut()
    }

    /// 指针同一性(等价于旧 `Rc::ptr_eq`)。
    pub fn ptr_eq(a: &Gc<T>, b: &Gc<T>) -> bool {
        a.ptr == b.ptr
    }

    /// 尝试不可变借用(转发 `RefCell::try_borrow`,返回 `Result`)。
    pub fn try_borrow(&self) -> Result<GcRef<'_, T>, std::cell::BorrowError> {
        unsafe { self.ptr.as_ref() }.cell.try_borrow()
    }

    /// 该对象的稳定地址(non-moving:地址即 identity,可作 HashMap key)。
    pub fn addr(&self) -> usize {
        self.ptr.as_ptr() as usize
    }

    /// 该句柄对应的 header 指针(GC 标记用)。header 位于 box 起始。
    /// 只读指针投影,无状态变更。
    pub fn header_ptr(&self) -> NonNull<GcHeader> {
        self.ptr.cast()
    }

    /// 由原始 box 指针重建句柄(仅 [`heap::alloc`] 内部使用)。
    pub(crate) fn from_raw(nn: NonNull<GcBox<T>>) -> Gc<T> {
        Gc { ptr: nn, _marker: PhantomData }
    }

    /// 逻辑不可变对象的内容引用(绕过 RefCell 借用标志)。
    ///
    /// 与 [`Gc::borrow`] 的差异在于返回引用的生命周期绑 `&self` 而非临时
    /// guard —— 这让 `fn as_str(&self) -> &str` 这类视图方法成为可能
    /// (guard 在方法返回时 drop,而视图必须存活到调用方作用域)。
    ///
    /// # Safety
    ///
    /// 调用方必须保证:
    /// 1. `T` 初始化后内容**永不修改** —— 包括内部可变字段只允许幂等的
    ///    逻辑不可变写(如 `OnceCell` 的首次填充)。没有 mutator 意味着
    ///    标志复位后逃逸出去的引用不会观察到写,也无数据竞争。
    /// 2. 返回引用存活期间调用方保持该 `Gc` 句柄(或等价的可达性),
    ///    使对象不被回收。non-moving GC 保证地址稳定,回收只发生在
    ///    安全点(见 [`heap::NativeScope`] 的 native 期间禁 GC 纪律)。
    pub unsafe fn as_immutable(&self) -> &T {
        let guard = self.borrow();
        let r: &T = &*guard;
        // SAFETY: 依赖上述契约;transmute 仅延长生命周期,不改变指针。
        unsafe { std::mem::transmute(r) }
    }
}

impl<T: GcObject + 'static> Clone for Gc<T> {
    fn clone(&self) -> Gc<T> {
        Gc { ptr: self.ptr, _marker: PhantomData }
    }
}

// Gc 不实现 Drop:对象释放由 GC sweep 负责。Gc 仅为稳定指针的观察者。

// `_marker: PhantomData<*mut _>` 使 `Gc<T>` 非 `Send`/`Sync`(裸指针参与的
// thread-local 堆不是线程安全的)。JustScript 单线程执行,这正是我们想要的。

impl<T: GcObject + 'static> std::fmt::Debug for Gc<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // 只打印指针地址,不 deref:Debug 不应引发 RefCell 借用冲突,且对
        // 未实现 Debug 的堆类型同样可用。
        write!(f, "Gc({:p})", self.ptr.as_ptr())
    }
}

// ===== 借用 guard(Phase 1a:RefCell 别名;Phase 2: newtype + barrier)=====

/// GC 对象不可变借用 guard。Phase 1a 为 `RefCell::borrow` 的直接别名,保证
/// 现有 ~950 处 `.borrow().field` 用法零摩擦;Phase 2 改为 newtype 以挂载
/// write barrier。
pub type GcRef<'a, T> = std::cell::Ref<'a, T>;

/// GC 对象可变借用 guard(同上)。
pub type GcRefMut<'a, T> = std::cell::RefMut<'a, T>;
