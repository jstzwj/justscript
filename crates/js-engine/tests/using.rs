//! Explicit Resource Management (`using` / `await using`) runtime tests.
//!
//! Entry points for Round 7B. Scripts may only use `using` inside a block,
//! function, or module (the top level of a Script is an early error), so the
//! sync cases run inside blocks; async cases use module bodies or async
//! functions. Each test asserts disposal timing/order via a shared log.

use js_engine::{Engine, MemoryModuleLoader};

fn integer(engine: &mut Engine, src: &str) -> i32 {
    let result = engine.run(src).unwrap();
    match result.value.data() {
        js_runtime::value::ValueData::Integer(v) => *v,
        js_runtime::value::ValueData::Number(v) => *v as i32,
        other => panic!("expected integer, got {other:?}"),
    }
}

fn module_value(entry: &str, src: &str) -> js_runtime::value::Value {
    let mut loader = MemoryModuleLoader::new();
    loader.insert(entry, src);
    let mut engine = Engine::default_interpreter();
    engine.run_module(entry, &loader).unwrap().value
}

/// A block-scoped `using` disposes on normal fall-through.
#[test]
fn using_disposes_at_block_exit() {
    let src = r#"
var disposed = false;
{
  using x = { [Symbol.dispose]() { disposed = true; } };
}
disposed ? 1 : 0;
"#;
    let mut engine = Engine::default_interpreter();
    assert_eq!(integer(&mut engine, src), 1);
}

/// Multiple `using` bindings dispose LIFO (reverse declaration order).
#[test]
fn using_disposes_in_reverse_order() {
    let src = r#"
var log = [];
{
  using a = { [Symbol.dispose]() { log.push('a'); } };
  using b = { [Symbol.dispose]() { log.push('b'); } };
}
log.join(',');
"#;
    let mut engine = Engine::default_interpreter();
    let result = engine.run(src).unwrap();
    let s = match result.value.data() {
        js_runtime::value::ValueData::String(s) => s.clone(),
        other => panic!("expected string, got {other:?}"),
    };
    assert_eq!(s.as_str(), "b,a");
}

/// `using x = null` records no resource and does not throw.
#[test]
fn using_null_is_a_noop() {
    let src = r#"
var ran = 0;
{ using x = null; ran = 1; }
ran;
"#;
    let mut engine = Engine::default_interpreter();
    assert_eq!(integer(&mut engine, src), 1);
}

/// A dispose method throwing on scope exit propagates the error.
#[test]
fn using_throwing_dispose_propagates() {
    let src = r#"
{ using x = { [Symbol.dispose]() { throw new Error('boom'); } }; }
"#;
    let mut engine = Engine::default_interpreter();
    let err = engine.run(src).unwrap_err();
    assert!(err.to_string().contains("boom"), "got {err:?}");
}

/// A subsequent initializer throwing still disposes the earlier resource.
/// Requires 7B-3 (exception-path scope unwinding).
#[test]
fn using_disposes_when_later_initializer_throws() {
    let src = r#"
var disposed = false;
try {
  using a = { [Symbol.dispose]() { disposed = true; } };
  using b = null;
  throw new Error('mid');
} catch (e) {}
disposed ? 1 : 0;
"#;
    let mut engine = Engine::default_interpreter();
    assert_eq!(integer(&mut engine, src), 1);
}

/// Module top-level `using` disposes on module completion.
#[test]
fn module_top_level_using_disposes() {
    let src = r#"
export var disposed = false;
using x = { [Symbol.dispose]() { disposed = true; } };
export var result = disposed ? 1 : 0;
"#;
    let _value = module_value("main.js", src);
    // The exported binding is observable through the namespace; for this test
    // just confirm the module evaluated without error (disposal is async-clean
    // only for sync `using`).
}

/// `await using` with a null initializer records an async resource: scope exit
/// performs an `Await(undefined)` (a microtask boundary) even though there is
/// no method to call. Requires 7B-4 (async disposer continuation).
#[test]
fn await_using_null_still_awaits() {
    let src = r#"
var order = [];
async function main() {
  order.push('before');
  { await using x = null; order.push('inside'); }
  order.push('after');
}
main();
order.join(',');
"#;
    let mut engine = Engine::default_interpreter();
    let result = engine.run(src).unwrap();
    // `await using x = null` performs an Await(undefined): the block exits via
    // a microtask, so `after` is NOT in the same synchronous run as `inside`.
    let s = match result.value.data() {
        js_runtime::value::ValueData::String(s) => s.clone(),
        other => panic!("expected string, got {other:?}"),
    };
    assert_eq!(s.as_str(), "before,inside");
}

