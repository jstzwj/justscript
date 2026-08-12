use js_engine::{Engine, ExecutionOutcome};

fn pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn string_search_clamps_infinite_and_out_of_range_positions() {
    assert!(pass(
        r#"
assert.sameValue('word'.indexOf('w', 99), -1);
assert.sameValue('word'.includes('', Infinity), true);
assert.sameValue('word'.includes('d', Infinity), false);
assert.sameValue('word'.startsWith('', Infinity), true);
assert.sameValue('word'.startsWith('w', -Infinity), true);
assert.sameValue('word'.endsWith('', -Infinity), true);
"#,
    ));
}

#[test]
fn string_search_uses_utf16_indices_and_observable_conversion() {
    assert!(pass(
        r#"
assert.sameValue('a😀b'.indexOf('b'), 3);
assert.sameValue('a😀b'.startsWith('😀', 1), true);
assert.sameValue('a😀b'.endsWith('😀', 3), true);
let calls = 0;
const position = { valueOf() { calls++; return 1.9; } };
assert.sameValue('abc'.indexOf('b', position), 1);
assert.sameValue(calls, 1);
"#,
    ));
}

#[test]
fn string_at_uses_observable_conversion_and_utf16_code_units() {
    assert!(pass(
        r#"
let thisCalls = 0;
let indexCalls = 0;
const receiver = { toString() { thisCalls++; return "A\u{1F600}B"; } };
const index = { valueOf() { indexCalls++; return 1.9; } };
assert.sameValue(String.prototype.at.call(receiver, index), "\uD83D");
assert.sameValue(thisCalls, 1);
assert.sameValue(indexCalls, 1);
assert.sameValue("A\u{1F600}B".at(2), "\uDE00");
assert.sameValue("abc".at(-1), "c");
assert.sameValue("abc".at(Infinity), undefined);
assert.throws(TypeError, () => String.prototype.at.call(null, 0));
assert.throws(TypeError, () => "abc".at(Symbol()));
"#,
    ));
}

#[test]
fn object_constructor_boxes_only_for_direct_construction() {
    assert!(pass(
        r#"
const boxed = new Object(42);
assert.sameValue(boxed.valueOf(), 42);
assert.sameValue(Object.getPrototypeOf(boxed), Number.prototype);

function NewTarget() {}
const reflected = Reflect.construct(Object, [42], NewTarget);
assert.sameValue(Object.getPrototypeOf(reflected), NewTarget.prototype);
assert.sameValue(reflected.valueOf(), reflected);

class Derived extends Object {}
const derived = new Derived(42);
assert.sameValue(Object.getPrototypeOf(derived), Derived.prototype);
assert.sameValue(derived instanceof Derived, true);
"#,
    ));
}

#[test]
fn generic_string_transformations_share_observable_coercion_and_utf16() {
    assert!(pass(
        r#"
let calls = 0;
const receiver = { toString() { calls++; return " \u{1F600}a "; } };
assert.sameValue(String.prototype.trim.call(receiver), "\u{1F600}a");
assert.sameValue(calls, 1);
assert.sameValue(String.prototype.concat.call(12, { toString() { return "3"; } }), "123");
assert.sameValue(String.prototype.repeat.call("\uD800", 2), "\uD800\uD800");
assert.sameValue("\u{1F600}".padStart(3, "x"), "x\u{1F600}");
assert.throws(RangeError, () => "x".repeat(Infinity));
assert.throws(TypeError, () => "x".padStart(2, Symbol()));
assert.throws(TypeError, () => String.prototype.toLowerCase.call(null));
"#,
    ));
}
