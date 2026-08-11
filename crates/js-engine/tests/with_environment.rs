//! Permanent gates for Object Environment Records created by `with`.

use js_engine::{Engine, ExecutionOutcome};

fn sync_pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn var_initializers_resolve_through_object_environment() {
    assert!(sync_pass(
        r#"
        var x = 0, y = 0, absent;
        var scope = { x: 1, y: 2 };
        with (scope) {
          var x = 3;
          var { value: y } = { value: 4 };
          var absent = 5;
        }
        assert.sameValue(scope.x, 3);
        assert.sameValue(scope.y, 4);
        assert.sameValue(x, 0);
        assert.sameValue(y, 0);
        assert.sameValue(absent, 5);
        "#,
    ));
}

#[test]
fn for_var_targets_resolve_through_object_environment() {
    assert!(sync_pass(
        r#"
        var x = 0;
        var scope = { x: 1 };
        with (scope) {
          for (var x of [2, 3]) {}
        }
        assert.sameValue(scope.x, 3);
        assert.sameValue(x, 0);
        "#,
    ));
}

#[test]
fn with_applies_update_empty_to_statement_completion() {
    assert!(sync_pass(
        r#"
        assert.sameValue(eval('1; with ({}) {}'), undefined);
        assert.sameValue(eval('1; with ({}) { 2; }'), 2);
        assert.sameValue(
          eval('1; do { with ({}) { 3; break; } } while (false)'),
          3
        );
        assert.sameValue(
          eval('1; do { with ({}) { break; } } while (false)'),
          undefined
        );
        "#,
    ));
}

#[test]
fn abrupt_exits_restore_the_outer_environment() {
    assert!(sync_pass(
        r#"
        var x = 0;
        var scope = { x: 1 };

        do { with (scope) { break; } } while (false);
        x = 2;
        assert.sameValue(x, 2);
        assert.sameValue(scope.x, 1);

        try { with (scope) { throw 3; } } catch (e) {
          x = e;
        }
        assert.sameValue(x, 3);
        assert.sameValue(scope.x, 1);

        var i = 0;
        while (i++ < 1) {
          with (scope) { continue; }
        }
        x = 4;
        assert.sameValue(x, 4);
        assert.sameValue(scope.x, 1);

        function leaveByReturn() {
          with (scope) { return x; }
        }
        assert.sameValue(leaveByReturn(), 1);
        x = 5;
        assert.sameValue(x, 5);
        assert.sameValue(scope.x, 1);
        "#,
    ));
}

#[test]
fn primitive_with_expression_is_boxed() {
    assert!(sync_pass(
        r#"
        var observed;
        with ('abc') { observed = length; }
        assert.sameValue(observed, 3);
        assert.throws(TypeError, function() { with (null) {} });
        assert.throws(TypeError, function() { with (undefined) {} });
        "#,
    ));
}

#[test]
fn unscopables_selects_the_first_available_environment() {
    assert!(sync_pass(
        r#"
        var x = 1;
        var outer = { x: 2 };
        var inner = { x: 3 };
        inner[Symbol.unscopables] = { x: true };
        var observed;
        with (outer) { with (inner) { observed = x; } }
        assert.sameValue(observed, 2);
        "#,
    ));
}

#[test]
fn get_binding_value_rechecks_property_after_unscopables() {
    assert!(sync_pass(
        r#"
        var calls = 0;
        var scope = {
          x: 1,
          get [Symbol.unscopables]() {
            calls++;
            delete this.x;
            return null;
          }
        };
        with (scope) {
          assert.throws(ReferenceError, function() {
            'use strict';
            return x;
          });
        }
        assert.sameValue(calls, 1);
        "#,
    ));
}

#[test]
fn identifier_calls_use_the_with_base_object_as_this() {
    assert!(sync_pass(
        r#"
        var getterThis, callThis, escaped;
        var scope = {
          get method() {
            getterThis = this;
            return function() { callThis = this; };
          }
        };
        with (scope) {
          method();
          escaped = function() { return method(); };
        }
        assert.sameValue(getterThis, scope);
        assert.sameValue(callThis, scope);
        callThis = null;
        escaped();
        assert.sameValue(callThis, scope, 'captured object environment');
        "#,
    ));
}

#[test]
fn var_initializer_keeps_the_pre_rhs_binding_reference() {
    assert!(sync_pass(
        r#"
        var value;
        var scope = { value: 1 };
        with (scope) {
          var value = delete scope.value;
        }
        assert.sameValue(scope.value, true);
        assert.sameValue(value, undefined);
        "#,
    ));
}
