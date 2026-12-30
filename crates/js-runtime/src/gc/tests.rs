//! GC 专项单元测试:分配记账、循环回收(追踪 GC 的核心价值)、
//! 可达性保留、cell 环。
//!
//! 注意:每个 `#[test]` 跑在独立线程,thread-local 堆互不干扰。单元测试
//! 线程默认未记录栈底(`note_stack_base` 未调用),`collect` 只用精确根
//! (ROOT_STACK)—— 这正好让"不可达即回收"的断言不受保守栈扫描的
//! 多保留影响。需要保留语义的测试显式调用 `note_stack_base()`。

use crate::gc::heap::{gc, gc_minor, GcHeap};
use crate::object::ObjectData;
use crate::value::{Cell, JsFunction, Value};
use std::cell::RefCell;

#[test]
fn allocation_is_recorded_and_borrowable() {
    let before = GcHeap::allocation_count();
    let obj = ObjectData::new_handle();
    assert_eq!(GcHeap::allocation_count(), before + 1);
    // non-moving:地址稳定,borrow 正常。
    obj.borrow_mut().class = "Probe";
    assert_eq!(obj.borrow().class, "Probe");
    assert_eq!(obj.addr(), obj.clone().addr());
}

/// **核心**:互相引用的对象环在失去外部引用后必须被回收 —— 这正是
/// `Rc` 引用计数做不到、要做追踪 GC 的根本原因。
#[test]
fn object_cycle_is_collected() {
    let a = ObjectData::new_handle();
    let b = ObjectData::new_handle();
    a.borrow_mut().proto = Some(Value::object(b.clone()));
    b.borrow_mut().proto = Some(Value::object(a.clone()));
    let before = GcHeap::allocation_count();
    drop(a);
    drop(b);
    gc();
    assert_eq!(
        GcHeap::allocation_count(),
        before - 2,
        "proto 环必须被追踪回收"
    );
}

/// 自环:对象属性引用自身。
#[test]
fn self_cycle_is_collected() {
    let a = ObjectData::new_handle();
    a.borrow_mut().properties.insert(
        "self".into(),
        crate::object::PropertyDescriptor::Data {
            value: Value::object(a.clone()),
            attr: crate::object::Attribute::default(),
        },
    );
    let before = GcHeap::allocation_count();
    drop(a);
    gc();
    assert_eq!(GcHeap::allocation_count(), before - 1, "自环必须被回收");
}

/// 闭包环:cell 持有函数,函数的 upvalues 持有同一个 cell —— JS 里
/// `function f() { return f }` 一类可达性结构的内存形态。
#[test]
fn closure_cell_cycle_is_collected() {
    let cell = Cell::uninitialized(true);
    let mut f = JsFunction::new("f", 0, 0);
    f.upvalues = std::rc::Rc::new(vec![cell.clone()]);
    let function = Value::function(f);
    cell.initialize(function).ok();
    let before = GcHeap::allocation_count();
    drop(cell);
    gc();
    // cell + JsFunction(+它的 object)一起回收;计数至少降 2。
    assert!(
        GcHeap::allocation_count() <= before - 2,
        "闭包 cell 环必须被回收: before={before} after={}",
        GcHeap::allocation_count()
    );
}

/// 记录栈底后,Rust 栈上的局部句柄被保守栈扫描保留。
/// 栈扫描已默认退役(strict 双门验证精确根完备);此测试验证 opt-in
/// 通道(`JUSTSCRIPT_STACK_SCAN=1 cargo test`)仍工作。
#[test]
fn stack_local_survives_with_stack_scan() {
    if std::env::var_os("JUSTSCRIPT_STACK_SCAN").is_none() {
        return;
    }
    crate::gc::heap::note_stack_base();
    let a = ObjectData::new_handle();
    a.borrow_mut().class = "Keep";
    gc();
    // 若被误回收,borrow 已释放内存 → 崩溃/ASAN 报告;能读回即存活。
    assert_eq!(a.borrow().class, "Keep");
}

/// ROOT_STACK(显式临时根)保护的值跨 gc() 存活。
#[test]
fn rooted_value_survives() {
    let a = ObjectData::new_handle();
    a.borrow_mut().class = "Rooted";
    crate::gc::root::push_root(Value::object(a.clone()));
    let handle = a.clone();
    drop(a);
    gc();
    assert_eq!(handle.borrow().class, "Rooted");
    crate::gc::root::pop_root();
    drop(handle);
    gc();
}

