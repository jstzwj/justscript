//! GC 堆:线程局部**分代**分配器 + non-moving mark-sweep 回收器。
//!
//! JustScript 单线程执行,整个引擎共享一个 thread-local [`GcHeap`]。
//!
//! ## 堆布局(Phase 2:分代)
//!
//! ```text
//! new object ──→ Nursery pages(256KiB,bump 分配,快路径无锁)
//!                │  minor GC:只标 young(精确根 + remembered set 穿透)
//!                │  存活 age ≥ PROMO_AGE,或页 live ratio ≥ 阈值 → 整页晋升
//!                ▼
//!               Old(逐对象 std::alloc + 已晋升整页)
//!                │  major GC:全堆 mark-sweep + 弱边处理
//!                ▼
//! ```
//!
//! **non-moving promotion**:对象地址永不改变,晋升只是 `gen` 位翻转 +
//! 页归属转移。年轻对象同样不可移动 —— 持有 young 指针的地方(Rust 栈、
//! `Vec<Value>`、宿主字段)无法枚举更新,这是与 V8 scavenger 的核心差异
//! (V8 MinorMS 路线)。
//!
//! ## 写屏障
//!
//! 粗粒度:`Gc::borrow_mut` 把 old 对象标 dirty 并压入 remembered set
//! (Rust 的 `DerefMut` 无法拦截字段级写入;所有修改必经 `borrow_mut`,
//! 过度保守但完备)。minor GC 穿透 remembered 对象找 young 引用;消费后
//! 复位 dirty。
//!
//! ## 回收算法
//!
//! **minor**(cheap,频繁):
//! 1. clear:nursery 页 + remembered 对象复位白;
//! 2. mark:精确根 + 栈扫描(nursery 地址表)标 young;`visit_gc` 遇到
//!    非 dirty 的 old 直接跳过(**绝大多数 GC 根本不扫老年代** —— 分代
//!    假设的核心收益),dirty old 穿透 trace;
//! 3. 弱边处理(仅 weak 容器登记表,目标限 young-and-dead);
//! 4. 页结算:dead 对象析构(不释放,空间随页);全死页释放;存活对象
//!    age+1,达到晋升年龄或页 live ratio 超阈值 → 整页晋升 old。
//!
//! **major**(罕见):全堆(两代)mark-sweep,Phase 1 的两遍 mark(精确
//! 1 / STACK_ONLY 3)+ 弱边处理(弱语义只认精确根)+ 全量 sweep;nursery
//! 幸存者全部晋升。
//!
//! ## 成本模型(2026-08 阶段 11 实测,防走弯路)
//!
//! - minor 的 99% 成本在**页结算的死对象析构**(非 mark)。析构不可
//!   跳过:对象 T 内部的 Vec/HashMap/String 是 native 堆内存,整页
//!   丢弃 = 泄漏。唯一合法路径 = 降析构成本(分配器/析构链)或分片
//!   摊销(把析构挪到轮询点小批量做,见阶段 11 计划 P3)。
//! - major 的历史病灶是**零回收 major**(活集合增长期,collected≈0
//!   却全量 mark):已由增长因子按上轮回收率自适应闭环治愈(步骤 5b)。
//! - clear(全堆逐对象置白)是 major 的固定税,侧位图可消除,但自适应
//!   后 major 频率已低,边际收益 <1% —— 记录在此,堆再长大可重启。
//!
//! GC 只在安全点触发(mutator 暂停、无活跃 `borrow_mut`),且自动触发
//! 要求 root provider 已注册 —— 否则单测/非引擎场景会把活对象误回收。
//!
//! ## 根集与栈扫描退役(2026-08)
//!
//! 精确根(Interpreter frames/jobs/suspended_*/realm/persistent + 额外根
//! 登记表)已证明完备:`JUSTSCRIPT_GC_AUDIT=strict`(栈命中不保活的
//! 退役预演)下 test262 双 profile 与基线逐位一致。**保守栈扫描因此
//! 默认退役** —— `JUSTSCRIPT_STACK_SCAN=1` opt-in(排查新缺口的兜底),
//! `JUSTSCRIPT_GC_AUDIT=1|strict` 开启双通道审计(见
//! `conservative_stack_scan`)。

use crate::gc::{
    drop_gcbox, trace_gcbox, weaken_gcbox, Gc, GcBox, GcHeader, GcObject, Visitor, GC_ALIGN,
};
use std::alloc::Layout;
use std::cell::{Cell as StdCell, RefCell};
use std::ptr::{self, NonNull};

// ===== 分代参数 =====

/// nursery 页大小。
const PAGE_SIZE: usize = 256 << 10;
/// 步进超过此值的对象不进 nursery(避免页碎片),直接老年代逐对象分配。
const LARGE_STRIDE: usize = PAGE_SIZE / 8;
/// nursery 自上次 minor GC 的分配字节数达到此值 → 触发 minor。
const NURSERY_LIMIT: usize = 32 << 20;
/// young 对象存活 minor GC 轮数达到此值 → 晋升。
const PROMO_AGE: u8 = 2;
/// 页 live 字节占比达到此比例(%)→ 整页晋升(page promotion)。
const PAGE_PROMO_RATIO: usize = 50;
/// 老年代字节数达到此值 → 触发 major。
const DEFAULT_MAJOR_THRESHOLD: usize = 32 << 20;
/// 自适应 major 增长因子上限(回收率反馈调节,见 collect_major 步骤 5b)。
const MAJOR_GROWTH_FACTOR_MAX: usize = 4;
/// major 阈值硬顶:活集合单调增长的负载(Splay 建树期)下,自适应因子会
/// 不断推迟 major,没有硬顶则 RSS 无界。`JUSTSCRIPT_GC_MAJOR_CAP_MB` 覆盖。
const DEFAULT_MAJOR_THRESHOLD_CAP: usize = 512 << 20;

// ===== 分配:nursery bump + 老年代逐对象 =====

thread_local! {
    /// bump 快路径缓存(active nursery 页的 top;0 = 无 active 页)。
    /// 无 `RefCell`、无 Vec push:快路径只是一次 TLS 读 + 指针加法。
    static BUMP_TOP: StdCell<usize> = const { StdCell::new(0) };
    /// active 页的分配上限(base + cap)。
    static BUMP_LIMIT: StdCell<usize> = const { StdCell::new(0) };
    /// active 页基址与 `page.used` Cell 的地址 —— 让 `freeze_active_page`
    /// 不经 `HEAP`(GC 期间 HEAP 已被 `borrow_mut`,再 borrow 会死锁)。
    static BUMP_BASE: StdCell<usize> = const { StdCell::new(0) };
    static BUMP_USED_PTR: StdCell<usize> = const { StdCell::new(0) };
}

/// 分配并登记一个 `GcBox<T>`,返回其 `Gc<T>` 句柄。
///
/// **自动 GC 不在此处触发**:分配点可能在任意深度(native 内、对象构造
/// 中途),彼时大量值只被 Rust 局部/`Vec` 持有,不在任何根里。自动触发
/// 只发生在 [`maybe_collect`] —— 由最外层字节码 dispatch 在 opcode 边界
/// (任何 native 链都已返回、frames 精确根完备)调用。
pub(crate) fn alloc<T: GcObject + 'static>(value: T) -> Gc<T> {
    let layout = Layout::new::<GcBox<T>>();
    debug_assert!(layout.size() > 0);
    let stride = (layout.size() + GC_ALIGN - 1) & !(GC_ALIGN - 1);
    // 对齐超限的对象走老年代逐对象路径(std::alloc 满足任意 align)。
    if layout.align() > GC_ALIGN || stride > LARGE_STRIDE {
        return alloc_old(layout, value);
    }
    let top = BUMP_TOP.with(|t| t.get());
    let limit = BUMP_LIMIT.with(|l| l.get());
    let raw = if top != 0 && top + stride <= limit {
        BUMP_TOP.with(|t| t.set(top + stride));
        top as *mut GcBox<T>
    } else {
        // 慢路径:开新页(冻结当前 active 页),再重试一次 bump。
        let top = open_new_page(stride);
        if top == 0 {
            return alloc_old(layout, value);
        }
        BUMP_TOP.with(|t| t.set(top + stride));
        top as *mut GcBox<T>
    };
    unsafe {
        ptr::write(
            &mut (*raw).header,
            GcHeader {
                trace_fn: trace_gcbox::<T>,
                drop_fn: drop_gcbox::<T>,
                weaken_fn: weaken_gcbox::<T>,
                layout,
                mark: StdCell::new(0),
                gen: StdCell::new(0),
                dirty: StdCell::new(false),
                age: StdCell::new(0),
            },
        );
        ptr::write(&mut (*raw).cell, RefCell::new(value));
    }
    let nn = unsafe { NonNull::new_unchecked(raw) };
    Gc::from_raw(nn)
}

