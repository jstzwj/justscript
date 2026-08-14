//! GC 堆:线程局部分配器 + mark-sweep 回收器。
//!
//! JustScript 单线程执行,整个引擎共享一个 thread-local [`GcHeap`]。
//!
//! ## 回收算法(non-moving mark-sweep)
//!
//! 1. **clear**:全部已登记 header 复位为白;
//! 2. **mark**(两遍):精确根(临时根 + root provider + cleanup 队列)先行
//!    BFS,标记值 1(强可达);随后保守栈扫描,命中且未被精确标记的对象标
//!    `STACK_ONLY`(3)—— sweep 保留(指针可能真实活跃)但**不构成强可达**,
//!    弱引用语义只认精确根(栈上 stale 指针不得延长弱目标寿命);
//! 2.5. **弱边处理**:遍历已标记对象驱动 `Trace::process_weak`,清除指向
//!    已死目标(未被强标记)的弱边,FinalizationRegistry cell 进入 cleanup
//!    队列(由解释器在 opcode 边界触发回调);
//! 3. **sweep**:未标记的 `GcHeader::drop_in_place` 释放,标记的复位为白
//!    留待下轮。
//!
//! GC 只在安全点触发(mutator 暂停、无活跃 `borrow_mut`),且自动触发
//! 要求 root provider 已注册 —— 否则单测/非引擎场景会把活对象误回收。
//!
//! ## Phase 2(分代)
//!
//! 年轻代 arena + bump 分配,老年代 free-list;写屏障维护 card table /
//! remembered set;promotion(含 page promotion);minor/major GC 分离。

use crate::gc::{drop_gcbox, trace_gcbox, weaken_gcbox, Gc, GcBox, GcHeader, GcObject, Visitor};
use std::alloc::Layout;
use std::cell::{Cell as StdCell, RefCell};
use std::ptr::{self, NonNull};

/// 分配并登记一个 `GcBox<T>`,返回其 `Gc<T>` 句柄。
///
/// **自动 GC 不在此处触发**:分配点可能在任意深度(native 内、对象构造
/// 中途),彼时大量值只被 Rust 局部/`Vec` 持有,不在任何根里。自动触发
/// 只发生在 [`maybe_collect`] —— 由最外层字节码 dispatch 在 opcode 边界
/// (任何 native 链都已返回、frames 精确根完备)调用。
pub(crate) fn alloc<T: GcObject + 'static>(value: T) -> Gc<T> {
    let layout = Layout::new::<GcBox<T>>();
    debug_assert!(layout.size() > 0);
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
            },
        );
        ptr::write(&mut (*raw).cell, RefCell::new(value));
    }
    let nn = unsafe { NonNull::new_unchecked(raw) };
    record(nn.cast(), layout.size());
    Gc::from_raw(nn)
}

/// 安全点 GC 检查:仅在**最外层**字节码 dispatch 的 opcode 边界调用
/// (上一个 opcode 已完成、下一个未开始 —— 任何 native 持值链都已返回,
/// Interpreter 的 frames/persistent/realm 是完备的精确根)。
pub fn maybe_collect() {
    HEAP.with(|h| {
        let mut h = h.borrow_mut();
        if h.bytes_since_gc >= h.threshold && root_providers_active() && native_depth() == 0 {
            h.collect();
        }
    });
}

/// 登记一个已分配的 header 供将来 sweep。
pub(crate) fn record(header: NonNull<GcHeader>, size: usize) {
    HEAP.with(|h| {
        let mut h = h.borrow_mut();
        h.allocations.push(header);
        h.bytes_since_gc += size;
    });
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

// ===== 收集器 =====

/// mark 阶段的遍历器:标记入队,由 `collect` 的工作队列驱动 `Trace`。
/// `mark_value` 区分标记来源:1 = 精确根(强可达),3 = 仅栈扫描保留。
struct MarkingVisitor<'a> {
    queue: &'a mut Vec<NonNull<GcHeader>>,
    mark_value: u8,
}