/// Value(enum 装箱)在栈上时,其内部 Gc 指针必须被保守扫描命中
/// —— 指针 payload 在 enum 中的偏移必须落在 8 字节边界。
#[test]
fn value_on_stack_survives_stack_scan() {
    if std::env::var_os("JUSTSCRIPT_STACK_SCAN").is_none() {
        return;
    }
    crate::gc::heap::note_stack_base();
    let v = Value::object(ObjectData::new_handle());
    gc();
    // 若误回收,这里读已释放内存(ASAN/崩溃);能读即存活。
    assert!(matches!(v.data(), crate::value::ValueData::Object(_)));
    if let crate::value::ValueData::Object(o) = v.data() {
        assert_eq!(o.borrow().class, "");
    }
}

// ===== Phase 1c:弱引用真语义 =====

use crate::gc::root::{pop_root, push_root};
use crate::object::{CollectionData, FinalizationRegistryData, FinalizationRegistration};

/// WeakRef 目标不可达后,[[Target]] 被清空(wrapper 自身存活)。
#[test]
fn weak_ref_target_cleared_when_target_dead() {
    let wrapper = ObjectData::new_handle();
    {
        let target = ObjectData::new_handle();
        let mut w = wrapper.borrow_mut();
        w.class = "WeakRef";
        w.set_weak_ref_target(Some(Value::object(target)));
    }
    // 直接构造弱槽须同步登记(引擎侧由 weak_ref_create 完成)。
    crate::gc::heap::register_weak_container(wrapper.header_ptr());
    push_root(Value::object(wrapper.clone()));
    gc();
    // wrapper 活着,但弱目标已被回收、弱边被清空。
    assert!(wrapper.borrow().weak_ref_target().is_none());
    pop_root();
}

/// 目标可达时弱边保持(deref 语义不回归)。
#[test]
fn weak_ref_target_kept_when_target_alive() {
    let wrapper = ObjectData::new_handle();
    let target = ObjectData::new_handle();
    target.borrow_mut().class = "Alive";
    wrapper.borrow_mut().class = "WeakRef";
    wrapper.borrow_mut().set_weak_ref_target(Some(Value::object(target.clone())));
    crate::gc::heap::register_weak_container(wrapper.header_ptr());
    push_root(Value::object(wrapper.clone()));
    push_root(Value::object(target));
    gc();
    let t = wrapper.borrow().weak_ref_target().cloned();
    assert!(t.is_some());
    pop_root();
    pop_root();
}

/// WeakMap 键死亡后整条条目(含 value)被移除,且键与 value 均被回收。
#[test]
fn weak_map_entry_dropped_when_key_dead() {
    let map = ObjectData::new_handle();
    {
        let key = ObjectData::new_handle();
        let val = ObjectData::new_handle();
        let mut entries = crate::object::WeakEntries::default();
        entries.insert(Value::object(key), Value::object(val));
        map.borrow_mut().set_collection(Some(CollectionData::WeakMap(entries)));
        crate::gc::heap::register_weak_container(map.header_ptr());
    }
    let before = GcHeap::allocation_count();
    push_root(Value::object(map.clone()));
    gc();
    // The unmarked key cannot keep its value alive, even for one cycle.
    assert_eq!(GcHeap::allocation_count(), before - 2);
    match map.borrow().collection().as_ref() {
        Some(CollectionData::WeakMap(entries)) => assert!(entries.is_empty()),
        other => panic!("unexpected collection: {other:?}"),
    }
    pop_root();
}

fn rooted_weak_map(pairs: &[(Value, Value)]) -> crate::object::JsObject {
    let map = ObjectData::new_handle();
    let mut entries = crate::object::WeakEntries::default();
    for (key, value) in pairs {
        entries.insert(key.clone(), value.clone());
    }
    map.borrow_mut().set_collection(Some(CollectionData::WeakMap(entries)));
    crate::gc::heap::register_weak_container(map.header_ptr());
    push_root(Value::object(map.clone()));
    map
}