/// 老年代逐对象分配(大对象 / 超对齐对象)。
fn alloc_old<T: GcObject + 'static>(layout: Layout, value: T) -> Gc<T> {
    let raw = unsafe { std::alloc::alloc(layout) as *mut GcBox<T> };
    if raw.is_null() {
        std::alloc::handle_alloc_error(layout);
    }
    unsafe {
        ptr::write(
            &mut (*raw).header,
            GcHeader {
                trace_fn: trace_gcbox::<T>,
                drop_fn: drop_gcbox::<T>,
                weaken_fn: weaken_gcbox::<T>,
                layout,
                mark: StdCell::new(0),
                // 逐对象路径直接归老年代:不进 nursery,无晋升过程。
                gen: StdCell::new(1),
                dirty: StdCell::new(false),
                age: StdCell::new(0),
            },
        );
        ptr::write(&mut (*raw).cell, RefCell::new(value));
    }
    let nn = unsafe { NonNull::new_unchecked(raw) };
    let hdr = nn.cast();
    HEAP.with(|h| {
        let mut h = h.borrow_mut();
        h.old_allocations.push(hdr);
        h.old_bytes += (layout.size() + GC_ALIGN - 1) & !(GC_ALIGN - 1);
    });
    // 构造期的 value 可能引用既有 young 对象 —— old→young 边必须在
    // remembered set 里(minor 的无条件扫描才能发现这些子引用)。
    unsafe { hdr.as_ref() }.set_dirty();
    REMEMBERED.with(|r| r.borrow_mut().push(hdr));
    Gc::from_raw(nn)
}

/// 冻结当前 active 页(把 TLS bump 指针固化回页记录)。GC 与开新页前
/// 调用。经 TLS 里的 `used` Cell 地址直写,不经 `HEAP` —— GC 期间 HEAP
/// 已被 `borrow_mut`。
fn freeze_active_page() {
    let top = BUMP_TOP.with(|t| t.get());
    if top == 0 {
        return; // 无 active 页。
    }
    let base = BUMP_BASE.with(|b| b.get());
    let used_ptr = BUMP_USED_PTR.with(|p| p.get()) as *const StdCell<usize>;
    debug_assert!(top >= base && top <= base + PAGE_SIZE);
    unsafe { (*used_ptr).set(top - base) };
}

/// 阶段7b:256KB 页池。nursery/old 页释放时进池(上限 32 页 = 8MB),
/// `open_new_page` 优先复用 —— 免 malloc/dealloc 与内核清零
/// (Splay 画像 `clear_page_erms` 6.2%)。正确性:重用页的旧对象尸体
/// (含 DEAD 墓碑 header)无害 —— bump 分配顺序覆盖,`for_each` 只走
/// `[base, used)` 且 DEAD 槽本来就跳过;析构在页释放前已完成。
struct PagePool(Vec<NonNull<u8>>);

impl Drop for PagePool {
    fn drop(&mut self) {
        // TLS teardown drops the vector but cannot reclaim allocations
        // represented only by NonNull handles. Every cached page is empty.
        for page in self.0.drain(..) {
            release_page(page);
        }
    }
}

thread_local! {
    static PAGE_POOL: RefCell<PagePool> = const { RefCell::new(PagePool(Vec::new())) };
}
const PAGE_POOL_CAP: usize = 32;

fn page_from_pool() -> Option<usize> {
    PAGE_POOL.with(|pool| pool.borrow_mut().0.pop()).map(|p| p.as_ptr() as usize)
}

fn release_page(base: NonNull<u8>) {
    // SAFETY: only full-size pages allocated with this layout enter the pool.
    // Transferring a page to the active heap removes it from the pool.
    unsafe {
        std::alloc::dealloc(
            base.as_ptr(),
            Layout::from_size_align(PAGE_SIZE, GC_ALIGN).unwrap(),
        );
    }
}

fn page_to_pool(base: NonNull<u8>) {
    PAGE_POOL.with(|pool| {
        let mut pool = pool.borrow_mut();
        if pool.0.len() < PAGE_POOL_CAP {
            pool.0.push(base);
        } else {
            drop(pool);
            release_page(base);
        }
    });
}

/// 开一个新的 nursery 页并设为 active,返回新 top(0 = 无法容纳,调用方
/// 应回退老年代路径)。
fn open_new_page(stride: usize) -> usize {
    if stride > PAGE_SIZE {
        return 0;
    }
    freeze_active_page();
    let base_addr = match page_from_pool() {
        Some(base) => base,
        None => {
            let layout = Layout::from_size_align(PAGE_SIZE, GC_ALIGN).expect("page layout");
            let base = unsafe { std::alloc::alloc(layout) };
            if base.is_null() {
                std::alloc::handle_alloc_error(layout);
            }
            base as usize
        }
    };
    HEAP.with(|h| {
        let mut h = h.borrow_mut();
        h.allocated_since_minor += PAGE_SIZE;
        h.pages.push(Page {
            base: unsafe { NonNull::new_unchecked(base_addr as *mut u8) },
            used: StdCell::new(0),
            cap: PAGE_SIZE,
        });
        // push 之后取地址(Vec realloc 可能移动 Page;此指针在下一次
        // open_new_page 的 freeze 后即失效重设)。
        let page = h.pages.last().expect("just pushed");
        BUMP_USED_PTR.with(|p| p.set(&page.used as *const StdCell<usize> as usize));
    });
    BUMP_BASE.with(|b| b.set(base_addr));
    BUMP_TOP.with(|t| t.set(base_addr));
    BUMP_LIMIT.with(|l| l.set(base_addr + PAGE_SIZE));
    base_addr
}

/// 一个 nursery/晋升页:bump 分配区域 `[base, base+used)` 可线性遍历
/// (对象 16 对齐,header 自带 stride)。
struct Page {
    base: NonNull<u8>,
    used: StdCell<usize>,
    cap: usize,
}

impl Page {
    /// 遍历页内全部**存活槽位**的对象 header(墓碑槽跳过,但 stride 仍读
    /// 得到 —— header 不因析构消失)。
    fn for_each<F: FnMut(&GcHeader)>(&self, mut f: F) {
        let base = self.base.as_ptr() as usize;
        let mut off = 0;
        let used = self.used.get();
        while off < used {
            let hdr = unsafe { &*((base + off) as *const GcHeader) };
            if !hdr.is_dead_slot() {
                f(hdr);
            }
            off += hdr.stride();
        }
    }

    fn dealloc(self) {
        // 阶段7b:优先回池复用(见 PAGE_POOL);池满走真实释放。
        if self.cap == PAGE_SIZE {
            page_to_pool(self.base);
        } else {
            unsafe {
                std::alloc::dealloc(
                    self.base.as_ptr(),
                    Layout::from_size_align(self.cap, GC_ALIGN).unwrap(),
                );
            }
        }
    }
}

/// 写屏障(粗粒度):old 对象的可变借用进入 remembered set。young 对象
/// 不记录 —— minor 每轮全扫 nursery。O(1)(dirty 位去重,TLS 只在首次)。
pub(crate) fn write_barrier(hdr: NonNull<GcHeader>) {
    let h = unsafe { hdr.as_ref() };
    if h.is_old() && !h.is_dirty() {
        h.set_dirty();
        REMEMBERED.with(|r| r.borrow_mut().push(hdr));
    }
}

/// 弱容器登记:持弱边槽(WeakRef/WeakMap/WeakSet/FinalizationRegistry)
/// 的对象在此登记,GC 弱处理阶段只扫这张表(而非全堆)。槽由少数内部
/// 构造点设置,登记点与之同步。
pub fn register_weak_container(hdr: NonNull<GcHeader>) {
    WEAK_CONTAINERS.with(|w| w.borrow_mut().push(hdr));
}

// ===== root provider(Interpreter 注册持久根,栈式)=====

type RootProviderFn = fn(usize, &mut dyn Visitor);

thread_local! {
    /// 栈式:嵌套 Interpreter(dynamic import / shadow realm 可嵌套执行)注册
    /// 时压栈,结束时弹栈恢复外层 —— 只 clear 顶层会把外层 Interpreter 的
    /// 根弄丢,之后触发 GC 就是大面积误回收。
    static ROOT_PROVIDERS: RefCell<Vec<(usize, RootProviderFn)>> = const { RefCell::new(Vec::new()) };
}

/// 注册持久根遍历器:`addr` 是 Interpreter 的地址,`f` 在 GC 时被回调以遍历
/// frames / jobs / suspended_* / realm / persistent。GC 在安全点触发,此时
/// Interpreter 存活且冻结,经裸指针重建引用是健全的。
pub fn push_root_provider(addr: usize, f: RootProviderFn) {
    ROOT_PROVIDERS.with(|p| p.borrow_mut().push((addr, f)));
}

/// 弹出最顶层 provider(嵌套 Interpreter 结束时恢复外层)。
pub fn pop_root_provider() {
    ROOT_PROVIDERS.with(|p| {
        p.borrow_mut().pop();
    });
}

fn root_providers_active() -> bool {
    ROOT_PROVIDERS.with(|p| !p.borrow().is_empty())
}

// ===== 额外精确根(thread-local 侧持有的 GC 值)=====

thread_local! {
    /// 额外根遍历器:供宿主(js-vm)登记**不在 Interpreter 里、而在
    /// thread-local 容器中**的 GC 值 —— Interpreter 的 root provider 覆盖
    /// 不到它们,漏登记 = 下一次 GC 误回收(活对象 UAF)。
    static EXTRA_ROOT_TRACERS: RefCell<Vec<Box<dyn Fn(&mut dyn Visitor)>>> =
        const { RefCell::new(Vec::new()) };
}

