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

#[test]
fn resizable_array_buffer_tracks_limits_and_zero_fills_growth() {
    assert!(sync_pass(
        "var buffer = new ArrayBuffer(2, { maxByteLength: 8 });
         assert.sameValue(buffer.byteLength, 2);
         assert.sameValue(buffer.maxByteLength, 8);
         assert.sameValue(buffer.resizable, true);
         var bytes = new Uint8Array(buffer);
         bytes[0] = 9;
         buffer.resize(4);
         assert.sameValue(buffer.byteLength, 4);
         assert.sameValue(bytes.length, 4);
         assert.sameValue(bytes[0], 9);
         assert.sameValue(bytes[2], 0);
         buffer.resize(1);
         assert.sameValue(bytes.length, 1);
         assert.throws(RangeError, function () { buffer.resize(9); });
         var fixed = new ArrayBuffer(1);
         assert.sameValue(fixed.resizable, false);
         assert.sameValue(fixed.maxByteLength, 1);
         assert.throws(TypeError, function () { fixed.resize(0); });"
    ));
}

#[test]
fn fixed_and_length_tracking_views_follow_resize_bounds() {
    assert!(sync_pass(
        "var buffer = new ArrayBuffer(4, { maxByteLength: 8 });
         var fixed = new Uint8Array(buffer, 1, 2);
         var tracking = new Uint8Array(buffer, 1);
         assert.sameValue(fixed.length, 2);
         assert.sameValue(tracking.length, 3);
         buffer.resize(2);
         assert.sameValue(fixed.length, 0);
         assert.sameValue(fixed.byteLength, 0);
         assert.sameValue(fixed.byteOffset, 0);
         assert.sameValue(tracking.length, 1);
         assert.sameValue(tracking.byteOffset, 1);
         buffer.resize(3);
         assert.sameValue(fixed.length, 2);
         assert.sameValue(fixed.byteOffset, 1);
         assert.sameValue(tracking.length, 2);
         buffer.resize(0);
         assert.sameValue(tracking.length, 0);
         assert.sameValue(tracking.byteOffset, 0);
         buffer.resize(5);
         assert.sameValue(fixed.length, 2);
         assert.sameValue(tracking.length, 4);"
    ));
}

#[test]
fn typed_array_buffer_constructor_checks_offset_alignment_and_length() {
    assert!(sync_pass(
        "var buffer = new ArrayBuffer(8, { maxByteLength: 16 });
         var fixed = new Uint16Array(buffer, 2, 2);
         var tracking = new Uint16Array(buffer, 2);
         assert.sameValue(fixed.byteOffset, 2);
         assert.sameValue(fixed.byteLength, 4);
         assert.sameValue(tracking.length, 3);
         assert.throws(RangeError, function () { new Uint16Array(buffer, 1); });
         assert.throws(RangeError, function () { new Uint16Array(buffer, 6, 2); });
         assert.throws(RangeError, function () { new Uint16Array(buffer, -1); });"
    ));
}

#[test]
fn typed_array_store_revalidates_index_after_value_conversion_resizes_buffer() {
    assert!(sync_pass(
        "var buffer = new ArrayBuffer(0, { maxByteLength: 1 });
         var array = new Int8Array(buffer);
         array[0] = { valueOf: function () { buffer.resize(1); return 100; } };
         assert.sameValue(array.length, 1);
         assert.sameValue(array[0], 100);"
    ));
}

#[test]
fn concrete_typed_arrays_share_the_typed_array_intrinsic_chain() {
    assert!(sync_pass(
        "var TypedArray = Object.getPrototypeOf(Int8Array);
         assert.sameValue(Object.getPrototypeOf(Uint8Array), TypedArray);
         assert.sameValue(Object.getPrototypeOf(Int8Array.prototype), TypedArray.prototype);
         assert.sameValue(Object.getPrototypeOf(BigInt64Array.prototype), TypedArray.prototype);
         assert.sameValue(TypedArray.prototype.constructor, TypedArray);
         class MyUint16Array extends Uint16Array {}
         assert.sameValue(MyUint16Array.BYTES_PER_ELEMENT, 2);
         var subclass = new MyUint16Array([3, 4]);
         assert.sameValue(subclass.length, 2);
         assert.sameValue(subclass[1], 4);
         assert.throws(TypeError, function () { TypedArray(); });
         assert.throws(TypeError, function () { new TypedArray(); });"
    ));
}

#[test]
fn test262_harness_exposes_is_primitive_for_typed_array_helpers() {
    assert!(sync_pass(
        "assert.sameValue(isPrimitive(1), true);
         assert.sameValue(isPrimitive(Symbol()), true);
         assert.sameValue(isPrimitive({}), false);
         assert.sameValue(isPrimitive(function () {}), false);"
    ));
}

#[test]
fn bigint_global_coerces_exact_values_and_is_not_constructible() {
    assert!(sync_pass(
        "assert.sameValue(BigInt(3), 3n);
         assert.sameValue(BigInt(true), 1n);
         assert.sameValue(BigInt('0xff'), 255n);
         assert.sameValue(BigInt({ valueOf: function () { return 7; } }), 7n);
         assert.sameValue(BigInt.prototype.valueOf.call(Object(9n)), 9n);
         assert.throws(RangeError, function () { BigInt(1.5); });
         assert.throws(SyntaxError, function () { BigInt('1.5'); });
         assert.throws(TypeError, function () { BigInt(); });
         assert.throws(TypeError, function () { new BigInt(1); });"
    ));
}

#[test]
fn typed_array_iterator_distinguishes_out_of_bounds_from_empty_tracking_view() {
    assert!(sync_pass(
        "var fixedBuffer = new ArrayBuffer(4, { maxByteLength: 8 });
         var fixed = new Uint8Array(fixedBuffer, 1, 2);
         var fixedIterator = fixed.values();
         assert.sameValue(fixedIterator.next().done, false);
         fixedBuffer.resize(1);
         assert.throws(TypeError, function () { fixedIterator.next(); });
         var trackingBuffer = new ArrayBuffer(2, { maxByteLength: 4 });
         var tracking = new Uint8Array(trackingBuffer);
         var trackingIterator = tracking.values();
         assert.sameValue(trackingIterator.next().done, false);
         trackingBuffer.resize(0);
         assert.sameValue(trackingIterator.next().done, true);
         var offsetBuffer = new ArrayBuffer(4, { maxByteLength: 8 });
         var offset = new Uint8Array(offsetBuffer, 2);
         var offsetIterator = offset.values();
         offsetBuffer.resize(1);
         assert.throws(TypeError, function () { offsetIterator.next(); });"
    ));
}

#[test]
fn for_in_enumerates_typed_array_indices_in_order() {
    assert!(sync_pass(
        "var buffer = new ArrayBuffer(8, { maxByteLength: 16 });
         var array = new Uint16Array(buffer, 2, 3);
         var keys = '';
         for (var key in array) { keys += key; }
         assert.sameValue(keys, '012');"
    ));
}
