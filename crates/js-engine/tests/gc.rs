//! GC 集成测试:JS 级压力场景(靠 nursery 水位自动触发 GC),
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
    // Check automatic collection separately from the post-GC live set.
    let mut engine = Engine::new(EngineConfig {
        max_steps: 500_000_000,
        ..EngineConfig::default()
    });
    engine.install_test262_harness();
    use js_runtime::gc::heap::GcHeap;
    let before = GcHeap::allocation_count();
    let minors = GcHeap::minor_gc_count();
    let collected = GcHeap::collected_total();
    let outcome = engine.execute(
        r#"
let sink = 0;
for (let i = 0; i < 150000; i++) {
    // Store the object before reading so scalar replacement cannot remove GC pressure.
    let item = { x: i };
    sink += item.x;
}
assert(sink === (150000 * 149999) / 2);
"#,
    );
    assert!(matches!(outcome, ExecutionOutcome::Completed(_)));
    assert!(GcHeap::minor_gc_count() > minors);
    assert!(GcHeap::collected_total() > collected);
    // A partially filled nursery can contain many dead objects. Measure
    // survivors after a full pass, while the engine still roots the realm.
    assert!(engine.run("$262.gc();").is_ok());
    let after = GcHeap::allocation_count();
    assert!(
        after - before < 50_000,
        "heap not bounded under churn: allocated {} surviving",
        after - before
    );
}

/// `$262.gc()` 在 native 回调链内不能立即 major:外层 native 的 Rust 堆
/// 持值(map 的结果缓冲等)不在任何根里,彼时回收 = 误回收。必须延迟到
/// 最外层 opcode 边界(native 链已返回)代为执行。
///
/// 此测试同时充当 ASAN + NO_STACK_SCAN 门的安全网:remembered set 持久
/// 化修复(old cell 的 old→young 边跨轮保活)之后,native 持值场景在
/// 无栈扫描下同样安全。
#[test]
fn gc_inside_native_callback_is_deferred_to_safepoint() {
    assert!(pass(
        r#"
const xs = [];
for (let i = 0; i < 2000; i++) xs.push({ v: i });
const out = xs.map(function (x) {
    $262.gc(); // native(map)回调链内:非安全点。
    return x.v;
});
let sum = 0;
for (const v of out) sum += v;
assert(sum === (2000 * 1999) / 2);
assert(out.length === 2000 && out[1999] === 1999 && out[0] === 0);
"#
    ));
}

/// old local cell(BindingCell)持有 young 值跨多轮 minor:写屏障必须把
/// old→young 边**持续**保活(remembered set 不得一次性消费 —— 边在无人
/// 重新写它时跨轮有效,第 2 轮 minor 误回收即 SEGV,2026-08 for-of 大
/// 数组实锤)。两条实锤根因的回归:内层 RefCell 绕过 Gc::borrow_mut 的
/// 写屏障(修复:Cell::initialize/set_mutable 显式屏障)+ remembered
/// 一次性清空(修复:仍持 young 子引用的对象保留)。
#[test]
fn old_local_cell_keeps_young_value_across_multiple_minors() {
    assert!(pass(
        r#"
const xs = [];
for (let i = 0; i < 2000; i++) xs.push({ v: i });
const out = [];
for (let i = 0; i < 2000; i++) out.push(xs[i].v);
let sum = 0;
for (const v of out) sum += v; // for-of 期间触发多轮 minor。
assert(sum === (2000 * 1999) / 2);
assert(out.length === 2000 && out[1999] === 1999);
"#
    ));
}

/// 同一根因的 map 形态:native(map)回调链内分配压力 + for-of 消费。
#[test]
fn map_churn_then_for_of_survives_minor_cycles() {
    assert!(pass(
        r#"
const xs = [];
for (let i = 0; i < 2000; i++) xs.push({ v: i });
const out = xs.map(function (x) { return x.v; });
let sum = 0;
for (const v of out) sum += v;
assert(sum === (2000 * 1999) / 2);
assert(out[1999] === 1999 && out[0] === 0);
"#
    ));
}

/// 挂起 realm 的对象在 GC 后必须仍可用:js-vm 的 thread-local
/// 错误原型表持跨 realm 的 GC 值,须经 ROOTED_ERROR_REALMS 额外根
/// 保活(Phase 2 修过的 UAF 类别的回归测试)。
#[test]
fn suspended_realm_objects_survive_gc() {
    assert!(pass(
        r#"
const inner = $262.createRealm();
const r = inner.evalScript("globalThis.marker = { tag: 'inner' }; 42;");
assert(r === 42);
$262.gc(); // 外层 realm 触发 major:内层 realm 不得被误回收。
const r2 = inner.evalScript("globalThis.marker.tag");
assert(r2 === 'inner');
$262.gc();
// 跨 realm instanceof 本为 false(spec),由内层自检其错误原型健全;
// 失败时抛错经 evalScript 传播,本测试即不通过。
inner.evalScript(
    "try { throw new TypeError('inner-error'); } catch (e) {" +
    "  if (!(e instanceof TypeError) || e.name !== 'TypeError') throw e;" +
    "}"
);
"#
    ));
}