/// 登记一个额外精确根遍历器(幂等场景由调用方保证;通常进程内一次)。
pub fn add_extra_root_tracer(f: impl Fn(&mut dyn Visitor) + 'static) {
    EXTRA_ROOT_TRACERS.with(|t| t.borrow_mut().push(Box::new(f)));
}

// ===== native 重入深度(native 持值保护)=====

thread_local! {
    /// 当前嵌套的 native(builtin)执行深度。native 的 Rust 局部 —— 包括
    /// `Vec<Value>` 等 Rust 堆容器的内容 —— 既不在 Interpreter 精确根里,
    /// 也不在保守栈扫描范围内(栈扫描只见栈)。因此**自动 GC 只允许在
    /// `native_depth == 0`(纯字节码层)触发**:彼时 frames/persistent 是
    /// 完备的精确根,opcode 局部在 Rust 栈上可被保守扫描覆盖,native 持值
    /// 不存在存活 —— 由 [`NativeScope`] 维护。
    static NATIVE_DEPTH: StdCell<u32> = const { StdCell::new(0) };
}

/// 进入 native 执行的作用域标记(RAII):期间禁止自动 GC。
pub struct NativeScope {
    _private: (),
}

impl NativeScope {
    pub fn enter() -> NativeScope {
        NATIVE_DEPTH.with(|d| d.set(d.get() + 1));
        NativeScope { _private: () }
    }
}

impl Drop for NativeScope {
    fn drop(&mut self) {
        NATIVE_DEPTH.with(|d| d.set(d.get() - 1));
    }
}

pub(crate) fn native_depth() -> u32 {
    NATIVE_DEPTH.with(|d| d.get())
}

// ===== 手动 GC 安全点化 =====

thread_local! {
    /// `$262.gc()` 等手动回收在非安全点(native 回调链内,
    /// native_depth > 1)被调用时记此标志,由最外层 dispatch 的 opcode
    /// 边界代为执行 —— 外层 native 的 Rust 堆缓冲(`Vec<Value>` 等)
    /// 不在任何根里,彼时直接回收会误回收(见 [`maybe_collect`] 的
    /// 同类门槛)。这是**所有**手动回收入口的统一安全通道。
    static GC_REQUESTED: StdCell<bool> = const { StdCell::new(false) };
    static MINOR_REQUESTED: StdCell<bool> = const { StdCell::new(false) };
}

/// 请求一次完整回收:安全点(native_depth ≤ 1)时立即执行,否则延迟到
/// 最外层 opcode 边界(由解释器消费 [`take_gc_request`])。
pub fn request_gc() {
    if native_depth() <= 1 {
        collect_major_now();
    } else {
        GC_REQUESTED.with(|g| g.set(true));
    }
}

/// 取走延迟 major 请求(有则返回 true 并清标志)。
pub fn take_gc_request() -> bool {
    GC_REQUESTED.with(|g| g.replace(false))
}

/// 取走延迟 minor 请求。
pub fn take_minor_request() -> bool {
    MINOR_REQUESTED.with(|g| g.replace(false))
}

// ===== 收集器 =====

/// mark 阶段的遍历器:标记入队,由工作队列驱动 `Trace`。
/// `mark_value` 区分标记来源:1 = 精确根(强可达),3 = 仅栈扫描保留。
/// `minor` 模式下 old 对象仅当 dirty(remembered)时被穿透,其余跳过
/// —— 老年代不参与 young 的可达性闭包。
// A key can be shared by any number of weak maps. Store a linked list
// per key in a single arena to avoid allocating a Vec per entry. Neither
// an unmarked key nor its waiting values are GC roots.
#[derive(Default)]
struct Ephemerons {
    heads: rustc_hash::FxHashMap<NonNull<GcHeader>, usize>,
    waiting: Vec<(crate::value::Value, Option<usize>)>,
}

struct MarkingVisitor<'a> {
    queue: &'a mut Vec<NonNull<GcHeader>>,
    mark_value: u8,
    minor: bool,
    stats: Option<&'a mut MarkStats>,
    pending: Option<&'a mut Ephemerons>,
}

impl Visitor for MarkingVisitor<'_> {
    fn visit_ephemeron(&mut self, key: &crate::value::Value, value: &crate::value::Value) {
        // Minor collections retain old objects and may find young keys in
        // the later conservative scan. Preserve values across both phases.
        // Symbols are non-GC identities in this runtime.
        if !self.minor {
            if let Some(header) = weak_target_header(key) {
                if !unsafe { header.as_ref() }.is_strongly_marked() {
                    // Major weak cleanup discards even stack-only keys.
                    if self.mark_value == 3 {
                        return;
                    }
                    if let Some(pending) = self.pending.as_deref_mut() {
                        let previous = pending.heads.insert(header, pending.waiting.len());
                        pending.waiting.push((value.clone(), previous));
                        return;
                    }
                }
            }
        }
        self.visit_value(value);
    }

    fn visit_gc(&mut self, header: NonNull<GcHeader>) {
        let h = unsafe { header.as_ref() };
        if self.minor && h.is_old() && !h.is_dirty() {
            return;
        }
        if !h.is_marked() {
            h.mark.set(self.mark_value);
            if let Some(s) = self.stats.as_deref_mut() {
                s.objects += 1;
                s.bytes += h.stride();
            }
            self.queue.push(header);
        }
    }
}

/// 排空 mark 工作队列(驱动的子对象继承同一标记来源)。
fn drain_mark_queue(queue: &mut Vec<NonNull<GcHeader>>, mark_value: u8, minor: bool) {
    drain_mark_queue_stats(queue, mark_value, minor, None)
}

fn drain_mark_queue_stats(
    queue: &mut Vec<NonNull<GcHeader>>,
    mark_value: u8,
    minor: bool,
    mut stats: Option<&mut MarkStats>,
) {
    let mut pending = Ephemerons::default();
    while let Some(h) = queue.pop() {
        // Marking a value can in turn make another key reachable. Process
        // the resulting graph on the existing worklist without recursion
        // or repeated scans of every map.
        let mut wake = if pending.heads.is_empty() {
            None
        } else {
            pending.heads.remove(&h)
        };
        let mut visitor = MarkingVisitor {
            queue,
            mark_value,
            minor,
            stats: stats.as_deref_mut(),
            pending: None,
        };
        while let Some(index) = wake {
            let (value, previous) = &pending.waiting[index];
            visitor.visit_value(value);
            wake = *previous;
        }
        visitor.pending = Some(&mut pending);
        unsafe { h.as_ref().trace(&mut visitor) };
    }
}

/// 晋升探针:对象是否持有 young 直接子引用。只看一层(间接子引用由
/// 各自对象的同款检查覆盖)。non-moving 分代的正确性关键 —— 晋升持有
/// young 引用的对象会丢失 old→young 边(young→young 写入无屏障)。
struct HasYoungChild {
    found: bool,
}

impl Visitor for HasYoungChild {
    fn visit_gc(&mut self, header: NonNull<GcHeader>) {
        if !unsafe { header.as_ref() }.is_old() {
            self.found = true;
        }
    }
}

fn has_young_child(hdr: &GcHeader) -> bool {
    let mut probe = HasYoungChild { found: false };
    unsafe { hdr.trace(&mut probe) };
    probe.found
}

/// mark 阶段统计:标记对象数与字节(mark 命中时累加,GC 期间才发生,
/// 不影响 mutator)。
struct MarkStats {
    objects: usize,
    bytes: usize,
}

