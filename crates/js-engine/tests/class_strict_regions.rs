use js_engine::{Engine, ExecutionOutcome};

fn sync_pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn function_created_in_class_heritage_is_strict() {
    assert!(sync_pass(
        r#"
        var Derived = class extends function() { arguments.callee; } {};
        var threw = false;
        try { new Derived(); }
        catch (error) { threw = error instanceof TypeError; }
        assert.sameValue(threw, true);
        "#,
    ));
}

#[test]
fn computed_class_key_is_evaluated_in_strict_mode() {
    assert!(sync_pass(
        r#"
        assert.throws(ReferenceError, function() {
          class C { [undeclared = 1]() {} }
        });
        assert.sameValue(typeof undeclared, 'undefined');
        "#,
    ));
}

#[test]
fn function_created_in_computed_class_key_inherits_strictness() {
    assert!(sync_pass(
        r#"
        var extracted;
        class C { [extracted = function() { return this; }]() {} }
        assert.sameValue(extracted(), undefined);
        "#,
    ));
}

#[test]
fn property_references_in_computed_class_keys_are_strict() {
    assert!(sync_pass(
        r#"
        var target = {};
        Object.defineProperty(target, 'fixed', {
          value: 1, writable: false, configurable: false
        });
        var setThrew = false;
        try { class C { [(target.fixed = 2, 'method')]() {} } }
        catch (error) { setThrew = error instanceof TypeError; }
        assert.sameValue(setThrew, true);

        var deleteThrew = false;
        try { class D { [(delete target.fixed, 'method')]() {} } }
        catch (error) { deleteThrew = error instanceof TypeError; }
        assert.sameValue(deleteThrew, true);
        "#,
    ));
}
