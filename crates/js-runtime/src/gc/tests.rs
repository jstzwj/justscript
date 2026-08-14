//! GC 专项单元测试:分配记账、循环回收(追踪 GC 的核心价值)、
//! 可达性保留、cell 环。
//!
//! 注意:每个 `#[test]` 跑在独立线程,thread-local 堆互不干扰。单元测试
//! 线程默认未记录栈底(`note_stack_base` 未调用),`collect` 只用精确根
//! (ROOT_STACK)—— 这正好让"不可达即回收"的断言不受保守栈扫描的
//! 多保留影响。需要保留语义的测试显式调用 `note_stack_base()`。

use crate::gc::heap::{gc, GcHeap};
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