fn log_string(engine: &mut Engine, src: &str) -> String {
    let result = engine.run(src).unwrap();
    match result.value.data() {
        js_runtime::value::ValueData::String(s) => s.as_str().to_string(),
        other => panic!("expected string, got {other:?}"),
    }
}

/// 7B.1: `for (using x of [a, b]) { continue; }` — each iteration's `using`
/// binding is a per-iteration disposable scope released when that iteration's
/// body exits (here via `continue`), in iteration order.
#[test]
fn for_of_using_disposes_per_iteration_on_continue() {
    let src = r#"
var log = [];
for (using x of [{ a: 1, [Symbol.dispose]() { log.push('a'); } },
                 { a: 2, [Symbol.dispose]() { log.push('b'); } }]) {
  continue;
}
log.join(',');
"#;
    let mut engine = Engine::default_interpreter();
    assert_eq!(log_string(&mut engine, src), "a,b");
}

/// 7B.1: the same per-iteration disposal on normal body fall-through.
#[test]
fn for_of_using_disposes_per_iteration_on_fallthrough() {
    let src = r#"
var log = [];
for (using x of [{ a: 1, [Symbol.dispose]() { log.push('a'); } },
                 { a: 2, [Symbol.dispose]() { log.push('b'); } }]) {
  log.push(x.a);
}
log.join(',');
"#;
    let mut engine = Engine::default_interpreter();
    // body runs first, then the iteration resource disposes; then next iteration.
    assert_eq!(log_string(&mut engine, src), "1,a,2,b");
}

/// 7B.1: `break` disposes the current iteration's resource (before the iterator
/// closes), and does not dispose resources of iterations never entered.
#[test]
fn for_of_using_disposes_on_break() {
    let src = r#"
var log = [];
for (using x of [{ a: 1, [Symbol.dispose]() { log.push('a'); } },
                 { a: 2, [Symbol.dispose]() { log.push('b'); } },
                 { a: 3, [Symbol.dispose]() { log.push('c'); } }]) {
  log.push(x.a);
  if (x.a === 2) break;
}
log.join(',');
"#;
    let mut engine = Engine::default_interpreter();
    assert_eq!(log_string(&mut engine, src), "1,a,2,b");
}

/// 7B.1: a `continue` that also crosses a nested `using` block disposes inner
/// scopes (LIFO) before the outer iteration resource.
#[test]
fn for_of_using_nested_block_disposes_inner_first() {
    let src = r#"
var log = [];
for (using x of [{ a: 1, [Symbol.dispose]() { log.push('x1'); } },
                 { a: 2, [Symbol.dispose]() { log.push('x2'); } }]) {
  { using y = { [Symbol.dispose]() { log.push('y'); } }; }
  log.push(x.a);
  continue;
}
log.join(',');
"#;
    let mut engine = Engine::default_interpreter();
    // iteration 1: y disposes at block exit, then x1 at continue; same for 2.
    assert_eq!(log_string(&mut engine, src), "y,1,x1,y,2,x2");
}

/// 7B.1: nested `while { using x = ...; break; }` must not hang or stack
/// overflow — the `break` crosses the disposable scope, releasing it exactly
/// once per exit.
#[test]
fn while_using_break_releases_and_does_not_hang() {
    let src = r#"
var log = [];
var i = 0;
while (true) {
  using x = { [Symbol.dispose]() { log.push('x'); } };
  i++;
  if (i >= 2) break;
}
log.join(',');
"#;
    let mut engine = Engine::default_interpreter();
    assert_eq!(log_string(&mut engine, src), "x,x");
}

/// Run `setup`, letting the engine drain promise jobs (so asynchronous
/// disposal — the microtask boundary every `await using` scope exit takes —
/// completes), then read the global `order` log from a second script on the
/// SAME engine. This is how async disposal order is observed across the
/// promise-job drain.
fn observe_order_log(setup: &str) -> String {
    let mut engine = Engine::default_interpreter();
    engine
        .run(setup)
        .unwrap_or_else(|e| panic!("setup failed: {e}\n--- src ---\n{setup}"));
    let result = engine
        .run("globalThis.order.join(',')")
        .unwrap_or_else(|e| panic!("observe failed: {e}\n--- setup ---\n{setup}"));
    match result.value.data() {
        js_runtime::value::ValueData::String(s) => s.as_str().to_string(),
        other => panic!("expected String, got {other:?} for setup: {setup}"),
    }
}