#[test]
fn weak_map_cycle_does_not_resurrect_its_own_keys() {
    let before = GcHeap::allocation_count();
    let first = Value::object(ObjectData::new_handle());
    let second = Value::object(ObjectData::new_handle());
    let map = rooted_weak_map(&[(first.clone(), second.clone()), (second, first)]);
    gc();
    assert_eq!(GcHeap::allocation_count(), before + 1);
    assert!(matches!(
        map.borrow().collection(),
        Some(CollectionData::WeakMap(entries)) if entries.is_empty()
    ));
    pop_root();
}

#[test]
fn weak_maps_reach_a_fixed_point_across_shared_keys() {
    let before = GcHeap::allocation_count();
    let key = || Value::object(ObjectData::new_handle());
    let (head, shared, left, right, tail) = (key(), key(), key(), key(), key());
    push_root(head.clone());
    rooted_weak_map(&[(head, shared.clone())]);
    rooted_weak_map(&[(shared.clone(), left)]);
    rooted_weak_map(&[(shared, right.clone())]);
    rooted_weak_map(&[(right, tail)]);
    gc();
    assert_eq!(GcHeap::allocation_count(), before + 9);
    for _ in 0..5 {
        pop_root();
    }
    gc();
    assert_eq!(GcHeap::allocation_count(), before);
}

/// WeakSet 元素死亡后条目被移除。
#[test]
fn weak_set_entry_dropped_when_element_dead() {
    let set = ObjectData::new_handle();
    {
        let element = ObjectData::new_handle();
        let mut entries = crate::object::WeakEntries::default();
        entries.insert(Value::object(element), ());
        set.borrow_mut().set_collection(Some(CollectionData::WeakSet(entries)));
        crate::gc::heap::register_weak_container(set.header_ptr());
    }
    push_root(Value::object(set.clone()));
    gc();
    match set.borrow().collection().as_ref() {
        Some(CollectionData::WeakSet(entries)) => assert!(entries.is_empty()),
        other => panic!("unexpected collection: {other:?}"),
    }
    pop_root();
}

/// FinalizationRegistry:目标死亡 → cell 移除 + `(callback, held)` 入
/// cleanup 队列;unregister token 死亡 → 置 None 但 cell 保留(target 活)。
#[test]
fn finalization_registry_cells_are_collected() {
    let registry = ObjectData::new_handle();
    let callback = Value::undefined(); // 单测不真正调用回调,身份无需 callable
    {
        let dead_target = ObjectData::new_handle();
        let live_target = ObjectData::new_handle();
        let dead_token = ObjectData::new_handle();
        crate::gc::heap::register_weak_container(registry.header_ptr());
        registry.borrow_mut().set_finalization_registry(Some(FinalizationRegistryData {
            cleanup_callback: callback.clone(),
            registrations: vec![
                FinalizationRegistration {
                    target: Value::object(dead_target),
                    held_value: Value::string("dead"),
                    unregister_token: None,
                },
                FinalizationRegistration {
                    target: Value::object(live_target.clone()),
                    held_value: Value::string("live"),
                    unregister_token: Some(Value::object(dead_token)),
                },
            ],
        }));
        push_root(Value::object(live_target));
    }
    push_root(Value::object(registry.clone()));
    gc();
    {
        let data = registry.borrow();
        let fr = data.finalization_registry().unwrap();
        // live cell 保留,target 死亡的 cell 被移除。
        assert_eq!(fr.registrations.len(), 1);
        assert!(matches!(
            fr.registrations[0].held_value.data(),
            crate::value::ValueData::String(s) if s.as_str() == "live"
        ));
        // 死 token 已被清空(unregister 能力随 token 消亡)。
        assert!(fr.registrations[0].unregister_token.is_none());
    }
    // cleanup 队列收到死亡 cell 的 held value。
    let pending = crate::gc::heap::take_pending_finalizations();
    assert_eq!(pending.len(), 1);
    assert!(matches!(
        pending[0].1.data(),
        crate::value::ValueData::String(s) if s.as_str() == "dead"
    ));
    pop_root();
    pop_root();
}

// ===== Phase 2:分代专项 =====

/// minor GC 即可回收无根 young 对象(不等 major)。
#[test]
fn minor_collects_young_garbage() {
    let before = GcHeap::allocation_count();
    {
        let garbage = ObjectData::new_handle();
        garbage.borrow_mut().class = "Garbage";
    }
    gc_minor();
    assert_eq!(GcHeap::allocation_count(), before);
}

