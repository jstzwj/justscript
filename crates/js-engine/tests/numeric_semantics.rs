use js_engine::{Engine, ExecutionOutcome};

fn sync_pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn arithmetic_preserves_negative_zero() {
    assert!(sync_pass(
        "assert.sameValue(1 / (-0 + -0), -Infinity);
         assert.sameValue(1 / (-0 - 0), -Infinity);
         assert.sameValue(1 / (0 * -0), -Infinity);
         assert.sameValue(1 / (-0 * 0), -Infinity);"
    ));
}

#[test]
fn string_to_number_only_accepts_exact_infinity_spelling() {
    assert!(sync_pass(
        "assert.sameValue(Number('Infinity'), Infinity);
         assert.sameValue(Number('+Infinity'), Infinity);
         assert.sameValue(Number('-Infinity'), -Infinity);
         assert.sameValue(Number('INFINITY'), NaN);
         assert.sameValue(Number('infinity'), NaN);
         assert.sameValue(Number('inf'), NaN);"
    ));
}

#[test]
fn exponentiation_of_unit_magnitude_by_infinity_is_nan() {
    assert!(sync_pass(
        "assert.sameValue(1 ** Infinity, NaN);
         assert.sameValue((-1) ** Infinity, NaN);
         assert.sameValue(1 ** -Infinity, NaN);
         assert.sameValue((-1) ** -Infinity, NaN);"
    ));
}
