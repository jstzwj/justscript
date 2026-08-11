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
fn shared_array_buffer_views_share_storage_and_keep_distinct_intrinsics() {
    assert!(sync_pass(
        "var buffer = new SharedArrayBuffer(4);
         var bytes = new Uint8Array(buffer);
         var words = new Uint16Array(buffer);
         bytes[0] = 9;
         assert.sameValue(words.buffer, buffer);
         assert.sameValue(new Uint8Array(buffer)[0], 9);
         assert.sameValue(buffer.byteLength, 4);
         assert.sameValue(buffer.maxByteLength, 4);
         assert.sameValue(buffer.growable, false);
         assert.sameValue(Object.getPrototypeOf(buffer), SharedArrayBuffer.prototype);
         assert.sameValue(buffer[Symbol.toStringTag], 'SharedArrayBuffer');
         assert.throws(TypeError, function () {
           return Object.getOwnPropertyDescriptor(ArrayBuffer.prototype, 'byteLength').get.call(buffer);
         });
         assert.throws(TypeError, function () {
           return Object.getOwnPropertyDescriptor(SharedArrayBuffer.prototype, 'byteLength').get.call(new ArrayBuffer(1));
         });"
    ));
}

#[test]
fn growable_shared_array_buffer_updates_tracking_views_without_shrinking() {
    assert!(sync_pass(
        "var buffer = new SharedArrayBuffer(2, { maxByteLength: 8 });
         var tracking = new Uint8Array(buffer);
         var fixed = new Uint8Array(buffer, 0, 2);
         tracking[0] = 7;
         assert.sameValue(buffer.growable, true);
         assert.sameValue(buffer.maxByteLength, 8);
         buffer.grow(5);
         assert.sameValue(buffer.byteLength, 5);
         assert.sameValue(tracking.length, 5);
         assert.sameValue(fixed.length, 2);
         assert.sameValue(tracking[0], 7);
         assert.sameValue(tracking[4], 0);
         assert.throws(RangeError, function () { buffer.grow(4); });
         assert.throws(RangeError, function () { buffer.grow(9); });
         assert.throws(TypeError, function () { new SharedArrayBuffer(1).grow(2); });
         assert.throws(TypeError, function () {
           SharedArrayBuffer.prototype.grow.call(new ArrayBuffer(1, { maxByteLength: 2 }), 2);
         });"
    ));
}

#[test]
fn data_view_uses_non_reflectable_slots_over_shared_and_resizable_storage() {
    assert!(sync_pass(
        "var shared = new SharedArrayBuffer(2, { maxByteLength: 4 });
         var bytes = new Uint8Array(shared);
         bytes[1] = 23;
         var view = new DataView(shared, 1);
         assert.sameValue(view.buffer, shared);
         assert.sameValue(view.byteOffset, 1);
         assert.sameValue(view.byteLength, 1);
         assert.sameValue(view.getUint8(0), 23);
         shared.grow(4);
         assert.sameValue(view.byteLength, 3);
         assert.sameValue(view.getUint8(2), 0);
         var fixed = new DataView(new ArrayBuffer(4), 1, 2);
         assert.sameValue(fixed.byteLength, 2);
         assert.compareArray(Object.getOwnPropertyNames(view), []);
         assert.throws(TypeError, function () {
           return DataView.prototype.getUint8.call({}, 0);
         });
         assert.throws(RangeError, function () { return fixed.getUint8(2); });"
    ));
}

#[test]
fn data_view_numeric_accessors_share_endian_and_numeric_conversion_semantics() {
    assert!(sync_pass(
        "var buffer = new ArrayBuffer(24);
         var view = new DataView(buffer);
         var bytes = new Uint8Array(buffer);
         view.setInt16(0, -2);
         assert.sameValue(bytes[0], 255);
         assert.sameValue(bytes[1], 254);
         assert.sameValue(view.getInt16(0), -2);
         assert.sameValue(view.getUint16(0), 65534);
         view.setUint32(2, 0x12345678, true);
         assert.compareArray(new Uint8Array(buffer, 2, 4), [0x78, 0x56, 0x34, 0x12]);
         assert.sameValue(view.getUint32(2, true), 0x12345678);
         view.setFloat16(6, 1.5);
         assert.sameValue(view.getFloat16(6), 1.5);
         view.setFloat32(8, -0, true);
         assert.sameValue(1 / view.getFloat32(8, true), -Infinity);
         view.setFloat64(12, Math.PI);
         assert.sameValue(view.getFloat64(12), Math.PI);
         view.setBigInt64(0, -1n, true);
         assert.sameValue(view.getBigInt64(0, true), -1n);
         assert.sameValue(view.getBigUint64(0, true), 18446744073709551615n);
         assert.throws(TypeError, function () { view.setBigInt64(0, 1); });
         assert.throws(TypeError, function () { view.setInt32(0, 1n); });"
    ));
}