/// 一轮 GC 的画像(Phase 3 五指标的数据源)。
#[derive(Clone, Copy, Debug)]
pub struct GcPassStats {
    pub kind: GcKind,
    /// 本轮暂停时长(mutator 全停)。
    pub pause: std::time::Duration,
    /// 本轮触发前自上次回收的新分配字节(分配吞吐的分母)。
    pub allocated: usize,
    /// mark 阶段标记的对象数 / 字节(bytes traced 指标)。
    pub marked_objects: usize,
    pub marked_bytes: usize,
    /// 本轮回收对象数。
    pub collected: usize,
    /// 本轮回收字节(析构的 dead 对象 stride 和 —— 回收率/自适应阈值的口径)。
    pub collected_bytes: usize,
    /// 本轮晋升对象数(promotion rate 指标)。
    pub promoted: usize,
    /// 本轮消费的 remembered set 大小(写屏障压力指标)。
    pub remembered: usize,
    /// 阶段分解(Phase 3 瓶颈定位):clear / mark(含栈扫描与根遍历) /
    /// weak(弱处理+修剪)/ settle(析构+晋升决策)。
    pub phase_clear_us: u64,
    pub phase_mark_us: u64,
    pub phase_weak_us: u64,
    pub phase_settle_us: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GcKind {
    Minor,
    Major,
}

/// `JUSTSCRIPT_GC_TRACE=1` 时每轮 GC 打印一行(对标 V8 --trace-gc)。
fn trace_gc_pass(s: GcPassStats) {
    if !TRACE_GC.with(|t: &bool| *t) {
        return;
    }
    let kind = match s.kind {
        GcKind::Minor => "minor",
        GcKind::Major => "major",
    };
    if s.phase_clear_us + s.phase_mark_us + s.phase_weak_us + s.phase_settle_us > 0 {
        eprintln!(
            "[gc:{kind}] phases clear={:.2}ms mark={:.2}ms weak={:.2}ms settle={:.2}ms",
            s.phase_clear_us as f64 / 1e3,
            s.phase_mark_us as f64 / 1e3,
            s.phase_weak_us as f64 / 1e3,
            s.phase_settle_us as f64 / 1e3,
        );
    }
    eprintln!(
        "[gc:{kind}] pause={:.3}ms alloc={:.1}KiB marked={} objects / {:.1}KiB collected={} / {:.1}KiB promoted={} remembered={}",
        s.pause.as_secs_f64() * 1e3,
        s.allocated as f64 / 1024.0,
        s.marked_objects,
        s.marked_bytes as f64 / 1024.0,
        s.collected,
        s.collected_bytes as f64 / 1024.0,
        s.promoted,
        s.remembered,
    );
}

thread_local! {
    static TRACE_GC: bool = std::env::var_os("JUSTSCRIPT_GC_TRACE").is_some();
}

/// 把全部精确根(ROOT_STACK + providers + cleanup 队列)喂给 visitor。
fn visit_precise_roots(queue: &mut Vec<NonNull<GcHeader>>, minor: bool) {
    visit_precise_roots_stats(queue, minor, None)
}

fn visit_precise_roots_stats(
    queue: &mut Vec<NonNull<GcHeader>>,
    minor: bool,
    mut stats: Option<&mut MarkStats>,
) {
    let mut visitor = MarkingVisitor {
        queue,
        mark_value: 1,
        minor,
        stats: stats.as_deref_mut(),
        pending: None,
    };
    crate::gc::root::trace_host_roots(&mut visitor);
    crate::gc::root::with_roots(|roots| {
        for v in roots {
            visitor.visit_value(v);
        }
    });
    ROOT_PROVIDERS.with(|p| {
        for (addr, f) in p.borrow().iter() {
            f(*addr, &mut visitor);
        }
    });
    PENDING_FINALIZATION.with(|p| {
        for (callback, held) in p.borrow().iter() {
            visitor.visit_value(callback);
            visitor.visit_value(held);
        }
    });
    EXTRA_ROOT_TRACERS.with(|t| {
        for f in t.borrow().iter() {
            f(&mut visitor);
        }
    });
}

/// GC 堆。持有分代分配记录与回收配置。
pub struct GcHeap {
    /// nursery 页(active 页在末尾;GC 后全部冻结)。
    pub(crate) pages: Vec<Page>,
    /// 已晋升的整页(对象 gen=old,页空间不再 bump)。
    pub(crate) old_pages: Vec<Page>,
    /// 老年代逐对象管理(大对象 / 超对齐)。
    pub(crate) old_allocations: Vec<NonNull<GcHeader>>,
    pub(crate) old_bytes: usize,
    /// 自上次 minor 以来的**新增**分配字节(页粒度计数,open_new_page 时
    /// += PAGE_SIZE)。不能用 pages.used 求和替代 —— 冻结保留页的 used
    /// 不会随 minor 消失,求和会让触发条件永远为真(每 opcode 一轮 minor)。
    pub(crate) allocated_since_minor: usize,
    /// 触发 major 的老年代字节阈值;`usize::MAX` = 永不自动触发。
    pub(crate) major_threshold: usize,
    /// major 阈值硬顶(自适应因子推迟 major 的边界;防 RSS 失控)。
    pub(crate) major_threshold_cap: usize,
    /// 自适应 major 增长因子(2=基线,按上轮回收率反馈调节)。
    /// `JUSTSCRIPT_GC_MAJOR_FACTOR` 钉死后不再自适应(回归一键回退)。
    pub(crate) major_growth_factor: usize,
    pub(crate) major_factor_pinned: bool,
    /// 诊断:累计回收对象数 / minor 轮数 / 晋升对象数 / 页晋升数。
    pub(crate) collected_count: usize,
    pub(crate) minor_count: usize,
    pub(crate) promoted_count: usize,
    pub(crate) page_promoted_count: usize,
    /// mark 工作队列的跨轮复用槽(take → clear → 排空后放回):每轮
    /// `Vec::new()` 从零 grow 的扩容拷贝曾占全套件画像 ~1.2%
    /// (`RawVec::grow_one`,2026-08-22 profile)。queue 与 stack_queue
    /// 串行使用,共用一槽。
    pub(crate) mark_scratch: Vec<NonNull<GcHeader>>,
    // A host root tracer may unwind. In that case the next collection
    // must discard partial marks and trace even clean old objects.
    marking: bool,
    /// Phase 3 画像:最近一轮 minor/major 的画像与累计 GC 暂停。
    pub(crate) last_minor: Option<GcPassStats>,
    pub(crate) last_major: Option<GcPassStats>,
    pub(crate) total_gc_time: std::time::Duration,
}

impl GcHeap {
    fn new() -> GcHeap {
        // 诊断开关:`JUSTSCRIPT_GC_OFF=1` 禁用自动回收(隔离 GC 引入的故障)。
        let major_threshold = if std::env::var_os("JUSTSCRIPT_GC_OFF").is_some() {
            usize::MAX
        } else {
            DEFAULT_MAJOR_THRESHOLD
        };
        GcHeap {
            pages: Vec::new(),
            old_pages: Vec::new(),
            old_allocations: Vec::new(),
            old_bytes: 0,
            allocated_since_minor: 0,
            major_threshold,
            major_threshold_cap: std::env::var("JUSTSCRIPT_GC_MAJOR_CAP_MB")
                .ok()
                .and_then(|v| v.parse::<usize>().ok())
                .map(|mb| mb.max(1) << 20)
                .unwrap_or(DEFAULT_MAJOR_THRESHOLD_CAP),
            major_growth_factor: std::env::var("JUSTSCRIPT_GC_MAJOR_FACTOR")
                .ok()
                .and_then(|v| v.parse::<usize>().ok())
                .filter(|f| (2..=MAJOR_GROWTH_FACTOR_MAX).contains(f))
                .unwrap_or(2),
            major_factor_pinned: std::env::var_os("JUSTSCRIPT_GC_MAJOR_FACTOR").is_some(),
            collected_count: 0,
            minor_count: 0,
            promoted_count: 0,
            last_minor: None,
            last_major: None,
            total_gc_time: std::time::Duration::ZERO,
            page_promoted_count: 0,
            mark_scratch: Vec::new(),
            marking: false,
        }
    }

    /// 当前存活的分配对象数(测试/诊断用;遍历页,低频调用)。
    pub fn allocation_count() -> usize {
        freeze_active_page(); // active 页的 bump 进度固化后方可遍历。
        HEAP.with(|h| {
            let h = h.borrow();
            let mut n = h.old_allocations.len();
            for p in h.pages.iter().chain(h.old_pages.iter()) {
                p.for_each(|_| n += 1);
            }
            n
        })
    }

    /// 累计回收的对象数(测试/诊断用)。
    pub fn collected_total() -> usize {
        HEAP.with(|h| h.borrow().collected_count)
    }

    /// 累计 minor GC 轮数(测试/诊断用)。
    pub fn minor_gc_count() -> usize {
        HEAP.with(|h| h.borrow().minor_count)
    }

    /// 累计晋升对象数(测试/诊断用)。
    pub fn promoted_total() -> usize {
        HEAP.with(|h| h.borrow().promoted_count)
    }

    /// 累计整页晋升次数(测试/诊断用)。
    pub fn page_promotion_total() -> usize {
        HEAP.with(|h| h.borrow().page_promoted_count)
    }

    /// 当前老年代记账字节(old_pages live + old_allocations stride;
    /// 测试守恒性用)。
    pub fn old_bytes() -> usize {
        HEAP.with(|h| h.borrow().old_bytes)
    }

    /// 最近一轮 minor / major 的画像(Phase 3 五指标数据源)。
    pub fn last_minor_stats() -> Option<GcPassStats> {
        HEAP.with(|h| h.borrow().last_minor)
    }

    pub fn last_major_stats() -> Option<GcPassStats> {
        HEAP.with(|h| h.borrow().last_major)
    }

    /// 累计 GC 暂停时长(mutator overhead = total_gc_time / wall clock)。
    pub fn total_gc_time() -> std::time::Duration {
        HEAP.with(|h| h.borrow().total_gc_time)
    }

    /// nursery 自上次 minor 以来的新增分配字节。**页粒度计数**:
    /// `open_new_page` 时按整页(含尚未 bump 的部分)预付 —— active 页的
    /// bump 进度是预付额的子集,不能再加差值(否则最多重复计一页,
    /// 触发条件虚高约 6%)。
    fn nursery_allocated(&self) -> usize {
        self.allocated_since_minor
    }

    // ===== minor GC =====

