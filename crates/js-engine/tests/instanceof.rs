use js_engine::{Engine, ExecutionOutcome};

fn sync_pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn symbol_has_instance_is_observable_and_receives_constructor() {
    assert!(sync_pass(
        "var receiver, argument;
         var constructor = {
           [Symbol.hasInstance](value) { receiver = this; argument = value; return 'yes'; }
         };
         assert.sameValue(42 instanceof constructor, true);
         assert.sameValue(receiver, constructor);
         assert.sameValue(argument, 42);"
    ));
}

#[test]
fn symbol_has_instance_getter_abrupt_completion_propagates() {
    assert!(sync_pass(
        "var error;
         var constructor = {};
         Object.defineProperty(constructor, Symbol.hasInstance, {
           get() { error = new Test262Error(); throw error; }
         });
         var caught;
         try { 0 instanceof constructor; } catch (value) { caught = value; }
         assert.sameValue(caught, error);"
    ));
}

#[test]
fn primitive_lhs_short_circuits_before_prototype_validation() {
    assert!(sync_pass(
        "Function.prototype.prototype = true;
         assert.sameValue(0 instanceof Function.prototype, false);"
    ));
}

#[test]
fn ordinary_has_instance_observes_prototype_getter_once() {
    assert!(sync_pass(
        "var calls = 0;
         Object.defineProperty(Function.prototype, 'prototype', {
           get() { calls += 1; return Array.prototype; }
         });
         assert.sameValue([] instanceof Function.prototype, true);
         assert.sameValue(calls, 1);"
    ));
}

#[test]
fn array_prototype_constructor_backlink_matches_realm_constructor() {
    assert!(sync_pass(
        "var value = [];
         assert.sameValue(value instanceof Array, true);
         assert.sameValue(value.constructor, Array);"
    ));
}