/// 存活 minor 轮数达到晋升年龄 → 对象就地晋升为 old(non-moving)。
#[test]
fn objects_promote_after_surviving_two_minors() {
    let obj = ObjectData::new_handle();
    obj.borrow_mut().class = "Survivor";
    push_root(Value::object(obj.clone()));
    gc_minor(); // age 1:仍 young。
    assert!(!obj_is_old(&obj));
    gc_minor(); // age 2 ≥ PROMO_AGE 且无 young 子引用 → 晋升。
    assert!(obj_is_old(&obj));
    assert!(GcHeap::promoted_total() >= 1);
    // 晋升后地址不变(non-moving)。
    assert_eq!(obj.borrow().class, "Survivor");
    pop_root();
}

/// 高存活率页整页晋升(page promotion):live ratio 超阈值时第一轮即晋升。
#[test]
fn dense_page_promotes_wholesale() {
    let mut keep = Vec::new();
    for _ in 0..600 {
        let obj = ObjectData::new_handle();
        obj.borrow_mut().class = "Dense";
        push_root(Value::object(obj.clone()));
        keep.push(obj);
    }
    let before = GcHeap::page_promotion_total();
    gc_minor(); // 全存活 → 满页 live ratio 100% ≥ 阈值 → 整页晋升。
    assert!(GcHeap::page_promotion_total() > before);
    // 尾部未满页(live ratio 不足)不整页晋升,但其对象第二轮达到晋升年龄。
    gc_minor();
    assert!(keep.iter().all(|o| obj_is_old(o)));
    for _ in keep {
        pop_root();
    }
}

/// 写屏障完备性:old 对象经 borrow_mut 写入 young 引用后,minor GC 必须
/// 经 remembered set 保住该 young 对象(young 无独立根)。
#[test]
fn write_barrier_keeps_young_referenced_by_old() {
    let holder = ObjectData::new_handle();
    push_root(Value::object(holder.clone()));
    gc_minor();
    gc_minor(); // holder 晋升 old。
    assert!(obj_is_old(&holder));
    {
        let young = ObjectData::new_handle();
        young.borrow_mut().class = "Kept";
        // old → young 写入:粗粒度写屏障把 holder 记入 remembered set。
        holder
            .borrow_mut()
            .elements
            .get_or_insert_with(Vec::new)
            .push(Value::object(young));
    }
    gc_minor();
    let slots = holder.borrow();
    let elements = slots.elements.as_deref().unwrap_or(&[]);
    assert_eq!(elements.len(), 1);
    match elements[0].data() {
        crate::value::ValueData::Object(o) => {
            assert_eq!(o.borrow().class, "Kept");
        }
        other => panic!("expected object, got {other:?}"),
    }
    drop(slots);
    pop_root();
}

/// old 对象(含滞留 nursery 页的晋升对象)不参与 minor,多轮 minor 后仍可用。
#[test]
fn old_objects_survive_minors_without_remarking() {
    let obj = ObjectData::new_handle();
    obj.borrow_mut().class = "Ancient";
    push_root(Value::object(obj.clone()));
    gc_minor();
    gc_minor(); // 晋升(old 且无 dirty → 之后 minor 不再标记它)。
    for _ in 0..5 {
        let _churn = ObjectData::new_handle(); // young 垃圾。
        gc_minor();
    }
    assert_eq!(obj.borrow().class, "Ancient");
    pop_root();
}

/// minor GC 同样清理指向 young 死目标的弱边(不能等 major,否则弱边悬垂)。
#[test]
fn minor_clears_weak_edges_to_young_targets() {
    let wrapper = ObjectData::new_handle();
    wrapper.borrow_mut().class = "WeakRef";
    crate::gc::heap::register_weak_container(wrapper.header_ptr());
    push_root(Value::object(wrapper.clone()));
    gc_minor();
    gc_minor(); // wrapper 晋升 old。
    {
        let target = ObjectData::new_handle();
        let mut w = wrapper.borrow_mut(); // 写屏障:old 容器写 young 弱目标。
        w.set_weak_ref_brand(true);
        w.set_weak_ref_target(Some(Value::object(target)));
    }
    gc_minor();
    assert!(wrapper.borrow().weak_ref_target().is_none());
    pop_root();
}

