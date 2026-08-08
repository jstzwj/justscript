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

/// A STRING `.length` is honored as a numeric bound, not folded to 0. With
/// `{length:"1"}` on both sides the strict length check passes ("1"==="1"), so
/// the loop runs one iteration and the differing index 0 makes it throw. (An
/// earlier impl treated any non-numeric length as 0, so both looked empty and
/// this falsely passed.)
#[test]
fn string_length_is_used_as_numeric_bound() {
    let value = run(
        "function caught(fn) { try { fn(); return null; } catch (e) { return e; } }\n\
         const e = caught(function () {\n\
             assert.compareArray({ length: '1', 0: 1 }, { length: '1', 0: 2 });\n\
         });\n\
         e !== null;\n",
    );
    assert!(
        boolean(&value),
        "a string length '1' must drive a one-element comparison (not be folded to 0)"
    );
}

/// The two lengths are compared with STRICT equality, so `{length:1}` (number)
/// and `{length:"1"}` (string) differ and the comparison returns false (throws).
#[test]
fn numeric_length_not_strict_equal_to_string_length() {
    let value = run(
        "function caught(fn) { try { fn(); return null; } catch (e) { return e; } }\n\
         const e = caught(function () {\n\
             assert.compareArray({ length: 1, 0: 1 }, { length: '1', 0: 1 });\n\
         });\n\
         e !== null;\n",
    );
    assert!(
        boolean(&value),
        "numeric length 1 and string length '1' must not be strict-equal"
    );
}

/// A `NaN` length fails the strict length check (NaN !== NaN), so the
/// comparison returns false (throws) even when the elements would match.
#[test]
fn nan_length_fails_strict_length_check() {
    let value = run(
        "function caught(fn) { try { fn(); return null; } catch (e) { return e; } }\n\
         const e = caught(function () {\n\
             assert.compareArray({ length: NaN, 0: 1 }, { length: NaN, 0: 1 });\n\
         });\n\
         e !== null;\n",
    );
    assert!(
        boolean(&value),
        "a NaN length must fail the strict length check (NaN !== NaN)"
    );
}

/// Upstream `compareArray` is `for (var i = 0; i < a.length; i++)`, which
/// RE-READS `actual.length` on every loop condition, so a dynamic `length`
/// getter drives the loop bound live. A getter that reports the strict-check
/// length first (matching `expected.length`), then grows, must make the loop
/// compare the extra indices and throw when they differ. An impl that caches
/// `actual.length` once would bound the loop at the stale value and silently
/// pass — a false PASS. (Stage 9A-0.)
#[test]
fn dynamic_length_getter_drives_live_loop_bound() {
    let value = run(
        "function caught(fn) { try { fn(); return null; } catch (e) { return e; } }\n\
         let calls = 0;\n\
         const actual = {\n\
             get length() {\n\
                 calls += 1;\n\
                 // 1st read is the strict check vs expected.length === 2, so it\n\
                 // must report 2 to pass; every later loop-condition read reports\n\
                 // 4, forcing the loop to also compare indices 2 and 3.\n\
                 return calls === 1 ? 2 : 4;\n\
             },\n\
             0: 1, 1: 2, 2: 999, 3: 4,\n\
         };\n\
         const expected = [1, 2];\n\
         const e = caught(function () { assert.compareArray(actual, expected); });\n\
         // Must throw: index 2 (999) differs from expected[2] (undefined), which\n\
         // is only reached when the loop re-reads length === 4. A single-read\n\
         // impl would bound the loop at 2 and not throw (false PASS).\n\
         e !== null && e.name === 'Test262Error' && calls >= 2;\n",
    );
    assert!(
        boolean(&value),
        "a dynamic length getter must re-drive the loop bound each iteration (upstream re-reads a.length)"
    );
}

/// Property-read order matches upstream `compareArray`:
///   `b.length !== a.length`            → reads expected.length then actual.length;
///   `for (var i = 0; i < a.length; …)` → RE-READS actual.length on every
///                                        condition check (i=0 enter, i=1 exit);
///   `_isSameValue(b[i], a[i])`         → reads expected[i] then actual[i].
/// For a 1-element equal pair the getter side-effect sequence is therefore
/// `e-len, a-len, a-len, e-0, a-0, a-len` (6 reads — the strict check's
/// `a.length`, the loop's enter re-read, and the loop's exit re-read all hit
/// the `a.length` getter).
#[test]
fn length_and_element_reads_observe_upstream_order() {
    let value = run("const order = [];\n\
         const actual = {\n\
             get length() { order.push('a-len'); return 1; },\n\
             get 0() { order.push('a-0'); return 1; },\n\
         };\n\
         const expected = {\n\
             get length() { order.push('e-len'); return 1; },\n\
             get 0() { order.push('e-0'); return 1; },\n\
         };\n\
         let ok = true;\n\
         try { assert.compareArray(actual, expected); } catch (e) { ok = false; }\n\
         ok && order.length === 6 &&\n\
         order[0] === 'e-len' && order[1] === 'a-len' && order[2] === 'a-len' &&\n\
         order[3] === 'e-0' && order[4] === 'a-0' && order[5] === 'a-len';\n");
    assert!(
        boolean(&value),
        "reads must observe upstream order: e-len, a-len(check), a-len(cond), e-0, a-0, a-len(cond)"
    );
}
