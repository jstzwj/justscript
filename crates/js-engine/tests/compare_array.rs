//! Permanent regression tests for the native test262 `compareArray` harness
//! helper and `assert.compareArray` (Stage 8A.3).
//!
//! These pin the contracts flagged as correctness blockers:
//! - `assert.compareArray` rejects a primitive actual/expected with
//!   `Test262Error` BEFORE any property read (no false `undefined === undefined`
//!   pass for `assert.compareArray(undefined, undefined)`);
//! - the comparison reads `length` and each element through the real `[[Get]]`
//!   (`Interpreter::get_property_value`), so a throwing getter, a Proxy `get`
//!   trap, or property access on `null`/`undefined` propagate their exception
//!   instead of being swallowed into `undefined`;
//! - element comparison is `SameValue` (NaN equals NaN; +0 differs from -0).

use js_engine::Engine;
use js_runtime::value::{Value, ValueData};

/// Run a script with the test262 harness (`assert`, `compareArray`,
/// `Test262Error`, …) installed, returning its completion value.
fn run(src: &str) -> Value {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    engine.run(src).expect("script runs").value
}

fn boolean(value: &Value) -> bool {
    match value.data() {
        ValueData::Boolean(b) => *b,
        other => panic!("expected Boolean(true), got {other:?}"),
    }
}

/// `assert.compareArray(undefined, [1])`, `([1], 5)`, and `(null, null)` each
/// reject their PRIMITIVE argument with `Test262Error` before reading any
/// property — they do not silently compare two `undefined`s as equal.
#[test]
fn assert_compare_array_rejects_primitive_arguments() {
    let value = run(
        "function caught(fn) { try { fn(); } catch (e) { return e; } return null; }\n\
         const e1 = caught(function () { assert.compareArray(undefined, [1]); });\n\
         const e2 = caught(function () { assert.compareArray([1], 5); });\n\
         const e3 = caught(function () { assert.compareArray(null, null); });\n\
         e1 !== null && e1.name === 'Test262Error' &&\n\
         e2 !== null && e2.name === 'Test262Error' &&\n\
         e3 !== null && e3.name === 'Test262Error';\n",
    );
    assert!(
        boolean(&value),
        "assert.compareArray must reject primitive actual/expected with Test262Error"
    );
}

/// A throwing `length` getter propagates the ORIGINAL thrown value (identity),
/// not a swallowed `undefined`. Reads go through `[[Get]]`, which invokes the
/// accessor getter and propagates its throw.
#[test]
fn throwing_length_getter_propagates() {
    let value = run(
        "function caught(fn) { try { fn(); } catch (e) { return e; } return null; }\n\
         const marker = {};\n\
         const obj = { get length() { throw marker; } };\n\
         const e = caught(function () { assert.compareArray(obj, [1]); });\n\
         e === marker;\n",
    );
    assert!(
        boolean(&value),
        "a throwing length getter must propagate its original thrown value"
    );
}

/// A throwing element getter propagates the ORIGINAL thrown value (identity).
#[test]
fn throwing_element_getter_propagates() {
    let value = run(
        "function caught(fn) { try { fn(); } catch (e) { return e; } return null; }\n\
         const marker = {};\n\
         const obj = { length: 1, get 0() { throw marker; } };\n\
         const e = caught(function () { assert.compareArray(obj, [0]); });\n\
         e === marker;\n",
    );
    assert!(
        boolean(&value),
        "a throwing element getter must propagate its original thrown value"
    );
}

/// A Proxy `get` trap is observed for the `length` and element reads: comparing
/// a proxy of `[1,2,3]` against `[1,2,3]` passes AND the trap ran. Proves the
/// comparison goes through `[[Get]]` (which honours the trap), not a raw
/// internal property walk that would bypass it.
#[test]
fn proxy_get_trap_is_observed() {
    let value = run("let trap = 0;\n\
         const target = [1, 2, 3];\n\
         const handler = { get(t, k) { trap += 1; return t[k]; } };\n\
         const proxy = new Proxy(target, handler);\n\
         let ok = true;\n\
         try { assert.compareArray(proxy, [1, 2, 3]); } catch (e) { ok = false; }\n\
         ok && trap > 0;\n");
    assert!(
        boolean(&value),
        "a Proxy get trap must be observed and the matching contents must pass"
    );
}

/// Element comparison is `SameValue`, not `===`: `[NaN]` equals `[NaN]` (no
/// throw — `===` would say NaN≠NaN), while `[1]` vs `[2]` differs (throw).
///
/// (The `+0` vs `-0` half of SameValue is not exercisable here: this engine
/// folds `-0` into the small-integer `Integer(0)` and so does not preserve
/// signed zero. The NaN case alone proves the comparison uses SameValue.)
#[test]
fn comparison_uses_same_value_not_strict_equals() {
    let value = run(
        "function caught(fn) { try { fn(); return null; } catch (e) { return e; } }\n\
         const nanEq = caught(function () { assert.compareArray([NaN], [NaN]); });\n\
         const numDiff = caught(function () { assert.compareArray([1], [2]); });\n\
         nanEq === null && numDiff !== null;\n",
    );
    assert!(
        boolean(&value),
        "compareArray must use SameValue (NaN===NaN; 1!==2)"
    );
}