    /// 年轻代回收:只标 young(remembered old 穿透),页结算 + 晋升。
    pub fn collect_minor(&mut self) {
        if self.marking {
            return self.collect_major();
        }
        self.marking = true;
        let started = std::time::Instant::now();
        let mut phase_clear = std::time::Duration::ZERO;
        let mut phase_mark = std::time::Duration::ZERO;
        let mut phase_weak = std::time::Duration::ZERO;
        let mut phase_settle = std::time::Duration::ZERO;
        let allocated = self.allocated_since_minor;
        let remembered_len = REMEMBERED.with(|r| r.borrow().len());
        freeze_active_page();
        self.minor_count += 1;
        // 1. clear:**无需全堆复位白** —— 上一轮 settle 已把存活对象复位
        // 白、dead 对象置 DEAD 墓碑(for_each 跳过),remembered 的残留标记
        // 在阶段 5 清理;fresh 分配初始即白。只清 remembered(本轮 mark 可
        // 能复用其旧标记值)。profile:删掉全页 clear 省约 25% minor 暂停。
        let t = std::time::Instant::now();
        REMEMBERED.with(|r| {
            for hdr in r.borrow().iter() {
                unsafe { hdr.as_ref() }.mark_white();
            }
        });
        phase_clear = t.elapsed();
        // 2. mark:精确根 → young 闭包。**remembered set 无条件扫描**
        // (不依赖可达性):old→old→young 链的中间 old 非 dirty 不追,
        // dirty A 的 young 引用只能经 remembered 穿透发现。
        let t = std::time::Instant::now();
        let mut queue = std::mem::take(&mut self.mark_scratch);
        queue.clear();
        let mut stats = MarkStats { objects: 0, bytes: 0 };
        visit_precise_roots_stats(&mut queue, true, Some(&mut stats));
        REMEMBERED.with(|r| {
            // Enqueue only. Tracing starts after releasing the list borrow.
            for &hdr in r.borrow().iter() {
                let mut v = MarkingVisitor {
                    queue: &mut queue,
                    mark_value: 1,
                    minor: true,
                    stats: Some(&mut stats),
                    pending: None,
                };
                v.visit_gc(hdr);
            }
        });
        drain_mark_queue_stats(&mut queue, 1, true, Some(&mut stats));
        // 2b. 保守栈扫描(nursery 地址表):命中标 STACK_ONLY(3)。
        // queue 已排空(len=0,容量保留),复用作栈扫描队列。
        debug_assert!(queue.is_empty());
        {
            let mut visitor = MarkingVisitor {
                queue: &mut queue,
                mark_value: 3,
                minor: true,
                stats: None,
                pending: None,
            };
            conservative_stack_scan(self, &mut visitor, true);
        }
        drain_mark_queue(&mut queue, 3, true);
        debug_assert!(queue.is_empty());
        self.mark_scratch = queue; // 容量跨轮保留
        phase_mark = t.elapsed();
        // 3. 弱边处理:目标 = young 且未标(含 STACK_ONLY)。
        let t = std::time::Instant::now();
        let pending = self.process_weak_edges(true);
        if !pending.is_empty() {
            PENDING_FINALIZATION.with(|p| p.borrow_mut().extend(pending));
        }
        // 3.5 弱容器表修剪:young 死容器出表(old 恒活;mark 未复位)。
        WEAK_CONTAINERS.with(|w| {
            w.borrow_mut().retain(|hdr| {
                let h = unsafe { hdr.as_ref() };
                h.is_old() || h.is_marked()
            });
        });
        phase_weak = t.elapsed();
        // 4. 页结算:析构 dead、age 晋升、page promotion、全死页释放。
        let t = std::time::Instant::now();
        let collected_before = self.collected_count;
        let promoted_before = self.promoted_count;
        let old_pages = std::mem::take(&mut self.pages);
        let mut reclaimed_bytes = 0usize;
        for page in old_pages {
            reclaimed_bytes += self.settle_nursery_page(page);
        }
        // active 页失效(TLS 复位;下次分配开新页),分配计数重置。
        self.allocated_since_minor = 0;
        BUMP_TOP.with(|t| t.set(0));
        BUMP_LIMIT.with(|l| l.set(0));
        // 5. remembered 消费:**仍持 young 子引用的对象保留**(old→young
        // 边跨轮有效 —— 一次性清空会把"无人再写的活跃边"漏掉:下轮
        // minor 该对象不 dirty 不被扫描,其 young 目标无人标记被回收。
        // for-of 大数组实锤:old local cell 持 young 数组,第 2 轮 minor
        // 误回收 → SEGV。`has_young_child` 与晋升探针同款(一层;间接
        // 子引用由各自对象的同款检查覆盖)。无 young 子引用的才复位
        // dirty 并移出 —— 稳态下边随目标晋升自然消亡。
        REMEMBERED.with(|r| {
            // Compact in place without holding a RefCell borrow across
            // tracing. Preserve writes registered by a reentrant visitor.
            let mut keep=std::mem::take(&mut *r.borrow_mut());
            keep.retain(|hdr| {
                let h=unsafe{hdr.as_ref()};
                h.mark_white();
                if has_young_child(h) {return true;}
                h.clear_dirty();
                false
            });
            keep.append(&mut *r.borrow_mut());
            if keep.capacity() > 4096 && keep.len() < keep.capacity()/8 {
                keep.shrink_to(4096.max(keep.len()*2));
            }
            *r.borrow_mut() = keep;
        });
        self.marking = false;
        phase_settle = t.elapsed();
        // 6. 统计:trace 输出(对标 V8 --trace-gc)+ 轮次统计入账。
        let elapsed = started.elapsed();
        let collected = self.collected_count - collected_before;
        let promoted = self.promoted_count - promoted_before;
        self.last_minor = Some(GcPassStats {
            kind: GcKind::Minor,
            pause: elapsed,
            allocated,
            marked_objects: stats.objects,
            marked_bytes: stats.bytes,
            collected,
            collected_bytes: reclaimed_bytes,
            promoted,
            remembered: remembered_len,
            phase_clear_us: phase_clear.as_micros() as u64,
            phase_mark_us: phase_mark.as_micros() as u64,
            phase_weak_us: phase_weak.as_micros() as u64,
            phase_settle_us: phase_settle.as_micros() as u64,
        });
        self.total_gc_time += elapsed;
        trace_gc_pass(self.last_minor.expect("just set"));
    }

    /// 一张 nursery 页的 minor 结算:析构 dead 对象、存活者 age+1;达到
    /// 晋升年龄或页 live ratio 超阈值(page promotion)的**无 young 直接
    /// 子引用**对象就地晋升 —— young→young 写入无屏障,晋升持有 young
    /// 引用的对象会丢失 old→young 边(见模块文档)。页内全部存活对象
    /// 均为 old 时整页转老年代;全死页释放;否则冻结保留在 nursery。
    fn settle_nursery_page(&mut self, page: Page) -> usize {
        let base = page.base.as_ptr() as usize;
        // 第一遍:析构 dead,收集存活(偏移),计算 live 字节。
        // (预分配半页对象数的下界,免每页从零 grow。)
        let mut live: Vec<usize> = Vec::with_capacity(256);
        let mut live_bytes = 0usize;
        let mut dead_bytes = 0usize;
        let mut off = 0;
        let used = page.used.get();
        while off < used {
            let hdr = unsafe { &*((base + off) as *const GcHeader) };
            if hdr.is_dead_slot() {
                // 先前轮次析构的墓碑槽:跳过(其 mark=4 会被 is_marked 误判)。
            } else if hdr.is_old() {
                // 已晋升对象滞留在 nursery 页:其存活由 major 管理,minor
                // **无条件保留**(old 非 dirty 不会被标记,误当 dead 析构
                // 是活对象 UAF 的根源)。
                live.push(off);
                live_bytes += hdr.stride();
            } else if hdr.is_marked() {
                live.push(off);
                live_bytes += hdr.stride();
            } else {
                self.collected_count += 1;
                dead_bytes += hdr.stride();
                unsafe {
                    GcHeader::drop_in_place(NonNull::new_unchecked((base + off) as *mut GcHeader))
                };
                hdr.mark_dead();
            }
            off += hdr.stride();
        }
        if live_bytes == 0 {
            page.dealloc();
            return dead_bytes;
        }
        // 第二遍:age+1、晋升决策。
        let promo_by_ratio = live_bytes * 100 >= page.cap * PAGE_PROMO_RATIO;
        let mut has_young_live = false;
        for off in &live {
            let hdr = unsafe { &*((base + off) as *const GcHeader) };
            hdr.bump_age();
            hdr.mark_white();
            if !hdr.is_old() {
                let can_promote = hdr.age() >= PROMO_AGE || promo_by_ratio;
                if can_promote {
                    // 引用环上的对象(prototype↔constructor 是 JS 最常见的
                    // 环)互相看到 young child,旧版"无 young child 才晋升"
                    // 的前置条件在环上永远不成立 —— 晋升整体停摆,幸存者
                    // 每轮 minor 全量重扫(实测 marked 50k+ 线性涨、
                    // promoted=0)。改为照常晋升,把仍持 young 边的对象登记
                    // remembered:下轮 minor 经 remembered 穿透标记其 young
                    // 子引用;第 5 步清理会在子引用晋升后自动出表,稳态
                    // 收敛(与写屏障同一条 old→young 维护通道)。
                    let young_child = has_young_child(hdr);
                    hdr.make_old();
                    self.promoted_count += 1;
                    if young_child && !hdr.is_dirty() {
                        hdr.set_dirty();
                        REMEMBERED.with(|r| {
                            r.borrow_mut().push(NonNull::from(hdr));
                        });
                    }
                } else {
                    has_young_live = true;
                }
            }
        }
        if has_young_live {
            // 冻结保留在 nursery(dead 空间不再复用,页在后续轮次晋升
            // 或全死释放)。
            self.pages.push(page);
        } else {
            // 页内全部存活对象已 old → 整页转老年代(page promotion)。
            self.page_promoted_count += 1;
            self.old_bytes += live_bytes;
            self.old_pages.push(page);
        }
        dead_bytes
    }

