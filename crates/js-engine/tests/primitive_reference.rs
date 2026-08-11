use js_engine::{Engine, ExecutionOutcome};

fn sync_pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn primitive_put_value_visits_wrapper_prototype_proxy() {
    assert!(sync_pass(
        r#"
        var cases = [
          [Number.prototype, 0, 'number'],
          [String.prototype, '', 'string'],
          [Boolean.prototype, true, 'boolean'],
          [Symbol.prototype, Symbol('s'), 'symbol'],
          [BigInt.prototype, 0n, 'bigint']
        ];
        for (var i = 0; i < cases.length; i++) {
          var proto = cases[i][0];
          var primitive = cases[i][1];
          var label = cases[i][2];
          var calls = 0;
          var received;
          var oldParent = Object.getPrototypeOf(proto);
          Object.setPrototypeOf(proto, new Proxy({}, {
            set: function(target, key, value, receiver) {
              calls++;
              received = receiver;
              assert.sameValue(key, 'test262', label + ' key');
              assert.sameValue(value, 42, label + ' value');
              return true;
            }
          }));
          primitive.test262 = 42;
          assert.sameValue(calls, 1, label + ' trap count');
          assert.sameValue(received, primitive, label + ' primitive receiver');
          Object.setPrototypeOf(proto, oldParent);
        }
        "#,
    ));
}

#[test]
fn primitive_put_value_without_setter_is_strictness_sensitive() {
    assert!(sync_pass(
        r#"
        (1).missing = 1;
        assert.sameValue(1..missing, undefined, 'sloppy write is ignored');

        var threw = false;
        (function() {
          'use strict';
          try { 1..missing = 1; }
          catch (e) { threw = e instanceof TypeError; }
        })();
        assert.sameValue(threw, true, 'strict write throws TypeError');
        "#,
    ));
}

#[test]
fn primitive_put_value_calls_inherited_setter_with_original_receiver() {
    assert!(sync_pass(
        r#"
        var receiver;
        Object.defineProperty(Number.prototype, 'observed', {
          configurable: true,
          set: function(value) { 'use strict'; receiver = this; }
        });
        7..observed = 1;
        assert.sameValue(receiver, 7);
        delete Number.prototype.observed;
        "#,
    ));
}
