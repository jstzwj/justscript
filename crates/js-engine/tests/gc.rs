//! GC 集成测试:JS 级压力场景(靠 16MiB 阈值自动触发 GC),
//! 断言执行正确且堆分配数有界(证明在回收,而非只增不减)。

use js_engine::{Engine, EngineConfig, ExecutionOutcome};

fn pass(source: &str) -> bool {
    let mut engine = Engine::new(EngineConfig {
        // 压力循环的指令数远超默认 10M 预算。
        max_steps: 500_000_000,
        ..EngineConfig::default()
    });
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn stress_object_churn_executes_correctly() {
    assert!(pass(
        r#"
let sum = 0;
for (let i = 0; i < 200000; i++) {
    let o = { a: i, b: { c: i * 2 }, d: "x" + (i & 7) };
    sum += o.a + o.b.c;
}
assert(sum > 0);
"#
    ));
}

#[test]
fn stress_array_sort_with_gc_pressure() {
    // sort 的 native 持值(vals/cmp)跨比较器回调 —— 保守栈扫描的招牌场景。
    assert!(pass(
        r#"
const values = [];
for (let i = 0; i < 5000; i++) values.push({ key: i % 13, index: i });
values.sort((a, b) => a.key - b.key || a.index - b.index);
for (let i = 1; i < values.length; i++) {
    assert(values[i - 1].key <= values[i].key);
}
"#
    ));
}

#[test]
fn cyclic_garbage_does_not_break_execution() {
    // 大量构造循环引用垃圾(属性环 + 自环),GC 必须回收它们并保持
    // 后续执行正确 —— 在 Rc 下这些环全部泄漏。
    assert!(pass(
        r#"
let keep = 0;
for (let round = 0; round < 3000; round++) {
    const a = {}, b = {};
    a.other = b;
    b.other = a;
    const self_ = { v: null };
    self_.v = self_;
    keep += round;
}
assert(keep === 2999 * 3000 / 2);
"#
    ));
}

#[test]
fn heap_is_bounded_under_churn() {
    // 分配数有界:200k 个短命对象在 16MiB 阈值下应被反复回收,
    // 存活分配数远小于创建总数。
    let mut engine = Engine::new(EngineConfig {
        max_steps: 500_000_000,
        ..EngineConfig::default()
    });
    engine.install_test262_harness();
    let before = js_runtime::gc::heap::GcHeap::allocation_count();
    let outcome = engine.execute(
        r#"
let sink = 0;
for (let i = 0; i < 150000; i++) {
    sink += ({ x: i }).x;
}
assert(sink === (150000 * 149999) / 2);
"#,
    );
    assert!(matches!(outcome, ExecutionOutcome::Completed(_)));
    let after = js_runtime::gc::heap::GcHeap::allocation_count();
    // 150k 个对象 ≈ >16MiB 会触发多轮 GC;存活集(realm 内建 + 少量)应
    // 远小于创建数。宽松上界:5 万。
    assert!(
        after - before < 50_000,
        "heap not bounded under churn: allocated {} surviving",
        after - before
    );
    assert!(js_runtime::gc::heap::GcHeap::collected_total() > 0);
}