impl Visitor for MarkingVisitor<'_> {
    fn visit_gc(&mut self, header: NonNull<GcHeader>) {
        let h = unsafe { header.as_ref() };
        if !h.is_marked() {
            h.mark.set(self.mark_value);
            self.queue.push(header);
        }
    }
}

/// 排空 mark 工作队列(驱动的子对象继承同一标记来源)。
fn drain_mark_queue(queue: &mut Vec<NonNull<GcHeader>>, mark_value: u8) {
    while let Some(h) = queue.pop() {
        unsafe { h.as_ref().trace(&mut MarkingVisitor { queue, mark_value }) };
    }
}

/// GC 堆。持有全部分配记录与回收配置。诊断方法(`allocation_count` /
/// `collected_total`)供测试与引擎层观察堆状态。
pub struct GcHeap {
    pub(crate) allocations: Vec<NonNull<GcHeader>>,
    pub(crate) bytes_since_gc: usize,
    /// 触发 GC 的字节数阈值。默认 16MiB;`usize::MAX` 表示永不自动触发。
    pub(crate) threshold: usize,
    /// 诊断:累计回收的对象数。
    pub(crate) collected_count: usize,
}

impl GcHeap {
    fn new() -> GcHeap {
        // 诊断开关:`JUSTSCRIPT_GC_OFF=1` 禁用自动回收(隔离 GC 引入的故障)。
        let threshold = if std::env::var_os("JUSTSCRIPT_GC_OFF").is_some() {
            usize::MAX
        } else {
            DEFAULT_THRESHOLD
        };
        GcHeap {
            allocations: Vec::new(),
            bytes_since_gc: 0,
            threshold,
            collected_count: 0,
        }
    }

    /// 当前登记的分配数(测试/诊断用)。
    pub fn allocation_count() -> usize {
        HEAP.with(|h| h.borrow().allocations.len())
    }

    /// 累计回收的对象数(测试/诊断用)。
    pub fn collected_total() -> usize {
        HEAP.with(|h| h.borrow().collected_count)
    }

    /// 弱边处理:遍历所有**已标记**对象,驱动 `Trace::process_weak` 清除
    /// 指向已死目标的弱边,汇总 FinalizationRegistry cleanup 项。
    fn process_weak_edges(&self) -> Vec<crate::gc::PendingCleanup> {
        let mut pending = Vec::new();
        for h in &self.allocations {
            let hdr = unsafe { h.as_ref() };
            if !hdr.is_marked() {
                continue;
            }
            let is_dead = |v: &crate::value::Value| -> bool {
                weak_target_header(v)
                    .map(|h| !unsafe { h.as_ref() }.is_strongly_marked())
                    .unwrap_or(false)
            };
            pending.extend(unsafe { hdr.weaken(&is_dead) });
        }
        pending
    }