    // ===== major GC =====

    /// 全堆回收:两代 mark-sweep + 弱处理;nursery 幸存者全部晋升。
    /// 诊断:遍历全堆,对强标记对象按 trace_fn 指针分组计数,打印
    /// top 条目。仅 JUSTSCRIPT_GC_HISTO=1 时由 collect_major 调用。
    fn debug_live_histogram(&self) {
        // 已知类型的 trace_fn 指针 → 可读名(同 crate 内可直接比较)。
        let known: [(usize, &str); 7] = [
            (trace_gcbox::<crate::object::ObjectData> as usize, "ObjectData"),
            (trace_gcbox::<crate::value::JsFunction> as usize, "JsFunction"),
            (
                trace_gcbox::<crate::value::JsBigInt> as usize,
                "JsBigInt",
            ),
            (trace_gcbox::<crate::value::JsStr> as usize, "JsStr"),
            (
                trace_gcbox::<crate::value::GeneratorState> as usize,
                "GeneratorState",
            ),
            (
                trace_gcbox::<std::collections::HashMap<String, crate::value::DynamicBinding>>
                    as usize,
                "DynamicEnvironment",
            ),
            (0, "?"),
        ];
        let mut histo: std::collections::HashMap<usize, (usize, usize)> =
            std::collections::HashMap::new();
        let mut record = |hdr: &GcHeader| {
            if hdr.is_strongly_marked() {
                let e = histo.entry(hdr.trace_fn as usize).or_insert((0, 0));
                e.0 += 1;
                e.1 += hdr.stride();
            }
        };
        for p in self.pages.iter().chain(self.old_pages.iter()) {
            p.for_each(|h| record(h));
        }
        for h in &self.old_allocations {
            record(unsafe { h.as_ref() });
        }
        let mut rows: Vec<_> = histo.into_iter().collect();
        rows.sort_by_key(|(_, (n, _))| std::cmp::Reverse(*n));
        eprintln!("[gc:histo] strong-live by type (top 12):");
        for (i, (fptr, (n, bytes))) in rows.iter().take(12).enumerate() {
            let name = known
                .iter()
                .find(|(f, _)| *f == *fptr)
                .map(|(_, n)| *n)
                .unwrap_or("unknown");
            eprintln!("[gc:histo]  #{i} {name} count={n} bytes={bytes}");
        }
    }

    pub fn collect_major(&mut self) {
        let started = std::time::Instant::now();
        let allocated = self.allocated_since_minor;
        let remembered_len = REMEMBERED.with(|r| r.borrow().len());
        freeze_active_page();
        // Every completed sweep leaves its survivors white. Minor GC only
        // marks old objects in the remembered set, which is reset during
        // settlement. Fresh slots start white and tombstones stay dead.
        // Reset dirty flags before any old pointer can be swept.
        let t = std::time::Instant::now();
        REMEMBERED.with(|r| {
            for hdr in r.borrow().iter() {
                unsafe { hdr.as_ref() }.clear_dirty();
            }
            r.borrow_mut().clear();
        });
        if std::mem::replace(&mut self.marking, true) {
            // The previous visitor unwound before the sweep reset its marks.
            for page in self.pages.iter().chain(self.old_pages.iter()) {
                page.for_each(GcHeader::mark_white);
            }
            for header in &self.old_allocations {
                unsafe { header.as_ref() }.mark_white();
            }
        }
        #[cfg(debug_assertions)]
        {
            for page in self.pages.iter().chain(self.old_pages.iter()) {
                page.for_each(|h| debug_assert!(!h.is_marked(), "stale page mark"));
            }
            for header in &self.old_allocations {
                debug_assert!(!unsafe { header.as_ref() }.is_marked(), "stale old mark");
            }
        }
        let phase_clear = t.elapsed();
        // 2. mark(两遍):精确根标 1 → 栈扫描标 STACK_ONLY(3)。
        let t = std::time::Instant::now();
        let mut queue = std::mem::take(&mut self.mark_scratch);
        queue.clear();
        let mut stats = MarkStats { objects: 0, bytes: 0 };
        visit_precise_roots_stats(&mut queue, /* minor */ false, Some(&mut stats));
        drain_mark_queue_stats(&mut queue, 1, false, Some(&mut stats));
        // queue 已排空,复用作栈扫描队列(与 minor 同款跨轮容量保留)。
        debug_assert!(queue.is_empty());
        {
            let mut visitor = MarkingVisitor {
                queue: &mut queue,
                mark_value: 3,
                minor: false,
                stats: None,
                pending: None,
            };
            conservative_stack_scan(self, &mut visitor, false);
        }
        drain_mark_queue(&mut queue, 3, false);
        self.mark_scratch = queue;
        let phase_mark = t.elapsed();
        // 2.5 弱边处理(全堆语义:死 = 未被精确根标记)。
        let t = std::time::Instant::now();
        let pending = self.process_weak_edges(false);
        if !pending.is_empty() {
            PENDING_FINALIZATION.with(|p| p.borrow_mut().extend(pending));
        }
        // 2.6 弱容器表修剪:死容器出表(mark 尚未复位,死活已知)。
        WEAK_CONTAINERS.with(|w| {
            w.borrow_mut()
                .retain(|hdr| unsafe { hdr.as_ref() }.is_marked());
        });
        let phase_weak = t.elapsed();
        // 2.7 诊断(SPLAY 泄漏调查):按 trace_fn(类型擦除入口,每类型唯一)
        // 统计强可达对象。fn 地址经 addr2line/nm 反解类型名。
        if std::env::var_os("JUSTSCRIPT_GC_HISTO").is_some() {
            self.debug_live_histogram();
        }
        // 3. sweep。
        let t = std::time::Instant::now();
        let collected_before = self.collected_count;
        let promoted_before = self.promoted_count;
        let mut reclaimed_bytes = 0usize;
        // 3a. 老年代逐对象:dead → 析构 + 释放;live → 复位白。
        let all = std::mem::take(&mut self.old_allocations);
        let mut kept = Vec::with_capacity(all.len());
        for h in all {
            let hdr = unsafe { h.as_ref() };
            if hdr.is_marked() {
                hdr.mark_white();
                hdr.clear_dirty();
                kept.push(h);
            } else {
                self.collected_count += 1;
                // 记账:分配时按 rounded stride 入账,回收时等量减。
                reclaimed_bytes += hdr.stride();
                self.old_bytes = self.old_bytes.saturating_sub(hdr.stride());
                unsafe { GcHeader::drop_in_place(h) };
                unsafe { GcHeader::dealloc(h) };
            }
        }
        self.old_allocations = kept;
        // 3b. 已晋升页:dead 析构(空间不回收,除非整页全死)。
        // 记账:页晋升时按 live_bytes 入账(3c 同),本轮 dead 字节等量减
        // —— 逐轮累减后 old_bytes 恒等于各存活页 live 之和(守恒;旧的
        // `cap - live_bytes` 口径会扣到从未入账的页碎片,虚低甚至恒错)。
        let old_pages = std::mem::take(&mut self.old_pages);
        for page in old_pages {
            let mut live_bytes = 0usize;
            let mut dead_bytes = 0usize;
            page.for_each(|h| {
                if h.is_marked() {
                    live_bytes += h.stride();
                    h.mark_white();
                } else {
                    dead_bytes += h.stride();
                    self.collected_count += 1;
                    unsafe { GcHeader::drop_in_place(NonNull::from(h)) };
                    h.mark_dead();
                }
            });
            reclaimed_bytes += dead_bytes;
            self.old_bytes = self.old_bytes.saturating_sub(dead_bytes);
            if live_bytes == 0 {
                page.dealloc();
            } else {
                self.old_pages.push(page);
            }
        }
        // 3c. nursery 页:major 幸存者全部晋升,整页转 old 或释放。
        let pages = std::mem::take(&mut self.pages);
        for page in pages {
            let mut live_bytes = 0usize;
            let mut dead_bytes = 0usize;
            page.for_each(|h| {
                if h.is_marked() {
                    live_bytes += h.stride();
                    if !h.is_old() {
                        h.make_old();
                        self.promoted_count += 1;
                    }
                    h.mark_white();
                } else {
                    dead_bytes += h.stride();
                    self.collected_count += 1;
                    unsafe { GcHeader::drop_in_place(NonNull::from(h)) };
                    h.mark_dead();
                }
            });
            reclaimed_bytes += dead_bytes;
            if live_bytes == 0 {
                page.dealloc();
            } else {
                self.old_pages.push(page);
                self.old_bytes += live_bytes;
            }
        }
        let phase_sweep = t.elapsed();
        // 5. bump 指针失效(remembered 已在开头消费);nursery 页已全部
        // 转正/释放,分配计数一并清零(minor 触发条件不残留 major 前的量)。
        BUMP_TOP.with(|t| t.set(0));
        BUMP_LIMIT.with(|l| l.set(0));
        self.allocated_since_minor = 0;
        // 5b. 动态 major 阈值:活集合本身超过默认阈值时(长活大对象图,
        // 如数万实例的负载),固定 32MB 会让每次安全点都触发 major(major
        // 不收缩活集合 → old_bytes 不变 → 风暴)。按存活量乘增长因子
        // 重算(下限保持默认),使 major 只在显著增长后再次发生 ——
        // 与 V8/JVM 的堆扩容启发式同构。
        //
        // 增长因子自适应(回收率闭环):开环倍率对两种负载只能选一边 ——
        // Splay 建树期活集合单调增长,2× 让 major 每次都赶在"还没东西
        // 可死"时发生(实测 3 次零回收 major 白费 359ms);而固定 3×/
        // 4× 在高死亡负载下又拖成大死堆(阶段 7 实验 304→221 回退)。
        // 反馈调节:上轮回收率(reclaimed/covered,covered=回收+存活终态)
        // < 5% → 因子翻倍(下次更晚);> 30% → 回落基线 2(及时回收);
        // 阈值基数恒用存活量 —— 死堆不占余量,不会拖延高死亡负载。
        if !self.major_factor_pinned {
            let covered = reclaimed_bytes + self.old_bytes;
            let ratio = reclaimed_bytes as f64 / covered.max(1) as f64;
            self.major_growth_factor = if ratio < 0.05 {
                (self.major_growth_factor * 2).min(MAJOR_GROWTH_FACTOR_MAX)
            } else if ratio > 0.30 {
                2
            } else {
                self.major_growth_factor
            };
        }
        self.major_threshold = self
            .old_bytes
            .saturating_mul(self.major_growth_factor)
            .min(self.major_threshold_cap)
            .max(DEFAULT_MAJOR_THRESHOLD);
        // 6. 统计入账 + trace。
        let elapsed = started.elapsed();
        self.marking = false;
        self.last_major = Some(GcPassStats {
            kind: GcKind::Major,
            pause: elapsed,
            allocated,
            marked_objects: stats.objects,
            marked_bytes: stats.bytes,
            collected: self.collected_count - collected_before,
            collected_bytes: reclaimed_bytes,
            promoted: self.promoted_count - promoted_before,
            remembered: remembered_len,
            phase_clear_us: phase_clear.as_micros() as u64,
            phase_mark_us: phase_mark.as_micros() as u64,
            phase_weak_us: phase_weak.as_micros() as u64,
            // major 口径:settle 列 = sweep(析构+释放+晋升)。
            phase_settle_us: phase_sweep.as_micros() as u64,
        });
        self.total_gc_time += elapsed;
        trace_gc_pass(self.last_major.unwrap());
    }