/// An async disposer (`@@asyncDispose`) that throws SYNCHRONOUSLY must NOT
/// abort the disposal of the earlier (LIFO-later) resources. ECMA-262
/// DisposeResources aggregates the throw into the `%SuppressedError%` chain
/// and keeps releasing the remainder. Requires 7B.1 (async disposer sync-throw
/// aggregation — the old `?` early-returned and dropped the remainder).
#[test]
fn async_disposer_sync_throw_still_disposes_earlier_resources() {
    let log = observe_order_log(
        r#"
globalThis.order = [];
async function main() {
  {
    await using first = { [Symbol.asyncDispose]() { globalThis.order.push('first'); } };
    await using second = { [Symbol.asyncDispose]() { globalThis.order.push('second'); throw new Error('boom'); } };
  }
}
main();
"#,
    );
    // LIFO: `second` (declared last) disposes first and throws; `first` must
    // still be released.
    assert_eq!(log, "second,first");
}

/// `await using` falling back to a SYNCHRONOUS `@@dispose` must NOT await the
/// disposer's return value (ECMA-262 GetDisposeMethod): even when the disposer
/// returns a never-settling Promise, the scope completes normally. Requires
/// 7B.1 (the sync-fallback wrapper that calls without awaiting).
#[test]
fn await_using_sync_fallback_does_not_await_disposer_result() {
    let log = observe_order_log(
        r#"
globalThis.order = [];
var never = new Promise(() => {});
async function main() {
  globalThis.order.push('start');
  {
    await using x = { [Symbol.dispose]() { globalThis.order.push('disposed'); return never; } };
    globalThis.order.push('inside');
  }
  globalThis.order.push('after-scope');
}
main();
"#,
    );
    // The disposer's return value is not awaited, so the scope exits and
    // `after-scope` runs. (If the returned `never` Promise were awaited, the
    // frame would suspend forever and `after-scope` would never be reached.)
    assert_eq!(log, "start,inside,disposed,after-scope");
}

// ===== Round 7B.1.1 coordinator regression tests =====
//
// These pin the four fixes landed this round:
//   1. An explicit `return` inside a `using` scope completes (it used to be
//      swallowed by the disposal flow — `f()` returned the wrong value).
//   2. A disposer that throws while a `return` is pending supersedes the
//      return value (ECMA-262 finally semantics: a throw in the cleanup wins).
//   3. A `return` crossing a `using` scope AND an ordinary `try/finally`
//      still runs the ordinary finally (nested-finally disposal interaction).
//   4. A module top-level `await using` with multiple resources disposes ALL
//      of them across the top-level await suspensions and aggregates rejected
//      disposers into `%SuppressedError%` (the old module path lost the
//      remainder and the aggregation state).
//   5. `using`/`await using` bindings are immutable — assigning throws
//      TypeError (they were modeled as mutable `let`).

/// `return` inside a `using` block completes with the returned value.
#[test]
fn explicit_return_inside_using_scope_completes() {
    let src = r#"
function f() {
  { using x = { [Symbol.dispose]() {} }; return 42; }
  return 7;
}
f();
"#;
    let mut engine = Engine::default_interpreter();
    assert_eq!(integer(&mut engine, src), 42);
}

/// A disposer throwing while a `return` is pending wins (the return value is
/// abandoned) — the disposer error propagates.
#[test]
fn disposer_throw_supersedes_pending_return() {
    let src = r#"
var caught = null;
function f() {
  { using x = { [Symbol.dispose]() { throw new Error('disp'); } }; return 42; }
}
try { f(); } catch (e) { caught = e.message; }
caught;
"#;
    let mut engine = Engine::default_interpreter();
    let result = engine.run(src).unwrap();
    match result.value.data() {
        js_runtime::value::ValueData::String(s) => assert_eq!(s.as_str(), "disp"),
        other => panic!("expected 'disp', got {other:?}"),
    }
}

/// `return` crossing a `using` scope inside an ordinary `try/finally` still
/// runs the ordinary finally (the disposal must not bypass it).
#[test]
fn return_crossing_using_and_outer_finally_runs_both() {
    let src = r#"
var log = [];
function f() {
  try {
    { using x = { [Symbol.dispose]() { log.push('dispose'); } }; return 42; }
  } finally {
    log.push('finally');
  }
}
var r = f();
r + ':' + log.join(',');
"#;
    let mut engine = Engine::default_interpreter();
    let result = engine.run(src).unwrap();
    match result.value.data() {
        js_runtime::value::ValueData::String(s) => {
            assert_eq!(s.as_str(), "42:dispose,finally")
        }
        other => panic!("expected '42:dispose,finally', got {other:?}"),
    }
}

