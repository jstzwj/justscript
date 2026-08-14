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
    f.upvalues.push(cell.clone());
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
#[test]
fn stack_local_survives_with_stack_scan() {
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
        w.weak_ref_target = Some(Value::object(target));
    }
    // 直接构造弱槽须同步登记(引擎侧由 weak_ref_create 完成)。
    crate::gc::heap::register_weak_container(wrapper.header_ptr());
    push_root(Value::object(wrapper.clone()));
    gc();
    // wrapper 活着,但弱目标已被回收、弱边被清空。
    assert!(wrapper.borrow().weak_ref_target.is_none());
    pop_root();
}

/// 目标可达时弱边保持(deref 语义不回归)。
#[test]
fn weak_ref_target_kept_when_target_alive() {
    let wrapper = ObjectData::new_handle();
    let target = ObjectData::new_handle();
    target.borrow_mut().class = "Alive";
    wrapper.borrow_mut().class = "WeakRef";
    wrapper.borrow_mut().weak_ref_target = Some(Value::object(target.clone()));
    crate::gc::heap::register_weak_container(wrapper.header_ptr());
    push_root(Value::object(wrapper.clone()));
    push_root(Value::object(target));
    gc();
    let t = wrapper.borrow().weak_ref_target.clone();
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
        map.borrow_mut().collection = Some(CollectionData::WeakMap(vec![Some((
            Value::object(key),
            Value::object(val),
        ))]));
        crate::gc::heap::register_weak_container(map.header_ptr());
    }
    let before = GcHeap::allocation_count();
    push_root(Value::object(map.clone()));
    gc();
    // mark 先于弱清理:本轮 value 已被标记(key 死亡信息 mark 时还未知),
    // 故只回收 key;条目本身已被删除(spec:value 至少存活到本轮末)。
    assert_eq!(GcHeap::allocation_count(), before - 1);
    gc();
    // value 随条目删除失去可达性,下一轮回收。
    assert_eq!(GcHeap::allocation_count(), before - 2);
    match map.borrow().collection.as_ref() {
        Some(CollectionData::WeakMap(entries)) => assert!(entries.iter().all(|e| e.is_none())),
        other => panic!("unexpected collection: {other:?}"),
    }
    pop_root();
}

/// WeakSet 元素死亡后条目被移除。
#[test]
fn weak_set_entry_dropped_when_element_dead() {
    let set = ObjectData::new_handle();
    {
        let element = ObjectData::new_handle();
        set.borrow_mut().collection = Some(CollectionData::WeakSet(vec![Some(Value::object(
            element,
        ))]));
        crate::gc::heap::register_weak_container(set.header_ptr());
    }
    push_root(Value::object(set.clone()));
    gc();
    match set.borrow().collection.as_ref() {
        Some(CollectionData::WeakSet(entries)) => assert!(entries.iter().all(|e| e.is_none())),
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
        registry.borrow_mut().finalization_registry = Some(FinalizationRegistryData {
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
        });
        push_root(Value::object(live_target));
    }
    push_root(Value::object(registry.clone()));
    gc();
    {
        let data = registry.borrow();
        let fr = data.finalization_registry.as_ref().unwrap();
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
        holder.borrow_mut().slots.push(Value::object(young));
    }
    gc_minor();
    let slots = holder.borrow();
    assert_eq!(slots.slots.len(), 1);
    match slots.slots[0].data() {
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
        w.weak_ref_brand = true;
        w.weak_ref_target = Some(Value::object(target));
    }
    gc_minor();
    assert!(wrapper.borrow().weak_ref_target.is_none());
    pop_root();
}

fn obj_is_old(obj: &crate::object::JsObject) -> bool {
    let hdr = obj.header_ptr();
    unsafe { hdr.as_ref().is_old() }
}
