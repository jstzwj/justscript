//! Permanent gates for collection internal slots and synchronous iterators.

use js_engine::{Engine, ExecutionOutcome};

fn sync_pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn array_iterator_methods_share_intrinsics_and_kinds() {
    assert!(sync_pass(
        "assert.sameValue(Array.prototype.values, Array.prototype[Symbol.iterator]);
         var keys = []; for (var key of [10, 20].keys()) keys.push(key);
         assert.compareArray(keys, [0, 1]);
         var entries = []; for (var entry of [10, 20].entries()) entries.push(entry);
         assert.compareArray(entries[0], [0, 10]);
         assert.compareArray(entries[1], [1, 20]);"
    ));
}

#[test]
fn iterator_state_is_not_reflectable_and_iterator_is_self_iterable() {
    assert!(sync_pass(
        "var it = [1].values();
         assert.compareArray(Object.getOwnPropertyNames(it), []);
         assert.sameValue(it[Symbol.iterator](), it);
         assert.sameValue(Object.prototype.toString.call(it), '[object Array Iterator]');"
    ));
}

#[test]
fn array_iterator_uses_observable_get_and_propagates_abrupt() {
    assert!(sync_pass(
        "var error = {};
         var array = [1];
         Object.defineProperty(array, '0', { get: function () { throw error; } });
         var observed;
         try { array.values().next(); } catch (caught) { observed = caught; }
         assert.sameValue(observed, error);"
    ));
}

#[test]
fn defining_array_index_extends_length_before_iteration() {
    assert!(sync_pass(
        "var error = {};
         var array = [];
         Object.defineProperty(array, '0', { get: function () { throw error; } });
         var observed;
         try { for (var value of array) {} } catch (caught) { observed = caught; }
         assert.sameValue(array.length, 1);
         assert.sameValue(observed, error);"
    ));
}

#[test]
fn map_basic_operations_and_same_value_zero() {
    assert!(sync_pass(
        "var map = new Map();
         assert.sameValue(map.set(NaN, 1), map);
         assert.sameValue(map.get(NaN), 1);
         map.set(-0, 2);
         assert.sameValue(map.has(0), true);
         assert.sameValue(map.size, 2);
         assert.sameValue(map.delete(NaN), true);
         assert.sameValue(map.delete(NaN), false);
         assert.sameValue(map.size, 1);
         map.clear();
         assert.sameValue(map.size, 0);"
    ));
}

#[test]
fn set_basic_operations_and_method_identity() {
    assert!(sync_pass(
        "var set = new Set();
         assert.sameValue(set.add(NaN), set);
         set.add(NaN).add(-0);
         assert.sameValue(set.size, 2);
         assert.sameValue(set.has(0), true);
         assert.sameValue(set.delete(NaN), true);
         assert.sameValue(Set.prototype.keys, Set.prototype.values);
         assert.sameValue(Set.prototype.values, Set.prototype[Symbol.iterator]);"
    ));
}

#[test]
fn map_iterator_is_live_across_delete_readd_and_growth() {
    assert!(sync_pass(
        "var map = new Map([[0, 'zero'], [1, 'one']]);
         var iterator = map.keys();
         assert.sameValue(iterator.next().value, 0);
         map.delete(1);
         map.set(2, 'two');
         map.set(1, 'one-again');
         assert.sameValue(iterator.next().value, 2);
         assert.sameValue(iterator.next().value, 1);
         assert.sameValue(iterator.next().done, true);"
    ));
}

#[test]
fn set_iterator_is_live_across_clear_and_growth() {
    assert!(sync_pass(
        "var set = new Set([0, 1]);
         var iterator = set.values();
         assert.sameValue(iterator.next().value, 0);
         set.clear();
         set.add(2);
         assert.sameValue(iterator.next().value, 2);
         assert.sameValue(iterator.next().done, true);"
    ));
}

#[test]
fn collection_constructors_consume_iterables_and_for_of_uses_entries() {
    assert!(sync_pass(
        "var map = new Map([[1, 'a'], [2, 'b']]);
         var out = [];
         for (var entry of map) out.push(entry[0], entry[1]);
         assert.compareArray(out, [1, 'a', 2, 'b']);
         var values = []; for (var value of new Set([3, 3, 4])) values.push(value);
         assert.compareArray(values, [3, 4]);"
    ));
}

#[test]
fn collection_constructor_closes_iterator_on_bad_map_entry() {
    assert!(sync_pass(
        "var closed = false;
         var iterable = {
           [Symbol.iterator]: function () {
             return {
               next: function () { return { value: 1, done: false }; },
               return: function () { closed = true; return {}; }
             };
           }
         };
         var threw = false;
         try { new Map(iterable); } catch (e) { threw = e instanceof TypeError; }
         assert.sameValue(threw, true);
         assert.sameValue(closed, true);"
    ));
}

#[test]
fn collection_methods_brand_check_receivers() {
    assert!(sync_pass(
        "assert.throws(TypeError, function () { Map.prototype.get.call({}); });
         assert.throws(TypeError, function () { Set.prototype.add.call({}); });
         // %MapPrototype%/%SetPrototype% carry NO collection slot: even the
         // size accessor rejects them (the old `size === 0` reading was an
         // artifact of installing an empty [[SetData]] on the prototype).
         assert.throws(TypeError, function () { Map.prototype.size; });
         assert.throws(TypeError, function () { Set.prototype.size; });"
    ));
}

#[test]
fn map_and_set_methods_reject_weak_collection_receivers() {
    assert!(sync_pass(
        "assert.throws(TypeError, function () { Map.prototype.get.call(new WeakMap(), {}); });
         assert.throws(TypeError, function () { Set.prototype.add.call(new WeakSet(), {}); });
         assert.throws(TypeError, function () { WeakMap.prototype.get.call(new Map(), {}); });
         assert.throws(TypeError, function () { WeakSet.prototype.add.call(new Set(), {}); });"
    ));
}