/// old 弱容器在 remembered set 被**消费后**(dirty 已清)的后续 minor 中,
/// young 目标死亡时弱边仍必须被清理 —— old 容器本轮未被 `borrow_mut` 就
/// 不 dirty、`visit_gc` 跳过标记;若弱处理据 `is_marked()` 跳过容器,弱边
/// 残留指向已析构对象(页可能已 dealloc)的悬垂 Value,后续 deref / major
/// 弱处理即 UAF。
#[test]
fn minor_clears_weak_edges_of_undirty_old_containers() {
    let wrapper = ObjectData::new_handle();
    wrapper.borrow_mut().class = "WeakRef";
    crate::gc::heap::register_weak_container(wrapper.header_ptr());
    push_root(Value::object(wrapper.clone()));
    gc_minor();
    gc_minor(); // wrapper 晋升 old。
    {
        let target = ObjectData::new_handle();
        push_root(Value::object(target.clone())); // 目标先保活一轮。
        let mut w = wrapper.borrow_mut(); // 写屏障:dirty。
        w.set_weak_ref_brand(true);
        w.set_weak_ref_target(Some(Value::object(target)));
    }
    gc_minor(); // 消费 remembered、清 dirty;目标有根仍活,弱边保持。
    assert!(wrapper.borrow().weak_ref_target().is_some());
    pop_root(); // 目标失去全部强根。
    gc_minor(); // wrapper 非 dirty 且未标记 —— 弱边仍必须被处理。
    assert!(
        wrapper.borrow().weak_ref_target().is_none(),
        "old 非 dirty 弱容器的 young 死目标必须在本轮 minor 清理"
    );
    pop_root();
}

/// 同一失效窗口的 FinalizationRegistry 面:old registry(非 dirty)的
/// young 目标死亡 → cell 移除 + cleanup 入队 —— 否则回调永不触发。
#[test]
fn minor_fires_finalization_for_young_target_of_old_registry() {
    let registry = ObjectData::new_handle();
    crate::gc::heap::register_weak_container(registry.header_ptr());
    push_root(Value::object(registry.clone()));
    gc_minor();
    gc_minor(); // registry 晋升 old。
    {
        let target = ObjectData::new_handle();
        push_root(Value::object(target.clone()));
        registry.borrow_mut().set_finalization_registry(Some(FinalizationRegistryData {
            cleanup_callback: Value::undefined(),
            registrations: vec![FinalizationRegistration {
                target: Value::object(target),
                held_value: Value::string("gone"),
                unregister_token: None,
            }],
        }));
    }
    gc_minor(); // 消费 dirty;target 有根仍活。
    let _ = crate::gc::heap::take_pending_finalizations(); // 清空队列基线。
    pop_root(); // target 死。
    gc_minor(); // registry 非 dirty:弱边仍须处理 → cleanup 入队。
    let pending = crate::gc::heap::take_pending_finalizations();
    assert_eq!(pending.len(), 1, "old registry 的 young 死目标须触发 cleanup");
    assert!(matches!(
        pending[0].1.data(),
        crate::value::ValueData::String(s) if s.as_str() == "gone"
    ));
    assert!(
        registry
            .borrow()
            .finalization_registry()
            .as_ref()
            .unwrap()
            .registrations
            .is_empty()
    );
    pop_root();
}

fn obj_is_old(obj: &crate::object::JsObject) -> bool {
    let hdr = obj.header_ptr();
    unsafe { hdr.as_ref().is_old() }
}

/// 超过 `LARGE_STRIDE`(32KiB)的大对象:必须走老年代逐对象路径(不进
/// nursery)、计入 old_bytes、remembered 穿透保住构造期引用的 young
/// 子对象、死亡后释放并把记账减回。
struct Huge {
    _pad: [u64; 8192], // 64KiB payload,强制 stride > LARGE_STRIDE。
    held: Vec<Value>,
}

impl crate::gc::Trace for Huge {
    fn trace(&self, v: &mut dyn crate::gc::Visitor) {
        for val in &self.held {
            v.visit_value(val);
        }
    }
}
impl crate::gc::GcObject for Huge {}

