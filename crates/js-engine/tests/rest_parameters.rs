use js_engine::{Engine, ExecutionOutcome};

fn sync_pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn rest_parameter_collects_remaining_arguments_into_array() {
    assert!(sync_pass(
        "function f(first, ...rest) {
           assert.sameValue(Array.isArray(rest), true);
           assert.sameValue(rest.length, 3);
           assert.sameValue(rest.join(','), '2,3,4');
         }
         f(1, 2, 3, 4);"
    ));
}

#[test]
fn rest_parameter_is_independent_from_arguments_object() {
    assert!(sync_pass(
        "function f(first, ...rest) {
           arguments[1] = 99;
           rest[1] = 88;
           assert.sameValue(first, 1);
           assert.sameValue(rest.join(','), '2,88');
           assert.sameValue(arguments[1], 99);
         }
         f(1, 2, 3);"
    ));
}

#[test]
fn rest_parameter_supports_nested_binding_pattern() {
    assert!(sync_pass(
        "function f(...[first, second = 9]) { return first + second; }
         assert.sameValue(f(2), 11);
         assert.sameValue(f(2, 3), 5);"
    ));
}

#[test]
fn class_constructors_share_rest_parameter_prologue() {
    assert!(sync_pass(
        "class Base {
           constructor(...values) { this.base = values; }
         }
         class Derived extends Base {
           constructor(...values) {
             super(...values);
             this.derived = values;
           }
         }
         var value = new Derived(1, 2, 3);
         assert.sameValue(value.base.join(','), '1,2,3');
         assert.sameValue(value.derived.join(','), '1,2,3');"
    ));
}
