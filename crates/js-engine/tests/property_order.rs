use js_engine::{Engine, ExecutionOutcome};

fn sync_pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn class_prototype_keys_preserve_constructor_and_method_creation_order() {
    assert!(sync_pass(
        "class C { a() {} [1]() {} c() {} [2]() {} }
         assert.compareArray(
           Object.getOwnPropertyNames(C.prototype),
           ['1', '2', 'constructor', 'a', 'c']
         );"
    ));
}

#[test]
fn deleting_and_readding_property_moves_it_to_end_of_for_in_order() {
    assert!(sync_pass(
        "var object = { p1: 1, p2: 2, p3: 3 };
         object.p4 = 4;
         object[2] = 2;
         object[0] = 0;
         object[1] = 1;
         delete object.p1;
         delete object.p3;
         object.p1 = 1;
         var keys = [];
         for (var key in object) keys.push(key);
         assert.compareArray(keys, ['0', '1', '2', 'p2', 'p4', 'p1']);"
    ));
}

#[test]
fn for_in_skips_array_length_and_non_enumerable_prototype_methods() {
    assert!(sync_pass(
        "var values = new Array();
         values[0] = 'a';
         values[1] = 'b';
         values[2] = 'c';
         Array.prototype.reduce = function () {};
         var keys = [];
         for (var key in values) keys.push(key);
         assert.compareArray(keys, ['0', '1', '2']);"
    ));
}

#[test]
fn get_own_property_descriptors_preserves_accessors_symbols_and_key_order() {
    assert!(sync_pass(
        "var calls = 0;
         var symbol = Symbol('key');
         var getter = function () { calls++; return 1; };
         var object = { 2: 'two', get value() { calls++; return 2; }, 1: 'one' };
         Object.defineProperty(object, 'hidden', {
           get: getter, enumerable: false, configurable: true
         });
         object[symbol] = 3;
         var descriptors = Object.getOwnPropertyDescriptors(object);
         assert.sameValue(calls, 0);
         assert.sameValue(descriptors.value.get.call(object), 2);
         assert.sameValue(calls, 1);
         assert.sameValue(descriptors.hidden.get, getter);
         assert.sameValue(descriptors.hidden.enumerable, false);
         assert.sameValue(descriptors[symbol].value, 3);
         assert.compareArray(Object.getOwnPropertyNames(descriptors), ['1', '2', 'value', 'hidden']);
         assert.compareArray(Object.getOwnPropertySymbols(descriptors), [symbol]);"
    ));
}

#[test]
fn get_own_property_descriptors_uses_exotic_internal_methods() {
    assert!(sync_pass(
        "var stringDescriptors = Object.getOwnPropertyDescriptors('ab');
         assert.sameValue(stringDescriptors[0].value, 'a');
         assert.sameValue(stringDescriptors[0].writable, false);
         assert.sameValue(stringDescriptors[0].enumerable, true);
         assert.sameValue(stringDescriptors[0].configurable, false);
         assert.sameValue(stringDescriptors.length.value, 2);
         assert.sameValue(stringDescriptors.length.enumerable, false);

         var target = { 0: 1, value: 2 };
         var symbol = Symbol('proxy');
         target[symbol] = 3;
         var observed = [];
         var proxy = new Proxy(target, {
           getOwnPropertyDescriptor: function (_, key) {
             observed.push(key);
             return Object.getOwnPropertyDescriptor(target, key);
           }
         });
         Object.getOwnPropertyDescriptors(proxy);
         assert.compareArray(observed, ['0', 'value', symbol]);

         var regexp = /x/g;
         regexp.extra = true;
         assert.compareArray(
           Reflect.ownKeys(Object.getOwnPropertyDescriptors(regexp)),
           ['lastIndex', 'extra']
         );"
    ));
}