#[test]
fn data_view_set_converts_value_before_rechecking_resizable_view_bounds() {
    assert!(sync_pass(
        "var buffer = new ArrayBuffer(8, { maxByteLength: 8 });
         var view = new DataView(buffer, 0, 8);
         var calls = 0;
         var value = { valueOf: function () {
           calls++;
           buffer.resize(0);
           return 1;
         } };
         assert.throws(TypeError, function () { view.setInt32(0, value); });
         assert.sameValue(calls, 1);
         var poisoned = { valueOf: function () { throw new Test262Error('converted'); } };
         assert.throws(Test262Error, function () { view.setInt32(100, poisoned); });"
    ));
}

#[test]
fn data_view_accessors_throw_when_resize_makes_view_out_of_bounds() {
    assert!(sync_pass(
        "var buffer = new ArrayBuffer(4, { maxByteLength: 4 });
         var view = new DataView(buffer, 1, 2);
         buffer.resize(1);
         assert.sameValue(view.buffer, buffer);
         assert.throws(TypeError, function () { return view.byteLength; });
         assert.throws(TypeError, function () { return view.byteOffset; });"
    ));
}

#[test]
fn data_view_constructor_revalidates_bounds_after_new_target_prototype_access() {
    assert!(sync_pass(
        "var buffer = new ArrayBuffer(3, { maxByteLength: 3 });
         var calls = 0;
         var C = function () {}.bind(null);
         Object.defineProperty(C, 'prototype', { get: function () {
           calls++;
           buffer.resize(2);
           return {};
         } });
         assert.throws(RangeError, function () {
           Reflect.construct(DataView, [buffer, 1, 2], C);
         });
         assert.sameValue(calls, 1);"
    ));
}

#[test]
fn immutable_array_buffers_preserve_reads_and_reject_all_view_writes() {
    assert!(sync_pass(
        "var source = new ArrayBuffer(4);
         new Uint8Array(source).set([1, 2, 3, 4]);
         var immutable = source.transferToImmutable();
         assert.sameValue(source.byteLength, 0);
         assert.sameValue(immutable.immutable, true);
         assert.sameValue(immutable.resizable, false);
         assert.compareArray(new Uint8Array(immutable), [1, 2, 3, 4]);
         assert.sameValue(new DataView(immutable).getUint16(0), 0x0102);
         var calls = 0;
         assert.throws(TypeError, function () {
           new DataView(immutable).setUint8({ valueOf: function () { calls++; return 0; } }, 9);
         });
         assert.sameValue(calls, 0);
         assert.throws(TypeError, function () { Reflect.set(new Uint8Array(immutable), '0', 9); });
         assert.throws(TypeError, function () { immutable.transferToImmutable(); });
         var copy = immutable.sliceToImmutable(1, 3);
         assert.sameValue(copy.immutable, true);
         assert.compareArray(new Uint8Array(copy), [2, 3]);
         assert.compareArray(new Uint8Array(immutable), [1, 2, 3, 4]);"
    ));
}

#[test]
fn array_buffer_is_view_and_species_slice_follow_internal_slots() {
    assert!(sync_pass(
        "var source = new ArrayBuffer(4);
         new Uint8Array(source).set([1, 2, 3, 4]);
         assert.sameValue(ArrayBuffer.isView(source), false);
         assert.sameValue(ArrayBuffer.isView(new Uint8Array(source)), true);
         assert.sameValue(ArrayBuffer.isView(new DataView(source)), true);
         assert.sameValue(ArrayBuffer.isView(new Proxy(new Uint8Array(source), {})), false);
         var larger;
         source.constructor = { [Symbol.species]: function (length) {
           assert.sameValue(length, 2);
           return larger = new ArrayBuffer(4);
         }};
         var sliced = source.slice(1, 3);
         assert.sameValue(sliced, larger);
         assert.sameValue(sliced.byteLength, 4);
         assert.compareArray(new Uint8Array(sliced), [2, 3, 0, 0]);
         source.constructor = { [Symbol.species]: function () {
           return new ArrayBuffer(1).transferToImmutable();
         }};
         assert.throws(TypeError, function () { source.slice(0, 1); });"
    ));
}

