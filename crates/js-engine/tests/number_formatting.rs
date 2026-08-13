use js_engine::{Engine, ExecutionOutcome};

fn pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn to_fixed_rejects_out_of_range_precision_without_panicking() {
    assert!(pass(
        r#"
assert.throws(RangeError, () => (NaN).toFixed(Infinity));
assert.throws(RangeError, () => (3).toFixed(-1));
assert.throws(RangeError, () => (3).toFixed(101));
assert.sameValue((3).toFixed(100).length, 102);
"#,
    ));
}

#[test]
fn to_fixed_observably_converts_fraction_digits_once() {
    assert!(pass(
        r#"
let calls = 0;
const digits = { valueOf() { calls++; return 2.9; } };
assert.sameValue((1.25).toFixed(digits), "1.25");
assert.sameValue(calls, 1);
assert.throws(TypeError, () => (0).toFixed(Symbol()));
assert.throws(TypeError, () => (0).toFixed(0n));
"#,
    ));
}

#[test]
fn to_fixed_rounds_the_exact_binary_value() {
    assert!(pass(
        r#"
assert.sameValue((1000000000000000128).toFixed(0), "1000000000000000128");
assert.sameValue((1.005).toFixed(2), "1.00");
assert.sameValue((1.25).toFixed(1), "1.3");
assert.sameValue((-1.25).toFixed(1), "-1.3");
assert.sameValue((0.000001).toFixed(7), "0.0000010");
assert.sameValue((1e21).toFixed(100), "1e+21");
"#,
    ));
}

#[test]
fn to_precision_formats_significant_digits_and_observes_conversion() {
    assert!(pass(
        r#"
assert.sameValue((7).toPrecision(3), "7.00");
assert.sameValue((123.45).toPrecision(2), "1.2e+2");
assert.sameValue((0.0012345).toPrecision(5), "0.0012345");
assert.sameValue((1e20).toPrecision(5), "1.0000e+20");
assert.sameValue((-0).toPrecision(2), "0.0");
assert.sameValue((Infinity).toPrecision(2), "Infinity");
assert.sameValue((NaN).toPrecision(2), "NaN");
assert.sameValue((1.25).toPrecision(), "1.25");
let calls = 0;
assert.sameValue((1.25).toPrecision({ valueOf() { calls++; return 2.9; } }), "1.3");
assert.sameValue(calls, 1);
assert.throws(RangeError, () => (1).toPrecision(0));
assert.throws(RangeError, () => (1).toPrecision(101));
assert.throws(TypeError, () => Number.prototype.toPrecision.call({}));
"#,
    ));
}

#[test]
fn math_trunc_uses_observable_to_number_and_preserves_special_values() {
    assert!(pass(
        r#"
let calls = 0;
const value = { valueOf() { calls++; return -3.75; } };
assert.sameValue(Math.trunc(value), -3);
assert.sameValue(calls, 1);
assert.sameValue(Math.trunc.length, 1);
assert.sameValue(Math.trunc.name, "trunc");
assert.sameValue(Object.is(Math.trunc(-0), -0), true);
assert.sameValue(Number.isNaN(Math.trunc(NaN)), true);
assert.sameValue(Math.trunc(Infinity), Infinity);
assert.sameValue(Math.trunc(-Infinity), -Infinity);
assert.throws(TypeError, () => Math.trunc(Symbol()));
assert.throws(TypeError, () => Math.trunc(1n));
"#,
    ));
}

#[test]
fn math_log10_uses_observable_to_number_and_preserves_special_values() {
    assert!(pass(
        r#"
let calls = 0;
const value = { valueOf() { calls++; return 1000; } };
assert.sameValue(Math.log10(value), 3);
assert.sameValue(calls, 1);
assert.sameValue(Math.log10.length, 1);
assert.sameValue(Math.log10.name, "log10");
assert.sameValue(Math.log10(1), 0);
assert.sameValue(Math.log10(0), -Infinity);
assert.sameValue(Number.isNaN(Math.log10(-1)), true);
assert.throws(TypeError, () => Math.log10(Symbol()));
assert.throws(TypeError, () => Math.log10(1n));
"#,
    ));
}

#[test]
fn to_string_radix_preserves_nan_and_infinities() {
    assert!(pass(
        r#"
// §6.1.6.1 Number::toString: NaN and ±∞ are returned verbatim in every radix.
assert.sameValue((new Number(NaN)).toString(2), "NaN");
assert.sameValue(NaN.toString(16), "NaN");
assert.sameValue((new Number(Infinity)).toString(3), "Infinity");
assert.sameValue(Infinity.toString(36), "Infinity");
assert.sameValue((new Number(-Infinity)).toString(2), "-Infinity");
assert.sameValue((-Infinity).toString(8), "-Infinity");
// Ordinary radix conversion still works.
assert.sameValue((new Number(255)).toString(16), "ff");
assert.sameValue((new Number(3.5)).toString(2), "11.1");
assert.sameValue((new Number(0)).toString(2), "0");
"#,
    ));
}