    /// 弱边处理:只扫弱容器登记表,`minor` 时目标限 young-and-dead。
    fn process_weak_edges(&mut self, minor: bool) -> Vec<crate::gc::PendingCleanup> {
        let mut pending = Vec::new();
        let is_dead = |v: &crate::value::Value| -> bool {
            weak_target_header(v)
                .map(|h| {
                    let hdr = unsafe { h.as_ref() };
                    if minor {
                        // minor 只回收 young;old 恒活。
                        !hdr.is_old() && !hdr.is_marked()
                    } else {
                        // 弱语义只认精确根(栈扫描保留不算活)。
                        !hdr.is_strongly_marked()
                    }
                })
                .unwrap_or(false)
        };
        WEAK_CONTAINERS.with(|w| {
            for hdr in w.borrow().iter() {
                let h = unsafe { hdr.as_ref() };
                // 死容器(minor:young 且未标;major:未标)随其目标一起
                // 消亡,无需处理。major 的 STACK_ONLY(3) 算活。
                //
                // minor 时 **old 弱容器无条件处理**:它本轮未被 `borrow_mut`
                // 就不 dirty,`visit_gc` 直接跳过 → `is_marked()` 为假;若
                // 据此跳过,其 young 目标死亡后弱边永不清理 —— 容器里残留
                // 指向已析构(页可能已 dealloc)对象的悬垂 Value,后续
                // WeakRef.deref / major 的 weak_target_header 即 UAF。与
                // 阶段 3.5 的表修剪条件保持一致(`is_old() || is_marked()`)。
                let live = if minor {
                    h.is_old() || h.is_marked()
                } else {
                    h.is_marked()
                };
                if !live {
                    continue;
                }
                pending.extend(unsafe { h.weaken(&is_dead) });
            }
        });
        pending
    }
}

// ===== 保守栈扫描 =====

thread_local! {
    /// 本线程观测到的最浅(最大地址)栈帧 —— 在最外层引擎入口
    /// (`GcRoots::install`)记录,嵌套安装不覆盖更浅的值。
    static STACK_BASE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// 记录栈底(最浅帧):由最外层执行入口调用。多次调用取更浅者。
pub fn note_stack_base() {
    let anchor = 0u64;
    let here = &anchor as *const u64 as usize;
    STACK_BASE.with(|b| {
        if here > b.get() {
            b.set(here);
        }
    });
}

/// 强制把 callee-saved 寄存器中的活跃值 spill 到栈上:保守栈扫描只能
/// 看到栈,release 优化会把 GC 指针留在寄存器里(漏标 → 误回收 → SEGV)。
/// 以 asm 声明这些寄存器"被写",编译器必须先把其中活跃值保存到栈。
/// Boehm / `gc` crate 的标准做法。
#[cfg(target_arch = "x86_64")]
#[inline(never)]
fn clobber_callee_saved_registers() {
    unsafe {
        // 注:rbx 不可在此 clobber —— rustc/LLVM 在 x86-64 上硬禁止 rbx
        // 作为 inline asm 操作数("used internally by LLVM",尝试即编译错,
        // 2026-08 实编译验证)。若编译器把 GC 指针缓存在 rbx 且跨
        // maybe_collect 调用,理论上有漏标面(callee-saved 不 spill);
        // 现无干净规避手段,靠 ASAN 门兜底。
        std::arch::asm!(
            "",
            out("r12") _,
            out("r13") _,
            out("r14") _,
            out("r15") _,
        );
    }
}

#[cfg(not(target_arch = "x86_64"))]
#[inline(never)]
fn clobber_callee_saved_registers() {}

fn conservative_stack_scan(heap: &GcHeap, visitor: &mut MarkingVisitor<'_>, minor: bool) {
    let base = STACK_BASE.with(|b| b.get());
    if base == 0 {
        return;
    }
    // **栈扫描默认退役**(2026-08):精确根已证明完备 —— strict 双门
    // (`JUSTSCRIPT_GC_AUDIT=strict`,栈命中不保活)下 test262 双 profile
    // 与基线逐位一致。退役收益:每轮 GC 免建地址表 + 数十 KB 栈扫描,
    // 且 stale 栈指针不再能延长弱目标寿命(弱语义时序确定性)。
    //
    // 重新启用(opt-in):
    // - `JUSTSCRIPT_STACK_SCAN=1`:恢复保守扫描(新缺口排查的兜底)。
    // - `JUSTSCRIPT_GC_AUDIT=1|strict`:双通道审计 —— 栈命中但未被精确
    //   根标记的对象逐个报告(精确根缺口候选;strict 时**不**保活)。
    //   这是把"精确根完备性"从不可验证的信仰变成可跑的门:新增引擎
    //   功能后建议 audit 跑一轮全量测试。
    // - `JUSTSCRIPT_NO_STACK_SCAN=1`:兼容旧开关,no-op(默认已关)。
    let audit_value = std::env::var("JUSTSCRIPT_GC_AUDIT").unwrap_or_default();
    let audit = !audit_value.is_empty();
    let strict = audit_value == "strict";
    let stack_scan_on = std::env::var_os("JUSTSCRIPT_STACK_SCAN").is_some()
        || std::env::var_os("JUSTSCRIPT_GC_AUDIT").is_some();
    if base == 0 || !stack_scan_on {
        return;
    }
    clobber_callee_saved_registers();
    let mut audit_gaps: Vec<usize> = Vec::new();
    let mut audit_fns: Vec<usize> = Vec::new();
    let mut audit_slots: Vec<usize> = Vec::new();
    // 排序地址表用于二分精确匹配。minor 只需 young(+dirty old,由
    // visit_gc 过滤,表里可不含 —— 见下)地址:major 需全堆。
    let mut addrs: Vec<usize> = Vec::new();
    if minor {
        for p in &heap.pages {
            p.for_each(|h| addrs.push(h as *const GcHeader as usize));
        }
    } else {
        for p in heap.pages.iter().chain(heap.old_pages.iter()) {
            p.for_each(|h| addrs.push(h as *const GcHeader as usize));
        }
        addrs.extend(heap.old_allocations.iter().map(|h| h.as_ptr() as usize));
    }
    addrs.sort_unstable();
    let anchor = 0u64;
    let mut sp = &anchor as *const u64 as usize;
    let debug = std::env::var_os("GC_DEBUG").is_some();
    let (mut words, mut hits) = (0usize, 0usize);
    while sp + 8 <= base {
        let word = unsafe { *(sp as *const usize) };
        words += 1;
        // 廉价预过滤:16 对齐下低 4 位恒 0。
        if word != 0 && word & (GC_ALIGN - 1) == 0 && addrs.binary_search(&word).is_ok() {
            hits += 1;
            let header = unsafe { NonNull::new_unchecked(word as *mut GcHeader) };
            // 双通道审计(`JUSTSCRIPT_GC_AUDIT=1`):栈命中但未被精确根
            // 标记(标记值非 1)的对象 —— 它此刻**只**被保守栈扫描保活。
            // 其中可能有 stale 指针(无害多保留),但每一条都是潜在的精确
            // 根缺口(P0-1 的 test262_done_error 即此类)。目标:清零后
            // 栈扫描可退役。
            //
            // 严格模式(`JUSTSCRIPT_GC_AUDIT=strict`)= 退役预演:仅栈可达
            // 的对象**不**保活(报告但不标记)。全量测试在此模式下通过 ⇒
            // 精确根真正完备。
            let mut stack_only = false;
            if audit {
                let h = unsafe { header.as_ref() };
                if !h.is_strongly_marked() {
                    stack_only = true;
                    audit_gaps.push(word);
                    audit_fns.push(h.trace_fn as usize);
                    audit_slots.push(sp); // 槽地址:浅(接近 base)=引擎入口
                                           // 活局部 → 真缺口;深 = stale 残留。
                }
            }
            if !(strict && stack_only) {
                visitor.visit_gc(header);
            }
        }
        sp += 8;
    }
    if audit && !audit_gaps.is_empty() {
        let kind = if minor { "minor" } else { "major" };
        eprintln!(
            "[gc-audit:{kind}] {} stack-only survivor(s) — exact-root gap candidates:",
            audit_gaps.len()
        );
        // 最浅槽(最接近 base)持有者的栈回溯:定位"谁在 Rust 局部里持有
        // 该对象"(需要 debuginfo;release 下符号可能不可用)。
        if let Some((i, _)) = audit_slots.iter().enumerate().max_by_key(|(_, s)| **s) {
            let bt = std::backtrace::Backtrace::force_capture();
            eprintln!("  [gc-audit:{kind}] deepest slot {:#x} backtrace:\n{}", audit_slots[i], bt);
        }
        for ((a, f), slot) in audit_gaps.iter().zip(audit_fns.iter()).zip(audit_slots.iter()).take(16) {
            eprintln!("  [gc-audit:{kind}]   obj={a:#x} trace_fn={f:#x} slot={slot:#x} (base={base:#x}, off={:#x})", base - slot);
        }
        if audit_gaps.len() > 16 {
            eprintln!("  [gc-audit:{kind}]   ... and {} more", audit_gaps.len() - 16);
        }
    }
    if debug {
        eprintln!(
            "[gc{}] stack scan [{sp:#x},{base:#x}) words={words} hits={hits} addrs={} depth={}",
            if minor { "-minor" } else { "" },
            addrs.len(),
            native_depth()
        );
    }
}

thread_local! {
    static HEAP: RefCell<GcHeap> = RefCell::new(GcHeap::new());
}

/// Check whether an outermost poll could do work without consuming any
/// request. A callback-free loop which does not allocate GC objects may
/// skip empty polls only. All state checked here is local to this thread.
pub fn poll_pending() -> bool {
    GC_REQUESTED.with(StdCell::get)
        || MINOR_REQUESTED.with(StdCell::get)
        || pending_finalization_count() != 0
        || HEAP.with(|heap| {
            let h = heap.borrow();
            h.nursery_allocated() >= NURSERY_LIMIT || h.old_bytes >= h.major_threshold
        })
}

/// 安全点 GC 检查:仅在**最外层**字节码 dispatch 的 opcode 边界调用
/// (上一个 opcode 已完成、下一个未开始 —— 任何 native 持值链都已返回,
/// Interpreter 的 frames/persistent/realm 是完备的精确根)。
pub fn maybe_collect() {
    HEAP.with(|h| {
        let mut h = h.borrow_mut();
        if !root_providers_active() || native_depth() != 0 {
            return;
        }
        if h.nursery_allocated() >= NURSERY_LIMIT {
            h.collect_minor();
        }
        if h.old_bytes >= h.major_threshold {
            h.collect_major();
        }
    });
}

/// 手动触发一次完整回收(对标 V8 `--expose-gc`)。安全点(native_depth
/// ≤ 1)立即执行;非安全点(native 回调链内)延迟到最外层 opcode 边界
/// —— 手动回收入口与自动 GC 遵守同一安全点不变量。
pub fn gc() {
    request_gc();
}

/// Engine roots are registered independently of the active dispatch stack.
/// Never collect from a nested host callback that might hold untraced values.
pub fn collect_between_runs(force: bool) {
    if native_depth() != 0 || root_providers_active() {
        return;
    }
    note_stack_base();
    HEAP.with(|heap| {
        let mut heap = heap.borrow_mut();
        if force || heap.major_threshold != usize::MAX {
            heap.collect_major();
        }
    });
}

/// Release process-independent interning and shape caches when a dedicated
/// worker has dropped its engine and is about to exit. The thread-local
/// tracers remain installed until TLS teardown.
pub fn collect_worker_heap() {
    crate::value::clear_intern_tables();
    crate::object::shape::clear_root();
    collect_between_runs(true);
}

fn collect_major_now() {
    HEAP.with(|h| h.borrow_mut().collect_major());
}

/// 手动触发一次 minor 回收(测试/benchmark 用;对标 V8
/// `--minor-ms` 的显式触发口)。同样安全点感知。
pub fn gc_minor() {
    if native_depth() <= 1 {
        HEAP.with(|h| h.borrow_mut().collect_minor());
    } else {
        MINOR_REQUESTED.with(|g| g.set(true));
    }
}

// ===== remembered set / 弱容器表 =====

thread_local! {
    /// 写屏障记录的 old 对象(dirty 去重)。minor GC 穿透后清空。
    static REMEMBERED: RefCell<Vec<NonNull<GcHeader>>> =
        const { RefCell::new(Vec::new()) };
    /// 持弱边槽的对象(WeakRef/WeakMap/WeakSet/FinalizationRegistry)。
    /// GC 弱处理阶段只扫这张表。
    static WEAK_CONTAINERS: RefCell<Vec<NonNull<GcHeader>>> =
        const { RefCell::new(Vec::new()) };
}

// ===== FinalizationRegistry cleanup 队列 =====

thread_local! {
    /// GC 弱处理阶段收集的 cleanup 项 `(callback, held)`。由解释器在
    /// opcode 边界(任何 native 链已返回)取出并触发回调。存放在 GC 之外
    /// 的显式队列 —— 这些 Value 在入队当轮 GC 中被强制 mark(见
    /// [`GcHeap::collect_minor`] / [`GcHeap::collect_major`] 的根集),
    /// 之后经此队列保持 Rust 侧可达。
    static PENDING_FINALIZATION: RefCell<Vec<crate::gc::PendingCleanup>> =
        const { RefCell::new(Vec::new()) };
}

/// 取走全部待处理的 FinalizationRegistry cleanup 项(空 Vec 表示无)。
pub fn take_pending_finalizations() -> Vec<crate::gc::PendingCleanup> {
    PENDING_FINALIZATION.with(|p| std::mem::take(&mut *p.borrow_mut()))
}

/// 当前待处理的 cleanup 项数量(诊断/测试用)。
pub fn pending_finalization_count() -> usize {
    PENDING_FINALIZATION.with(|p| p.borrow().len())
}

/// 解出一个 `Value` 弱目标的 GC header;非对象值(原始值 / symbol)恒
/// 存活,返回 `None`。symbol(含非 registered symbol)在当前值模型中由
/// `Value` 内联持有、永不回收,弱持有它们是空操作。
fn weak_target_header(v: &crate::value::Value) -> Option<NonNull<GcHeader>> {
    use crate::value::ValueData;
    match v.data() {
        ValueData::Object(o) => Some(o.header_ptr()),
        ValueData::BigInt(b) => Some(b.header_ptr()),
        ValueData::Function(f) => Some(f.header_ptr()),
        ValueData::Generator(g) => Some(g.header_ptr()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heap_records_allocations() {
        let before = GcHeap::allocation_count();
        // 通过真实堆类型触发一次分配(见 trace_impl 测试)。
        let obj = crate::object::ObjectData::new_handle();
        let after = GcHeap::allocation_count();
        assert!(after > before);
        // 对象可正常借用(non-moving,地址稳定)。
        assert_eq!(obj.borrow().class, "");
        drop(obj);
    }
}
