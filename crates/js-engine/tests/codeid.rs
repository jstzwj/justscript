//! CodeId 阶段 2+3+4 gate tests.
//!
//! Bytecode registered in the engine `CodeStore` survives across `run`
//! executions, so a function declared in one Script (or by `eval`) stays
//! callable in the next. Each `run` builds a fresh `Interpreter`, but they
//! share the engine-owned `PersistentVmState`, which is the whole point of the
//! refactor: function identity is `CodeId` (engine-global bytecode identity),
//! not a per-execution graph index.
//!
//! Gates (reviewer's stage-2 acceptance):
//! 1. Script A declares a function → Script B calls it.
//! 2. Two Scripts that both compile their function at function_id=1 do NOT
//!    cross-talk (distinct CodeIds resolve distinct bytecode).
//! 3. An `eval`-created function is callable across executions.
//! 4. Native (builtin) call paths are unaffected (they need no CodeId).
//! 5. Module-graph behaviour is unchanged — covered by `modules.rs`.

use js_engine::{Engine, EngineConfig, ExecutionMode};
use js_runtime::value::{Value, ValueData};

fn engine() -> Engine {
    Engine::new(EngineConfig {
        mode: ExecutionMode::Interpret,
        ..EngineConfig::default()
    })
}

fn data(value: &Value) -> ValueData {
    value.data().clone()
}

/// gate 1: a function declared in Script A is callable from Script B (its
/// bytecode is retained by the engine code store after A's execution ends).
#[test]
fn gate1_script_function_survives_across_executions() {
    let mut engine = engine();
    engine
        .run("function helper() { return 42; }")
        .expect("Script A");
    let result = engine.run("helper()").expect("Script B");
    match data(&result.value) {
        ValueData::Integer(n) => assert_eq!(n, 42),
        v => panic!("expected Integer(42), got {v:?}"),
    }
}

/// gate 2: two Scripts both compile their function at function_id=1, yet each
/// resolves its OWN bytecode by CodeId. `a` captures A's `fa` (returns 1);
/// `b` captures B's `fb` (returns 2). Both `fa`/`fb` are the first function in
/// their module (function_id=1), but distinct CodeIds. `a() + b()` must be 3.
#[test]
fn gate2_same_function_id_does_not_cross_talk() {
    let mut engine = engine();
    engine
        .run("function fa() { return 1; } var a = fa;")
        .expect("Script A");
    engine
        .run("function fb() { return 2; } var b = fb;")
        .expect("Script B");
    let result = engine.run("a() + b()").expect("Script C");
    match data(&result.value) {
        ValueData::Integer(n) => assert_eq!(n, 3, "a() + b() should be 1 + 2"),
        v => panic!("expected Integer(3), got {v:?}"),
    }
}

/// gate 3: a function created by `eval` is callable across executions. The
/// eval-compiled bytecode is registered in the same engine store, so its
/// CodeId resolves in a later `run`.
#[test]
fn gate3_eval_function_survives_across_executions() {
    let mut engine = engine();
    engine
        .run("var f = (function () { return eval('function g() { return 7; } g'); })();")
        .expect("eval Script");
    let result = engine.run("f()").expect("caller Script");
    match data(&result.value) {
        ValueData::Integer(n) => assert_eq!(n, 7),
        v => panic!("expected Integer(7), got {v:?}"),
    }
}

/// gate 4: native (builtin) call paths are unaffected — `Array.prototype.map`
/// (native) invoking a function callback, then `join` (native). The callback
/// is a Script function exercised through the native→`call_value`→`invoke`
/// path; natives themselves need no CodeId.
#[test]
fn gate4_native_functions_unaffected() {
    let mut engine = engine();
    let result = engine
        .run("[1, 2, 3].map(function (x) { return x + 1; }).join(',')")
        .expect("native path");
    match data(&result.value) {
        ValueData::String(s) => assert_eq!(s.as_str(), "2,3,4"),
        v => panic!("expected \"2,3,4\", got {v:?}"),
    }
}

/// gate 5: a function whose body runs `eval` is called from a LATER execution.
/// Direct eval reads the caller's bytecode via the frame's retained handle —
/// NOT via `module_index`, which points at the wrong module in the later
/// execution's graph. Before the FrameCodeSource fix, `eval("40 + 2")` read
/// the callee Script's function table as the caller's, resolving the wrong
/// function and dropping the eval result.
#[test]
fn gate5_direct_eval_reads_caller_bytecode_across_executions() {
    let mut engine = engine();
    engine
        .run("function f() { return eval('40 + 2'); }")
        .expect("Script A defines f");
    let result = engine.run("f()").expect("Script B calls f");
    match data(&result.value) {
        ValueData::Integer(n) => assert_eq!(n, 42),
        v => panic!("expected Integer(42), got {v:?}"),
    }
}

/// gate 6: direct eval accesses the CALLER'S local bindings (`outer_bindings`),
/// which live in the defining Script's bytecode. `f`'s `var x = 40` is in
/// Script A; `eval("x + 2")` invoked from Script B must still see it — the eval
/// path resolves `f`'s locals from the retained Script A bytecode, not the
/// Script B graph module that `module_index` would (wrongly) select.
#[test]
fn gate6_direct_eval_reads_caller_locals_across_executions() {
    let mut engine = engine();
    engine
        .run("function f() { var x = 40; return eval('x + 2'); }")
        .expect("Script A defines f");
    let result = engine.run("f()").expect("Script B calls f");
    match data(&result.value) {
        ValueData::Integer(n) => assert_eq!(n, 42),
        v => panic!("expected Integer(42), got {v:?}"),
    }
}

/// gate 7: direct eval inherits the caller's strictness (`caller_strict`, read
/// from the caller function's `is_strict`). `f` is strict (declared in a strict
/// Script), so its eval body is strict and a `var` declared inside the eval does
/// NOT leak into `f`'s scope (strict eval gets its own environment record). If
/// the eval path read strictness from the wrong module, the var would leak and
/// `typeof y` would be `"number"`.
#[test]
fn gate7_direct_eval_inherits_caller_strictness_across_executions() {
    let mut engine = engine();
    engine
        .run("'use strict'; function f() { eval('var y = 1'); return typeof y; }")
        .expect("Script A defines a strict f");
    let result = engine.run("f()").expect("Script B calls f");
    match data(&result.value) {
        ValueData::String(s) => assert_eq!(
            s.as_str(),
            "undefined",
            "strict eval var must not leak into the caller's scope"
        ),
        v => panic!("expected \"undefined\", got {v:?}"),
    }
}
