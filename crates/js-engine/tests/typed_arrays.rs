//! Permanent gates for ArrayBuffer-backed integer-indexed exotic objects.

use js_engine::{Engine, ExecutionOutcome};

fn sync_pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn typed_array_construction_indexing_and_iteration_share_storage() {
    assert!(sync_pass(
        "var values = new Int16Array([3, 2, 4, 1]);
         assert.sameValue(values.length, 4);
         assert.sameValue(values.byteLength, 8);
         assert.sameValue(values.byteOffset, 0);
         assert.sameValue(values.buffer.byteLength, 8);
         var seen = [];
         for (var value of values) {
           seen.push(value);
           values[1] = 64;
         }
         assert.compareArray(seen, [3, 64, 4, 1]);
         var alias = new Uint8Array(values.buffer);
         assert.sameValue(alias.buffer, values.buffer);
         assert.sameValue(alias.length, 8);"
    ));
}

#[test]
fn typed_array_numeric_conversions_use_element_kind() {
    assert!(sync_pass(
        "var i8 = new Int8Array([255, 128]);
         assert.sameValue(i8[0], -1);
         assert.sameValue(i8[1], -128);
         var u8 = new Uint8Array([-1, 256]);
         assert.sameValue(u8[0], 255);
         assert.sameValue(u8[1], 0);
         var clamped = new Uint8ClampedArray([-1, 1.5, 2.5, 300]);
         assert.sameValue(clamped[0], 0);
         assert.sameValue(clamped[1], 2);
         assert.sameValue(clamped[2], 2);
         assert.sameValue(clamped[3], 255);
         var f32 = new Float32Array([1.5]);
         assert.sameValue(f32[0], 1.5);"
    ));
}

#[test]
fn bigint_typed_arrays_preserve_bigint_numeric_domain() {
    assert!(sync_pass(
        "var signed = new BigInt64Array([1n, -1n]);
         assert.sameValue(signed[0], 1n);
         assert.sameValue(signed[1], -1n);
         var unsigned = new BigUint64Array([-1n]);
         assert.sameValue(unsigned[0], 18446744073709551615n);
         assert.throws(TypeError, function () { signed[0] = 1; });
         assert.throws(TypeError, function () { new Uint8Array([1n]); });"
    ));
}

#[test]
fn typed_array_iterator_methods_are_shared_and_non_reflectable() {
    assert!(sync_pass(
        "assert.sameValue(Int8Array.prototype.values, Int8Array.prototype[Symbol.iterator]);
         assert.sameValue(Int8Array.BYTES_PER_ELEMENT, 1);
         assert.sameValue(Float64Array.BYTES_PER_ELEMENT, 8);
         var array = new Uint16Array([7]);
         assert.compareArray(Object.getOwnPropertyNames(array), ['0']);
         assert.compareArray(Object.keys(array), ['0']);
         var iterator = array.values();
         assert.sameValue(iterator.next().value, 7);
         assert.sameValue(iterator.next().done, true);"
    ));
}

#[test]
fn typed_array_constructor_prefers_observable_iterator_over_array_like_length() {
    assert!(sync_pass(
        "var calls = 0;
         var source = { length: 99 };
         source[Symbol.iterator] = function () {
           var index = 0;
           return { next: function () {
             calls++;
             return index < 2 ? { value: ++index, done: false } : { done: true };
           } };
         };
         var array = new Uint8Array(source);
         assert.sameValue(array.length, 2);
         assert.sameValue(array[0], 1);
         assert.sameValue(array[1], 2);
         assert.sameValue(calls, 3);
         var fromSet = new Uint8Array(new Set([4, 5]));
         assert.sameValue(fromSet.length, 2);
         assert.sameValue(fromSet[0], 4);
         assert.sameValue(fromSet[1], 5);"
    ));
}

#[test]
fn legacy_proto_accessor_does_not_intercept_object_literal_data_properties() {
    assert!(sync_pass(
        "var proto = { inherited: true };
         var computed = { __proto__: proto, ['__proto__']: 42 };
         assert.sameValue(Object.getPrototypeOf(computed), proto);
         assert.sameValue(computed.__proto__, 42);
         assert.sameValue(computed.hasOwnProperty('__proto__'), true);
         var __proto__ = 7;
         var shorthand = { __proto__ };
         assert.sameValue(Object.getPrototypeOf(shorthand), Object.prototype);
         assert.sameValue(shorthand.__proto__, 7);
         assert.sameValue(shorthand.hasOwnProperty('__proto__'), true);"
    ));
}

#[test]
fn legacy_proto_setter_cannot_mutate_a_non_extensible_object() {
    assert!(sync_pass(
        "var object = Object.preventExtensions({});
         var original = Object.getPrototypeOf(object);
         try { object.__proto__ = {}; } catch (_) {}
         assert.sameValue(Object.getPrototypeOf(object), original);"
    ));
}