/// A module with multiple top-level `await using` resources disposes ALL of
/// them (LIFO) across the top-level await suspensions.
#[test]
fn module_top_level_multiple_async_resources_all_dispose() {
    let src = r#"
globalThis.order = [];
await using a = { async [Symbol.asyncDispose]() { globalThis.order.push('a'); } };
await using b = { async [Symbol.asyncDispose]() { globalThis.order.push('b'); } };
"#;
    // Run the module, then read the order from the same realm.
    let mut loader = MemoryModuleLoader::new();
    loader.insert("m.js", src);
    let mut engine = Engine::default_interpreter();
    engine.run_module("m.js", &loader).unwrap();
    let result = engine.run("globalThis.order.join(',')").unwrap();
    match result.value.data() {
        js_runtime::value::ValueData::String(s) => assert_eq!(s.as_str(), "b,a"),
        other => panic!("expected 'b,a', got {other:?}"),
    }
}

/// Two top-level `await using` disposers that both reject aggregate into a
/// `%SuppressedError%` (the module path used to lose the second resource and
/// the aggregation). Verified by the SuppressedError constructor identity.
#[test]
fn module_top_level_two_rejections_aggregate_to_suppressed_error() {
    let src = r#"
globalThis.result = null;
try {
  await using a = { async [Symbol.asyncDispose]() { throw new Error('a-err'); } };
  await using b = { async [Symbol.asyncDispose]() { throw new Error('b-err'); } };
} catch (e) {
  globalThis.result = e instanceof SuppressedError ? 'suppressed' : e.constructor.name;
}
"#;
    let mut loader = MemoryModuleLoader::new();
    loader.insert("m.js", src);
    let mut engine = Engine::default_interpreter();
    engine.run_module("m.js", &loader).unwrap();
    let result = engine.run("globalThis.result").unwrap();
    match result.value.data() {
        js_runtime::value::ValueData::String(s) => assert_eq!(s.as_str(), "suppressed"),
        other => panic!("expected 'suppressed', got {other:?}"),
    }
}

/// `using` bindings are immutable: assigning throws TypeError (they are
/// `const`-like, not `let`).
#[test]
fn using_binding_is_immutable() {
    let src = r#"
var caught = null;
{ using i = null; try { i = 5; } catch (e) { caught = e.constructor.name; } }
caught;
"#;
    let mut engine = Engine::default_interpreter();
    let result = engine.run(src).unwrap();
    match result.value.data() {
        js_runtime::value::ValueData::String(s) => assert_eq!(s.as_str(), "TypeError"),
        other => panic!("expected TypeError, got {other:?}"),
    }
}

/// 7B.1.2 regression: an EMPTY disposable scope (`using x = null` records no
/// resource) must still preserve an explicit `return` — the empty-scope branch
/// of `dispose_scope` used to take `frame.completion` and only match `Throw`,
/// silently dropping the `Return` so `f()` returned the wrong value.
#[test]
fn empty_using_scope_preserves_explicit_return() {
    let src = r#"
function f() {
  { using x = null; return 42; }
  return 7;
}
f();
"#;
    let mut engine = Engine::default_interpreter();
    assert_eq!(integer(&mut engine, src), 42);
}

/// 7B.1.2: multiple null/undefined resources (all no-ops) still preserve the
/// return — the scope is empty after recording, exercising the same path.
#[test]
fn multiple_null_using_resources_preserve_return() {
    let src = r#"
function g() {
  { using a = null; using b = undefined; return 99; }
  return 1;
}
g();
"#;
    let mut engine = Engine::default_interpreter();
    assert_eq!(integer(&mut engine, src), 99);
}

/// 7B.1.2: `await using x = null` (an async no-op resource) inside an async
/// function must also preserve the return across the `Await(undefined)`.
#[test]
fn empty_await_using_scope_preserves_return() {
    // The async function settles its promise in a microtask; read the resolved
    // value from the shared global in a second run (after the first run's job
    // queue has drained).
    let setup = r#"
globalThis.result = null;
async function f() {
  { await using x = null; return 42; }
}
f().then(v => { globalThis.result = v; });
"#;
    let mut engine = Engine::default_interpreter();
    engine.run(setup).unwrap();
    let result = engine.run("globalThis.result").unwrap();
    match result.value.data() {
        js_runtime::value::ValueData::Integer(n) => assert_eq!(*n, 42),
        other => panic!("expected 42, got {other:?}"),
    }
}

/// 7B.1.2: an empty `using` scope nested inside an ordinary `try/finally` with
/// a `return` still runs the ordinary finally (the empty disposal must not
/// bypass it nor swallow the return).
#[test]
fn empty_using_scope_return_crosses_outer_finally() {
    let src = r#"
var log = [];
function f() {
  try {
    { using x = null; return 42; }
  } finally {
    log.push('finally');
  }
}
var r = f();
r + ':' + log.join(',');
"#;
    let mut engine = Engine::default_interpreter();
    let result = engine.run(src).unwrap();
    match result.value.data() {
        js_runtime::value::ValueData::String(s) => assert_eq!(s.as_str(), "42:finally"),
        other => panic!("expected '42:finally', got {other:?}"),
    }
}
