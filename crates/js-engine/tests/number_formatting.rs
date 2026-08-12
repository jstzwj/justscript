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
