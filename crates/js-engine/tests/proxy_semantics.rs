use js_engine::{Engine, ExecutionOutcome};

fn sync_pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn copy_data_properties_preserves_proxy_own_keys_order() {
    assert!(sync_pass(
        "var log = [];
         var source = new Proxy({}, {
           ownKeys: function () { return ['2', '1']; },
           getOwnPropertyDescriptor: function (_, key) {
             log.push(key);
             return { value: key, enumerable: true, configurable: true };
           },
           get: function (_, key) { return key; }
         });
         var copy = { ...source };
         assert.sameValue(log.join(','), '2,1');
         assert.sameValue(copy[2], '2');
         assert.sameValue(copy[1], '1');"
    ));
}

#[test]
fn object_rest_checks_exclusions_before_proxy_descriptor_trap() {
    assert!(sync_pass(
        "var log = [];
         var source = new Proxy({ skip: 1, keep: 2 }, {
           ownKeys: function () { return ['skip', 'keep']; },
           getOwnPropertyDescriptor: function (target, key) {
             log.push(key);
             return Object.getOwnPropertyDescriptor(target, key);
           }
         });
         var { skip, ...rest } = source;
         assert.sameValue(skip, 1);
         assert.sameValue(rest.keep, 2);
         assert.sameValue(log.join(','), 'keep');"
    ));
}

#[test]
fn proxy_own_keys_rejects_duplicate_entries() {
    assert!(sync_pass(
        "var threw = false;
         try { ({ ...new Proxy({}, { ownKeys: function () { return ['x', 'x']; } }) }); }
         catch (error) { threw = error instanceof TypeError; }
         assert.sameValue(threw, true);"
    ));
}

#[test]
fn proxy_own_keys_rejects_non_property_keys() {
    assert!(sync_pass(
        "var threw = false;
         try { ({ ...new Proxy({}, { ownKeys: function () { return [1]; } }) }); }
         catch (error) { threw = error instanceof TypeError; }
         assert.sameValue(threw, true);"
    ));
}

#[test]
fn callable_proxy_dispatches_apply_trap_and_preserves_typeof() {
    assert!(sync_pass(
        "var calls = 0;
         function target(value) { return value + 1; }
         var proxy = new Proxy(target, {
           apply: function (fn, receiver, args) {
             calls++;
             assert.sameValue(fn, target);
             return fn.call(receiver, args[0]) + 10;
           }
         });
         assert.sameValue(typeof proxy, 'function');
         assert.sameValue(proxy(2), 13);
         assert.sameValue(calls, 1);"
    ));
}

#[test]
fn constructable_proxy_dispatches_construct_trap() {
    assert!(sync_pass(
        "function Target(value) { this.value = value; }
         var proxy = new Proxy(Target, {
           construct: function (fn, args, newTarget) {
             assert.sameValue(fn, Target);
             assert.sameValue(newTarget, proxy);
             return { value: args[0] + 10 };
           }
         });
         assert.sameValue(new proxy(2).value, 12);"
    ));
}

#[test]
fn revocation_keeps_callability_identity_but_disables_internal_methods() {
    assert!(sync_pass(
        "var record = Proxy.revocable(function () { return 1; }, {});
         assert.sameValue(typeof record.proxy, 'function');
         record.revoke();
         record.revoke();
         assert.sameValue(typeof record.proxy, 'function');
         for (var operation of [
           function () { record.proxy(); },
           function () { record.proxy.x; },
           function () { record.proxy.x = 1; },
           function () { 'x' in record.proxy; },
           function () { ({ ...record.proxy }); }
         ]) {
           var threw = false;
           try { operation(); } catch (error) { threw = error instanceof TypeError; }
           assert.sameValue(threw, true);
         }"
    ));
}

#[test]
fn non_callable_proxy_stays_object_after_revocation() {
    assert!(sync_pass(
        "var record = Proxy.revocable({}, {});
         record.revoke();
         assert.sameValue(typeof record.proxy, 'object');"
    ));
}
