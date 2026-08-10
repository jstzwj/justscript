//! Permanent gates for identifier Reference stability across RHS evaluation.

use js_engine::{Engine, ExecutionOutcome};

fn sync_pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

fn async_pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    engine.execute(source);
    engine.test262_done_called() && engine.test262_done_error().is_none()
}

#[test]
fn with_compound_assignment_keeps_initial_object_environment() {
    assert!(sync_pass(
        r#"
        var x = 0;
        var scope = {
          get x() { delete this.x; return 2; }
        };
        with (scope) { x *= 3; }
        assert.sameValue(scope.x, 6);
        assert.sameValue(x, 0);
        "#,
    ));
}

#[test]
fn with_simple_assignment_resolves_reference_before_rhs() {
    assert!(sync_pass(
        r#"
        var x = 1;
        var scope = { x: 2 };
        with (scope) { x = (delete scope.x, 5); }
        assert.sameValue(scope.x, 5);
        assert.sameValue(x, 1);
        "#,
    ));
}

#[test]
fn with_update_keeps_initial_object_environment() {
    assert!(sync_pass(
        r#"
        var x = 10;
        var scope = { get x() { delete this.x; return 4; } };
        var old;
        with (scope) { old = x++; }
        assert.sameValue(old, 4);
        assert.sameValue(scope.x, 5);
        assert.sameValue(x, 10);
        "#,
    ));
}

#[test]
fn strict_global_compound_rechecks_deleted_object_binding() {
    assert!(sync_pass(
        r#"
        Object.defineProperty(globalThis, 'x', {
          configurable: true,
          get() { delete globalThis.x; return 2; }
        });
        var caught = false;
        (function() {
          'use strict';
          try { x ^= 3; } catch (e) { caught = e instanceof ReferenceError; }
        })();
        assert.sameValue(caught, true);
        assert.sameValue('x' in globalThis, false);
        "#,
    ));
}

#[test]
fn direct_eval_shadow_does_not_retarget_prepared_reference() {
    assert!(sync_pass(
        r#"
        function outer() {
          var x = 3;
          var inner = (function() {
            x *= (eval('var x = 2;'), 4);
            return x;
          })();
          assert.sameValue(inner, 2);
          assert.sameValue(x, 12);
        }
        outer();
        "#,
    ));
}

#[test]
fn prepared_reference_survives_generator_suspension() {
    assert!(sync_pass(
        r#"
        var x = 20;
        var scope = { x: 2 };
        var iterator;
        with (scope) {
          iterator = (function*() { x += yield 3; })();
        }
        assert.sameValue(iterator.next().value, 3);
        delete scope.x;
        assert.sameValue(iterator.next(4).done, true);
        assert.sameValue(scope.x, 6);
        assert.sameValue(x, 20);
        "#,
    ));
}

#[test]
fn prepared_reference_survives_async_await_suspension() {
    assert!(async_pass(
        r#"
        var x = 20;
        var scope = { x: 2 };
        with (scope) {
          (async function() {
            x += await Promise.resolve(4);
            assert.sameValue(scope.x, 6);
            assert.sameValue(x, 6);
          })().then(function() {
            assert.sameValue(globalThis.x, 20);
            $DONE();
          }, $DONE);
        }
        delete scope.x;
        "#,
    ));
}