#[test]
fn array_buffer_transfer_copies_bytes_detaches_source_and_tracks_resizability() {
    assert!(sync_pass(
        "var source = new ArrayBuffer(3, { maxByteLength: 8 });
         new Uint8Array(source).set([7, 8, 9]);
         var grown = source.transfer(5);
         assert.sameValue(source.detached, true);
         assert.sameValue(source.byteLength, 0);
         assert.sameValue(grown.resizable, true);
         assert.sameValue(grown.maxByteLength, 8);
         assert.compareArray(new Uint8Array(grown), [7, 8, 9, 0, 0]);
         var fixed = grown.transferToFixedLength(2);
         assert.sameValue(grown.detached, true);
         assert.sameValue(fixed.resizable, false);
         assert.sameValue(fixed.maxByteLength, 2);
         assert.compareArray(new Uint8Array(fixed), [7, 8]);
         assert.throws(TypeError, function () { grown.transfer(); });"
    ));
}

#[test]
fn array_buffer_slice_uses_complete_subclass_constructor_identity() {
    assert!(sync_pass(
        "class CustomBuffer extends ArrayBuffer {}
         var source = new CustomBuffer(3);
         new Uint8Array(source).set([4, 5, 6]);
         assert.sameValue(source.constructor, CustomBuffer);
         var sliced = source.slice(1);
         assert.sameValue(sliced instanceof CustomBuffer, true);
         assert.sameValue(sliced instanceof ArrayBuffer, true);
         assert.compareArray(new Uint8Array(sliced), [5, 6]);"
    ));
}

#[test]
fn array_splice_filters_immutable_typed_array_factory_without_losing_holes() {
    assert!(sync_pass(
        "var factories = [function a(){}, function b(){}, function immutable(){}];
         factories.splice(2, 1);
         assert.sameValue(factories.length, 2);
         assert.sameValue(factories[0].name, 'a');
         assert.sameValue(factories[1].name, 'b');
         var sparse = [0, , 2, 3];
         var removed = sparse.splice(1, 2, 7);
         assert.sameValue(removed.length, 2);
         assert.sameValue(0 in removed, false);
         assert.sameValue(removed[1], 2);
         assert.compareArray(sparse, [0, 7, 3]);
         var generic = {0: 'x', 2: 'z', length: 3};
         removed = Array.prototype.splice.call(generic, 0, 2, 'a');
         assert.sameValue(removed[0], 'x');
         assert.sameValue(1 in removed, false);
         assert.sameValue(generic[0], 'a');
         assert.sameValue(generic[1], 'z');
         assert.sameValue(generic.length, 2);"
    ));
}

#[test]
fn typed_array_from_and_of_use_typed_array_create_and_element_conversion() {
    assert!(sync_pass(
        "assert.sameValue(Uint8Array.from, Int16Array.from);
         assert.sameValue(Uint8Array.of, Int16Array.of);
         var receiver = { bias: 3 };
         var mapped = Uint8Array.from(new Set([1, 2]), function (value, index) {
           assert.sameValue(this, receiver);
           return value + index + this.bias;
         }, receiver);
         assert.sameValue(Object.getPrototypeOf(mapped), Uint8Array.prototype);
         assert.compareArray(mapped, [4, 6]);
         assert.compareArray(Int16Array.from({ 0: 7, 1: 8, length: 2 }), [7, 8]);"
    ));
}

#[test]
fn typed_array_from_and_of_support_bigint_and_custom_constructors() {
    assert!(sync_pass(
        "assert.compareArray(BigInt64Array.of(1n, -2n), [1n, -2n]);
         assert.throws(TypeError, function () { BigInt64Array.of(1); });
         var target = new Uint8Array(3);
         function custom() { return target; }
         assert.sameValue(Uint8Array.from.call(custom, [9, 8]), target);
         assert.compareArray(target, [9, 8, 0]);"
    ));
}

#[test]
fn typed_array_from_and_of_reject_invalid_custom_constructor_results() {
    assert!(sync_pass(
        "assert.throws(TypeError, function () {
           Uint8Array.of.call(function () { return {}; }, 1);
         });"
    ));
}

#[test]
fn typed_array_from_and_of_reject_too_small_custom_result() {
    assert!(sync_pass(
        "assert.throws(TypeError, function () {
           Uint8Array.of.call(function () { return new Uint8Array(0); }, 1);
         });"
    ));
}