    /// mark-sweep 回收一轮。
    pub fn collect(&mut self) {
        if self.allocations.is_empty() {
            return;
        }
        // 1. clear:全部复位白。
        for h in &self.allocations {
            unsafe { h.as_ref() }.mark_white();
        }
        // 2. mark:分两遍 ——
        // 2a. 精确根(ROOT_STACK + root providers + 未触发的 cleanup 队列)
        //     先行,标记值 1(强可达)。cleanup 队列是 Rust 侧持有的 GC 值,
        //     不入根的话跨轮 GC 会误回收。
        let mut queue: Vec<NonNull<GcHeader>> = Vec::new();
        {
            let mut visitor = MarkingVisitor { queue: &mut queue, mark_value: 1 };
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
        }
        drain_mark_queue(&mut queue, 1);
        // 2b. 保守栈扫描:Rust native 栈上只被局部变量持有的 GC 指针
        // (native 持值跨 JS 回调:sort 比较器、map 回调等)不在精确根里。
        // non-moving 下 GC 指针 = 稳定地址,栈上对齐的 8 字节字与已
        // 分配 header 地址精确匹配即为根;误判只会多保留,不会 UB。
        // 命中且未被精确标记的对象标 STACK_ONLY(3):sweep 保留(指针可能
        // 真实活跃)但不算强可达 —— 弱引用语义只认精确根,栈上的 stale
        // 指针不得延长弱目标寿命。
        let mut stack_queue: Vec<NonNull<GcHeader>> = Vec::new();
        {
            let mut visitor = MarkingVisitor {
                queue: &mut stack_queue,
                mark_value: 3,
            };
            conservative_stack_scan(self, &mut visitor);
        }
        drain_mark_queue(&mut stack_queue, 3);
        // 2.5 弱边处理:清除指向已死目标的弱边(WeakRef target / WeakMap
        // key / WeakSet element / FinalizationRegistration target 与
        // unregister token),目标死亡的 registry cell 进入 cleanup 队列。
        // 只处理**已标记**对象 —— registry 不可达时其 cells 随之消亡。
        // cleanup_callback / held_value 是 registry 的强边,天然已标记,
        // 无需再 mark。死 = 未被精确根标记(栈扫描保留不算活)。
        let pending = self.process_weak_edges();
        if !pending.is_empty() {
            PENDING_FINALIZATION.with(|p| p.borrow_mut().extend(pending));
        }
        // 3. sweep:未标记的释放,标记的复位白保留。
        let all = std::mem::take(&mut self.allocations);
        let mut kept = Vec::with_capacity(all.len());
        for h in all {
            if unsafe { h.as_ref() }.is_marked() {
                unsafe { h.as_ref() }.mark_white();
                kept.push(h);
            } else {
                self.collected_count += 1;
                unsafe { GcHeader::drop_in_place(h) };
            }
        }
        self.allocations = kept;
        self.bytes_since_gc = 0;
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

fn conservative_stack_scan(heap: &GcHeap, visitor: &mut MarkingVisitor<'_>) {
    let base = STACK_BASE.with(|b| b.get());
    if base == 0 {
        return;
    }
    // 诊断开关:禁用栈扫描,暴露精确根/Trace 的真实遗漏(ASAN 验证用;
    // ASAN 的栈 redzone 也与本扫描不兼容)。
    if std::env::var_os("JUSTSCRIPT_NO_STACK_SCAN").is_some() {
        return;
    }
    clobber_callee_saved_registers();
    // 排序地址表用于二分精确匹配。
    let mut addrs: Vec<usize> = heap.allocations.iter().map(|h| h.as_ptr() as usize).collect();
    addrs.sort_unstable();
    let anchor = 0u64;
    let mut sp = &anchor as *const u64 as usize;
    let debug = std::env::var_os("GC_DEBUG").is_some();
    let (mut words, mut hits) = (0usize, 0usize);
    while sp + 8 <= base {
        let word = unsafe { *(sp as *const usize) };
        words += 1;
        if word != 0 && addrs.binary_search(&word).is_ok() {
            hits += 1;
            let header = unsafe { NonNull::new_unchecked(word as *mut GcHeader) };
            visitor.visit_gc(header);
        }
        sp += 8;
    }
    if debug {
        eprintln!(
            "[gc] stack scan [{sp:#x},{base:#x}) words={words} hits={hits} allocs={} depth={}",
            addrs.len(),
            native_depth()
        );
    }
}

const DEFAULT_THRESHOLD: usize = 16 << 20;

thread_local! {
    static HEAP: RefCell<GcHeap> = RefCell::new(GcHeap::new());
}

/// 手动触发一次完整回收(对标 V8 `--expose-gc`)。
pub fn gc() {
    HEAP.with(|h| h.borrow_mut().collect());
}

// ===== FinalizationRegistry cleanup 队列 =====

thread_local! {
    /// GC 弱处理阶段收集的 cleanup 项 `(callback, held)`。由解释器在
    /// opcode 边界(任何 native 链已返回)取出并触发回调。存放在 GC 之外
    /// 的显式队列 —— 这些 Value 在入队当轮 GC 中被强制 mark(见
    /// [`GcHeap::collect`]),之后经此队列保持 Rust 侧可达。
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
        ValueData::Function(f, _) => Some(f.header_ptr()),
        ValueData::Generator(g, _) => Some(g.header_ptr()),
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
