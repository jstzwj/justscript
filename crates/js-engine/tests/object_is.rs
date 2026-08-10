//! Permanent gates for `Object.is` / SameValue.

use js_engine::{Engine, ExecutionOutcome};

fn sync_pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn object_is_uses_same_value_for_numbers_and_identity_for_objects() {
    assert!(sync_pass(
        r#"
        assert.sameValue(Object.is(NaN, NaN), true);
        assert.sameValue(Object.is(+0, -0), false);
        assert.sameValue(Object.is(-0, -0), true);
        assert.sameValue(Object.is(false, 0), false);
        assert.sameValue(Object.is(true, 1), false);
        assert.sameValue(Object.is('', 0), false);
        var object = {};
        assert.sameValue(Object.is(object, object), true);
        assert.sameValue(Object.is({}, {}), false);
        assert.sameValue(Object.is(), true);
        "#,
    ));
}

#[test]
fn object_is_has_standard_function_metadata() {
    assert!(sync_pass(
        r#"
        assert.sameValue(Object.is.name, 'is');
        assert.sameValue(Object.is.length, 2);
        "#,
    ));
}