#[test]
fn typed_array_new_target_non_object_prototype_uses_concrete_intrinsic() {
    assert!(sync_pass(
        "function C() {}
         C.prototype = null;
         var array = Reflect.construct(Uint16Array, [2], C);
         assert.sameValue(Object.getPrototypeOf(array), Uint16Array.prototype);
         assert.sameValue(array.length, 2);"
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
fn canonical_numeric_keys_do_not_fall_through_to_ordinary_properties() {
    assert!(sync_pass(
        "var proto = Object.getPrototypeOf(Int8Array.prototype);
         ['-0', '-1', '1.5', 'NaN', 'Infinity'].forEach(function (key) {
           Object.defineProperty(proto, key, {
             configurable: true,
             get: function () { throw new Test262Error('prototype getter'); }
           });
           var array = new Int8Array([7]);
           assert.sameValue(array[key], undefined);
           assert.sameValue(Reflect.has(array, key), false);
           assert.sameValue(delete array[key], true);
           assert.sameValue(Object.getOwnPropertyDescriptor(array, key), undefined);
           delete proto[key];
         });
         var array = new Int8Array([7]);
         array['01'] = 9;
         assert.sameValue(array['01'], 9);
         assert.sameValue(Reflect.has(array, '01'), true);"
    ));
}

#[test]
fn typed_array_element_delete_and_descriptor_follow_exotic_contract() {
    assert!(sync_pass(
        "var array = new Int8Array([7]);
         var descriptor = Object.getOwnPropertyDescriptor(array, '0');
         assert.sameValue(descriptor.value, 7);
         assert.sameValue(descriptor.writable, true);
         assert.sameValue(descriptor.enumerable, true);
         assert.sameValue(descriptor.configurable, true);
         assert.sameValue(delete array[0], false);
         assert.throws(TypeError, function () { 'use strict'; delete array[0]; });
         assert.sameValue(array[0], 7);"
    ));
}

#[test]
fn typed_array_define_property_validates_descriptor_and_converts_once() {
    assert!(sync_pass(
        "var array = new Int8Array([1]);
         assert.sameValue(Reflect.defineProperty(array, '0', {}), true);
         assert.sameValue(Reflect.defineProperty(array, '0', { configurable: false }), false);
         assert.sameValue(Reflect.defineProperty(array, '0', { enumerable: false }), false);
         assert.sameValue(Reflect.defineProperty(array, '0', { writable: false }), false);
         assert.sameValue(Reflect.defineProperty(array, '0', { get: function () {} }), false);
         assert.throws(TypeError, function () {
           Object.defineProperty(array, '0', { configurable: false });
         });
         var calls = 0;
         Object.defineProperty(array, '0', { value: {
           valueOf: function () { calls++; return 130; }
         }});
         assert.sameValue(calls, 1);
         assert.sameValue(array[0], -126);
         assert.sameValue(Reflect.defineProperty(array, '1', { value: {
           valueOf: function () { throw new Test262Error('must not convert'); }
         }}), false);"
    ));
}

#[test]
fn typed_array_set_respects_receiver_and_invalid_index_rules() {
    assert!(sync_pass(
        "var target = new Int8Array([1]);
         var receiver = {};
         var calls = 0;
         var value = { valueOf: function () { calls++; return 2; } };
         assert.sameValue(Reflect.set(target, '0', value, receiver), true);
         assert.sameValue(receiver[0], value);
         assert.sameValue(target[0], 1);
         assert.sameValue(calls, 0);
         assert.sameValue(Reflect.set(target, '2', value, receiver), true);
         assert.sameValue(receiver.hasOwnProperty('2'), false);
         assert.sameValue(calls, 0);
         target['2'] = value;
         assert.sameValue(calls, 1);
         assert.sameValue(target.hasOwnProperty('2'), false);"
    ));
}

#[test]
fn typed_array_reflection_and_proxy_receiver_paths_are_observable() {
    assert!(sync_pass(
        "var proto = Object.getPrototypeOf(Int8Array.prototype);
         Object.defineProperties(proto, {
           foo: { value: 3, configurable: true },
           blocked: { get: function () { return 4; }, configurable: true }
         });
         var array = new Int8Array([1]);
         assert.sameValue(Reflect.has(array, 'foo'), true);
         assert.sameValue(Reflect.getOwnPropertyDescriptor(array, '0').value, 1);
         var defines = 0;
         var receiver = new Proxy(Object.create(array), {
           defineProperty: function (target, key, descriptor) {
             defines++;
             return Reflect.defineProperty(target, key, descriptor);
           }
         });
         receiver[0] = 9;
         assert.sameValue(receiver[0], 9);
         assert.sameValue(array[0], 1);
         assert.sameValue(defines, 1);"
    ));
}

#[test]
fn array_from_subarray_and_bigint_conversion_support_typed_array_harness() {
    assert!(sync_pass(
        "var source = { 0: 3, 1: 4, length: 2 };
         assert.compareArray(Array.from(source, function (v, i) { return v + i; }), [3, 5]);
         var array = new Uint16Array([10, 20, 30, 40]);
         var middle = array.subarray(1, -1);
         assert.sameValue(middle.length, 2);
         assert.sameValue(middle.buffer, array.buffer);
         middle[0] = 99;
         assert.sameValue(array[1], 99);
         var big = new BigInt64Array(2);
         big[0] = false;
         big[1] = '7';
         assert.sameValue(big[0], 0n);
         assert.sameValue(big[1], 7n);
         assert.throws(SyntaxError, function () { big[0] = 'not a bigint'; });"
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