thread_local! {
    /// `Gc<Huge>` 不是引擎 Value,进不了 ROOT_STACK —— 经 extra root
    /// tracer 精确保活(不依赖保守栈扫描,ASAN/NO_STACK_SCAN 下可跑)。
    static HUGE_ROOT: RefCell<Option<crate::gc::Gc<Huge>>> = const { RefCell::new(None) };
}

fn use_large_object(before: usize, base: usize) {
    crate::gc::heap::add_extra_root_tracer(|v| {
        HUGE_ROOT.with(|h| {
            if let Some(h) = h.borrow().as_ref() {
                v.visit_gc(h.header_ptr());
            }
        });
    });
    let h = crate::gc::Gc::new(Huge {
        _pad: [0; 8192],
        held: vec![Value::object(ObjectData::new_handle())], // 构造期 old→young 边
    });
    HUGE_ROOT.with(|r| *r.borrow_mut() = Some(h.clone()));
    let hdr = h.header_ptr();
    assert!(unsafe { hdr.as_ref() }.is_old(), "大步进对象必须直入老年代");
    assert!(GcHeap::old_bytes() > base, "老年代分配必须入账 old_bytes");
    assert_eq!(GcHeap::allocation_count(), before + 2); // Huge(old) + 子对象(nursery)。
    gc_minor();
    // alloc_old 创建即 dirty 入 remembered:构造期的 young 子对象必须
    // 经 remembered 穿透存活。
    assert_eq!(h.borrow().held.len(), 1);
    gc();
    assert_eq!(h.borrow().held.len(), 1, "精确根 + trace 必须保活 Huge 及子对象");
    HUGE_ROOT.with(|r| *r.borrow_mut() = None); // 释放精确根。
}

#[test]
fn large_object_takes_old_path_and_is_collected() {
    let before = GcHeap::allocation_count();
    let base = GcHeap::old_bytes();
    use_large_object(before, base);
    gc();
    assert_eq!(
        GcHeap::allocation_count(),
        before,
        "大对象与子对象都必须被回收"
    );
    assert_eq!(
        GcHeap::old_bytes(),
        base,
        "old_bytes 记账必须守恒(死亡对象等量减)"
    );
}

/// old_bytes 守恒:nursery 整页晋升入账 → 全部死亡经 major 回收 → 记账
/// 归零。这是老年代内存真正归还 OS 的链路(3b 整页 dealloc),记账或
/// 页结算写错会导致 major 风暴(虚高)或老年代无界增长(虚低)。
#[test]
fn old_bytes_returns_to_zero_after_old_generation_dies() {
    let mut keep = Vec::new();
    for _ in 0..600 {
        let obj = ObjectData::new_handle();
        push_root(Value::object(obj.clone()));
        keep.push(obj);
    }
    gc_minor();
    gc_minor(); // 全部晋升(满页整页晋升 + 尾页按年龄)。
    let promoted = GcHeap::old_bytes();
    assert!(promoted > 0, "晋升后 old_bytes 必须有记账");
    for _ in keep {
        pop_root();
    }
    gc(); // 全部死亡:major 须释放整页并把记账减回零。
    assert_eq!(
        GcHeap::old_bytes(),
        0,
        "老年代清空后 old_bytes 必须归零(守恒)"
    );
    assert_eq!(
        GcHeap::allocation_count(),
        0,
        "全部对象回收后堆必须为空(初始即 0,单测独享线程堆)"
    );
}

#[test]
fn collection_restarts_from_roots_after_an_interrupted_trace() {
    let root = ObjectData::new_handle();
    let child = ObjectData::new_handle();
    root.borrow_mut().proto = Some(Value::object(child.clone()));
    crate::gc::root::push_root(Value::object(root.clone()));
    // EXTRA_ROOT_TRACERS run after the ordinary roots are marked and
    // before their children have been traced. The partial mark of root
    // must not cause its child to be skipped by the next marking pass.
    let once = std::cell::Cell::new(true);
    crate::gc::heap::add_extra_root_tracer(move |_| {
        if once.replace(false) {
            panic!("simulated host tracer failure");
        }
    });
    assert!(std::panic::catch_unwind(gc).is_err());
    let before = GcHeap::allocation_count();
    gc_minor();
    assert_eq!(GcHeap::allocation_count(), before);
    assert!(root.borrow().proto.is_some());
    assert!(child.borrow().properties.is_empty());
    crate::gc::root::pop_root();
    gc();
}
