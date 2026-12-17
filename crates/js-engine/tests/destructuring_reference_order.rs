use js_engine::{Engine, ExecutionOutcome};

fn sync_pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn exhausted_iterator_reuses_the_prepared_member_reference() {
    assert!(sync_pass(
        "var log = [];
         function source() {
           var iterator = {
             next() {
               log.push('step');
               return { get done() { log.push('done'); return true; } };
             }
           };
           return { [Symbol.iterator]() { log.push('iterator'); return iterator; } };
         }
         function target() {
           log.push('target');
           return target = { set value(v) { log.push('set:' + v); } };
         }
         function key() {
           log.push('key');
           return { toString() { log.push('to-key'); return 'value'; } };
         }
         ([target()[key()]] = source());
         assert.compareArray(log,
           ['iterator', 'target', 'key', 'step', 'done', 'to-key', 'set:undefined']);"
    ));
}

#[test]
fn exhausted_iterator_prepares_each_remaining_reference_once() {
    assert!(sync_pass(
        "var log = [];
         function target(name) {
           log.push('target:' + name);
           return { set value(v) { log.push('set:' + name + ':' + v); } };
         }
         var key = { toString() { log.push('to-key'); return 'value'; } };
         ([target('a')[key], target('b')[key]] = []);
         assert.compareArray(log, [
           'target:a', 'to-key', 'set:a:undefined',
           'target:b', 'to-key', 'set:b:undefined'
         ]);"
    ));
}

#[test]
fn iterator_value_is_read_between_reference_evaluation_and_put_value() {
    assert!(sync_pass(
        "var log = [];
         var target = { set value(v) { log.push('set:' + v); } };
         var key = { toString() { log.push('to-key'); return 'value'; } };
         var iterator = {
           next() {
             log.push('step');
             return {
               get done() { log.push('done'); return false; },
               get value() { log.push('value'); return 7; }
             };
           },
           return() { return { done: true }; }
         };
         ([
           (log.push('target'), target)[(log.push('key'), key)]
         ] = { [Symbol.iterator]() { return iterator; } });
         assert.compareArray(log,
           ['target', 'key', 'step', 'done', 'value', 'to-key', 'set:7']);"
    ));
}

#[test]
fn computed_source_key_is_converted_before_target_reference() {
    assert!(sync_pass(
        "var log = [];
         var sourceKey = { toString() { log.push('source-key'); return 'p'; } };
         var targetKey = { toString() { log.push('target-key'); return 'q'; } };
         var source = { get p() { log.push('get'); return undefined; } };
         var target = { set q(v) { log.push('set:' + v); } };
         var env = new Proxy({}, {
           has(t, key) { log.push('binding:' + key); return false; }
         });
         var fallback = 9;
         with (env) {
           ({ [sourceKey]: target[targetKey] = fallback } = source);
         }
         assert.compareArray(log, [
           'binding:source', 'binding:sourceKey', 'source-key',
           'binding:target', 'binding:targetKey', 'get',
           'binding:fallback', 'target-key', 'set:9'
         ]);"
    ));
}

#[test]
fn var_binding_reference_is_resolved_before_source_get() {
    assert!(sync_pass(
        "var log = [];
         var sourceKey = { toString() { log.push('source-key'); return 'p'; } };
         var source = { get p() { log.push('get'); return undefined; } };
         var env = new Proxy({}, {
           has(t, key) { log.push('binding:' + key); return false; }
         });
         var fallback = 3;
         var result;
         with (env) {
           var { [sourceKey]: result = fallback } = source;
         }
         assert.compareArray(log, [
           'binding:source', 'binding:sourceKey', 'source-key',
           'binding:result', 'get', 'binding:fallback'
         ]);
         assert.sameValue(result, 3);"
    ));
}

#[test]
fn exhausted_elements_keep_targets_across_defaults_and_rest() {
    assert!(sync_pass(r#"
        var events = [], out = {};
        function target(k) { events.push(k); return k; }
        function init() { events.push("init"); return 7; }
        var source = {
          [Symbol.iterator]() {
            return { next() { events.push("next"); return { done: true }; } };
          }
        };
        [out[target("a")], , out[target("b")] = init(), ...out[target("c")]] = source;
        assert.compareArray(events, ["a", "next", "b", "init", "c"]);
        assert.sameValue(out.b, 7);
        assert.compareArray(out.c, []);
    "#));
}
