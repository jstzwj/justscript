//! Permanent gates for `%Function.prototype.apply%` and its
//! `CreateListFromArrayLike` argument-list semantics.

use js_engine::{Engine, ExecutionOutcome};

fn sync_pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn apply_calls_target_with_receiver_and_array_arguments() {
    assert!(sync_pass(
        r#"
        function sum(a, b) { return this.base + a + b; }
        assert.sameValue(sum.apply({ base: 3 }, [4, 5]), 12);
        "#,
    ));
}

#[test]
fn apply_treats_nullish_argument_list_as_empty() {
    assert!(sync_pass(
        r#"
        function count() { return arguments.length; }
        assert.sameValue(count.apply(null, null), 0);
        assert.sameValue(count.apply(null, undefined), 0);
        assert.sameValue(count.apply(null), 0);
        "#,
    ));
}

#[test]
fn apply_observes_generic_array_like_get_order() {
    assert!(sync_pass(
        r#"
        var log = [];
        var list = {
          get length() { log.push('length'); return 2; },
          get 0() { log.push('zero'); return 6; },
          get 1() { log.push('one'); return 7; }
        };
        function pair(a, b) { return a + ',' + b; }
        assert.sameValue(pair.apply(null, list), '6,7');
        assert.sameValue(log.join(','), 'length,zero,one');
        "#,
    ));
}

#[test]
fn apply_checks_callable_before_observing_argument_list() {
    assert!(sync_pass(
        r#"
        var touched = false;
        var list = { get length() { touched = true; return 0; } };
        assert.throws(TypeError, function() {
          Function.prototype.apply.call({}, null, list);
        });
        assert.sameValue(touched, false);
        "#,
    ));
}

#[test]
fn apply_propagates_array_like_abrupt_completion() {
    assert!(sync_pass(
        r#"
        var marker = new Test262Error('length');
        assert.throws(Test262Error, function() {
          (function() {}).apply(null, {
            get length() { throw marker; }
          });
        });
        assert.throws(TypeError, function() {
          (function() {}).apply(null, 1);
        });
        "#,
    ));
}

#[test]
fn apply_is_a_real_function_prototype_method_with_standard_metadata() {
    assert!(sync_pass(
        r#"
        var desc = Object.getOwnPropertyDescriptor(Function.prototype, 'apply');
        assert.sameValue(typeof desc.value, 'function');
        assert.sameValue(desc.value.name, 'apply');
        assert.sameValue(desc.value.length, 2);
        assert.sameValue(desc.writable, true);
        assert.sameValue(desc.enumerable, false);
        assert.sameValue(desc.configurable, true);
        "#,
    ));
}