#[test]
fn weak_map_core_operations_and_iterable_constructor() {
    assert!(sync_pass(
        "var a = {}, b = {};
         var map = new WeakMap([[a, 1]]);
         assert.sameValue(map.get(a), 1);
         assert.sameValue(map.set(b, 2), map);
         assert.sameValue(map.has(b), true);
         assert.sameValue(map.delete(a), true);
         assert.sameValue(map.has(a), false);
         assert.sameValue(map.get(1), undefined);
         assert.sameValue(map.has(1), false);
         var symbol = Symbol('key');
         map.set(symbol, 3);
         map.set(Symbol.hasInstance, 4);
         assert.sameValue(map.get(symbol), 3);
         assert.sameValue(map.get(Symbol.hasInstance), 4);
         var registered = Symbol.for('registered');
         assert.sameValue(Symbol.for('registered'), registered);
         assert.sameValue(Symbol.keyFor(registered), 'registered');
         assert.sameValue(map.has(registered), false);
         assert.throws(TypeError, function () { map.set(registered, 5); });
         assert.throws(TypeError, function () { map.set(1, 1); });"
    ));
}

#[test]
fn weak_set_core_operations_and_iterable_constructor() {
    assert!(sync_pass(
        "var a = {}, b = {};
         var set = new WeakSet([a]);
         assert.sameValue(set.has(a), true);
         assert.sameValue(set.add(b), set);
         assert.sameValue(set.delete(a), true);
         assert.sameValue(set.has(a), false);
         assert.sameValue(set.has(1), false);
         var symbol = Symbol('value');
         set.add(symbol);
         set.add(Symbol.hasInstance);
         assert.sameValue(set.has(symbol), true);
         assert.sameValue(set.has(Symbol.hasInstance), true);
         assert.sameValue(set.has(Symbol.for('registered')), false);
         assert.throws(TypeError, function () { set.add(Symbol.for('registered')); });
         assert.throws(TypeError, function () { set.add(1); });"
    ));
}

#[test]
fn weak_collections_are_non_iterable_and_have_no_size() {
    assert!(sync_pass(
        "var map = new WeakMap(), set = new WeakSet();
         assert.sameValue(map[Symbol.iterator], undefined);
         assert.sameValue(set[Symbol.iterator], undefined);
         assert.sameValue(map.size, undefined);
         assert.sameValue(set.size, undefined);
         assert.throws(TypeError, function () { WeakMap.prototype.has({}); });
         assert.throws(TypeError, function () { WeakSet.prototype.has({}); });
         assert.throws(TypeError, function () { WeakMap(); });
         assert.throws(TypeError, function () { WeakSet(); });"
    ));
}

#[test]
fn weak_map_upsert_methods_preserve_atomic_callback_semantics() {
    assert!(sync_pass(
        "'use strict';
         var map = new WeakMap(), key = {}, calls = 0;
         assert.sameValue(map.getOrInsert(key, 1), 1);
         assert.sameValue(map.getOrInsert(key, 2), 1);
         assert.sameValue(map.getOrInsertComputed(key, function () { calls++; }), 1);
         assert.sameValue(calls, 0);
         var other = {};
         var result = map.getOrInsertComputed(other, function (arg) {
           calls++;
           assert.sameValue(this, undefined);
           assert.sameValue(arg, other);
           map.set(other, 'intermediate');
           return 'final';
         });
         assert.sameValue(result, 'final');
         assert.sameValue(map.get(other), 'final');
         assert.sameValue(calls, 1);
         var thrown = {};
         assert.throws(Error, function () {
           map.getOrInsertComputed(thrown, function () { throw new Error(); });
         });
         assert.sameValue(map.has(thrown), false);"
    ));
}

#[test]
fn array_and_string_iterator_methods_are_generic() {
    assert!(sync_pass(
        "var arrayLike = { 0: 'a', length: 1 };
         var values = Array.prototype.values.call(arrayLike);
         assert.sameValue(values.next().value, 'a');
         var chars = String.prototype[Symbol.iterator].call(42);
         assert.sameValue(chars.next().value, '4');
         assert.sameValue(chars.next().value, '2');"
    ));
}

#[test]
fn collection_for_each_observes_live_growth() {
    assert!(sync_pass(
        "var map = new Map([[1, 'a']]);
         var seen = [];
         map.forEach(function (value, key, receiver) {
           seen.push(value, key, receiver === map);
           if (key === 1) map.set(2, 'b');
         });
         assert.compareArray(seen, ['a', 1, true, 'b', 2, true]);"
    ));
}

#[test]
fn for_of_assignment_abrupt_closes_iterator() {
    assert!(sync_pass(
        "var closed = 0;
         var receiver = { set value(_) { throw new Test262Error('assignment'); } };
         var iterable = { [Symbol.iterator]: function () { return {
           next: function () { return { value: 1, done: false }; },
           return: function () { closed++; return {}; }
         }; } };
         assert.throws(Test262Error, function () {
           for (receiver.value of iterable) {}
         });
         assert.sameValue(closed, 1);"
    ));
}

#[test]
fn nested_for_of_loops_keep_distinct_iterator_records() {
    assert!(sync_pass(
        "function* values() { yield 3; yield 7; }
         var result = [];
         for (var outer of values()) {
           result.push(outer);
           for (var inner of values()) result.push(inner);
         }
         assert.compareArray(result, [3, 3, 7, 7, 3, 7]);"
    ));
}
