use js_engine::{Engine, ExecutionOutcome};

fn pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn inherited_descriptor_fields_and_accessors_are_observed() {
    assert!(pass(
        r#"
var target = {};
var log = [];
var proto = {};
Object.defineProperty(proto, 'enumerable', {
  get: function () { log.push('enumerable'); return true; }
});
Object.defineProperty(proto, 'value', {
  get: function () { log.push('value'); return 42; }
});
var descriptor = Object.create(proto);
Object.defineProperty(target, 'x', descriptor);
assert.sameValue(target.x, 42);
assert.sameValue(Object.prototype.propertyIsEnumerable.call(target, 'x'), true);
assert.compareArray(log, ['enumerable', 'value']);
"#,
    ));
}

#[test]
fn to_property_descriptor_reads_fields_once_in_spec_order() {
    assert!(pass(
        r#"
var log = [];
var descriptor = {};
for (const key of ['enumerable', 'configurable', 'value', 'writable', 'get', 'set']) {
  Object.defineProperty(descriptor, key, {
    get: function () {
      log.push(key);
      return key === 'get' || key === 'set' ? undefined : key === 'value' ? 1 : true;
    }
  });
}
assert.throws(TypeError, function () {
  Object.defineProperty({}, 'x', descriptor);
});
assert.compareArray(log, ['enumerable', 'configurable', 'value', 'writable', 'get', 'set']);
"#,
    ));
}

#[test]
fn proxy_has_and_get_traps_drive_descriptor_conversion() {
    assert!(pass(
        r#"
var log = [];
var descriptor = new Proxy({}, {
  has: function (_, key) {
    log.push('has:' + key);
    return key === 'value';
  },
  get: function (_, key) {
    log.push('get:' + key);
    return 9;
  }
});
var target = {};
Object.defineProperty(target, 'x', descriptor);
assert.sameValue(target.x, 9);
assert.compareArray(log, [
  'has:enumerable', 'has:configurable', 'has:value', 'get:value',
  'has:writable', 'has:get', 'has:set'
]);
"#,
    ));
}

#[test]
fn accessor_fields_require_callable_or_undefined() {
    assert!(pass(
        r#"
for (const field of ['get', 'set']) {
  for (const invalid of [null, false, 0, '', {}]) {
    var descriptor = {};
    descriptor[field] = invalid;
    assert.throws(TypeError, function () {
      Object.defineProperty({}, 'x', descriptor);
    });
  }
}
"#,
    ));
}

#[test]
fn array_set_length_coerces_twice_and_deletes_trailing_elements() {
    assert!(pass(
        r#"
let calls = 0;
const array = [0, 1, 2, 3];
Object.defineProperty(array, "length", {
  value: { valueOf() { calls++; return 2; } }
});
// ArraySetLength performs ToUint32 and then ToNumber on the input.
assert.sameValue(calls, 2);
assert.throws(RangeError, () => { array.length = { valueOf() { return calls++; } }; });
assert.sameValue(calls, 4);
assert.sameValue(array.length, 2);
assert.sameValue(2 in array, false);
assert.sameValue(3 in array, false);
"#,
    ));
}

#[test]
fn array_set_length_rolls_back_at_non_configurable_index() {
    assert!(pass(
        r#"
const array = [0, 1, 2, 3];
Object.defineProperty(array, "2", { configurable: false });
assert.throws(TypeError, () => Object.defineProperty(array, "length", {
  value: 1,
  writable: false
}));
assert.sameValue(array.length, 3);
assert.sameValue(Object.getOwnPropertyDescriptor(array, "length").writable, false);
assert.sameValue(3 in array, false);
assert.sameValue(2 in array, true);
"#,
    ));
}

#[test]
fn array_non_writable_length_rejects_index_growth_before_writing() {
    assert!(pass(
        r#"
const array = [0];
Object.defineProperty(array, "length", { writable: false });
assert.throws(TypeError, () => Object.defineProperty(array, "1", { value: 1 }));
assert.sameValue(Reflect.defineProperty(array, "1", { value: 1 }), false);
assert.sameValue(array.length, 1);
assert.sameValue(1 in array, false);
"#,
    ));
}

#[test]
fn array_set_length_rejects_non_uint32_values() {
    assert!(pass(
        r#"
for (const value of [undefined, -1, 1.5, Infinity, 2 ** 32, "nope"]) {
  assert.throws(RangeError, () => Object.defineProperty([], "length", { value }));
}
"#,
    ));
}

#[test]
fn define_properties_converts_every_descriptor_before_writing() {
    assert!(pass(
        r#"
var target = {};
var descriptors = {
  first: { value: 1 },
  second: { get: 1 }
};
assert.throws(TypeError, function () {
  Object.defineProperties(target, descriptors);
});
assert.sameValue(Object.prototype.hasOwnProperty.call(target, 'first'), false);
"#,
    ));
}

#[test]
fn proxy_define_property_receives_only_present_descriptor_fields() {
    assert!(pass(
        r#"
var seen;
var target = new Proxy({}, {
  defineProperty: function (_, key, descriptor) {
    seen = descriptor;
    return true;
  }
});
assert.sameValue(Reflect.defineProperty(target, 'x', { value: 3 }), true);
assert.sameValue(seen.value, 3);
assert.compareArray(Object.keys(seen), ['value']);
"#,
    ));
}

#[test]
fn proxy_delete_trap_is_shared_by_reflect_and_array_methods() {
    assert!(pass(
        r#"
var calls = [];
var target = {0: 'x', length: 1};
var proxy = new Proxy(target, {
  deleteProperty: function (object, key) {
    calls.push(key);
    return false;
  }
});
assert.sameValue(Reflect.deleteProperty(proxy, '0'), false);
assert.throws(TypeError, function () {
  Array.prototype.pop.call(proxy);
});
assert.compareArray(calls, ['0', '0']);
assert.sameValue(target[0], 'x');
"#,
    ));
}

#[test]
fn enumerable_own_properties_observe_snapshot_then_live_descriptors() {
    assert!(pass(
        r#"
var log = [];
var target = {};
Object.defineProperty(target, 'a', {
  enumerable: true,
  get: function () {
    log.push('get:a');
    delete target.b;
    Object.defineProperty(target, 'c', {enumerable: false});
    target.d = 4;
    return 1;
  }
});
target.b = 2;
target.c = 3;
assert.compareArray(Object.values(target), [1]);
assert.compareArray(log, ['get:a']);
assert.compareArray(Object.keys(target), ['a', 'd']);

var thrown = {};
Object.defineProperty(target, 'x', {
  enumerable: true,
  get: function () { throw thrown; }
});
try {
  Object.entries(target);
  throw new Test262Error('expected getter error');
} catch (error) {
  assert.sameValue(error, thrown);
}
"#,
    ));
}

#[test]
fn proxy_own_keys_enforces_target_invariants_and_drives_enumeration() {
    assert!(pass(
        r#"
var fixed = {};
Object.defineProperty(fixed, 'required', {
  value: 1, enumerable: true, configurable: false
});
assert.throws(TypeError, function () {
  Reflect.ownKeys(new Proxy(fixed, {ownKeys: function () { return []; }}));
});

var closed = {a: 1};
Object.preventExtensions(closed);
assert.throws(TypeError, function () {
  Reflect.ownKeys(new Proxy(closed, {ownKeys: function () { return ['a', 'extra']; }}));
});

var log = [];
var source = new Proxy({a: 1, b: 2}, {
  ownKeys: function () { log.push('ownKeys'); return ['b', 'a']; },
  getOwnPropertyDescriptor: function (target, key) {
    log.push('desc:' + key);
    return {value: target[key], enumerable: true, configurable: true};
  },
  get: function (target, key) { log.push('get:' + key); return target[key]; }
});
assert.compareArray(Object.values(source), [2, 1]);
assert.compareArray(log, ['ownKeys', 'desc:b', 'get:b', 'desc:a', 'get:a']);

var nested = new Proxy(new Proxy({0: 1, a: 2}, {}), {ownKeys: null});
assert.compareArray(Object.keys(nested), ['0', 'a']);
"#,
    ));
}

#[test]
fn prototype_and_extensibility_internal_methods_observe_proxy_invariants() {
    assert!(pass(
        r#"
var proto = {};
var target = Object.create(proto);
var calls = [];
var proxy = new Proxy(target, {
  getPrototypeOf: function (object) { calls.push('getProto'); return proto; },
  setPrototypeOf: function (object, value) {
    calls.push(value === proto ? 'setProto' : 'setOther');
    return true;
  },
  isExtensible: function (object) {
    calls.push('isExtensible');
    return Reflect.isExtensible(object);
  },
  preventExtensions: function (object) {
    calls.push('preventExtensions');
    return Reflect.preventExtensions(object);
  }
});
assert.sameValue(Reflect.getPrototypeOf(proxy), proto);
assert.sameValue(Reflect.setPrototypeOf(proxy, proto), true);
assert.sameValue(Reflect.isExtensible(proxy), true);
assert.sameValue(Reflect.preventExtensions(proxy), true);
assert.sameValue(Reflect.isExtensible(proxy), false);
assert.compareArray(calls, [
  'getProto', 'setProto', 'isExtensible', 'preventExtensions', 'isExtensible'
]);

assert.throws(TypeError, function () {
  Object.getPrototypeOf(new Proxy(target, {getPrototypeOf: function () { return {}; }}));
});
assert.throws(TypeError, function () {
  Reflect.setPrototypeOf(new Proxy(target, {setPrototypeOf: function () { return true; }}), {});
});
assert.throws(TypeError, function () {
  Object.isExtensible(new Proxy({}, {isExtensible: function () { return false; }}));
});
assert.throws(TypeError, function () {
  Object.preventExtensions(new Proxy({}, {preventExtensions: function () { return true; }}));
});
"#,
    ));
}

#[test]
fn ordinary_set_prototype_rejects_cycles_and_object_reflect_differ_on_primitives() {
    assert!(pass(
        r#"
var a = {};
var b = Object.create(a);
assert.sameValue(Reflect.setPrototypeOf(a, b), false);
assert.throws(TypeError, function () { Object.setPrototypeOf(a, b); });

assert.sameValue(Object.setPrototypeOf(1, null), 1);
assert.sameValue(Object.isExtensible(1), false);
assert.sameValue(Object.preventExtensions(1), 1);
assert.sameValue(Object.getPrototypeOf(1), Number.prototype);
for (const method of [
  Reflect.getPrototypeOf, Reflect.setPrototypeOf,
  Reflect.isExtensible, Reflect.preventExtensions
]) {
  assert.throws(TypeError, function () { method(1, null); });
}
"#,
    ));
}

#[test]
fn define_property_validates_target_then_key_then_descriptor() {
    assert!(pass(
        r#"
var log = [];
var key = { toString: function () { log.push('key'); return 'x'; } };
var descriptor = {};
Object.defineProperty(descriptor, 'value', {
  get: function () { log.push('descriptor'); return 1; }
});
assert.throws(TypeError, function () {
  Object.defineProperty(null, key, descriptor);
});
assert.compareArray(log, []);
Object.defineProperty({}, key, descriptor);
assert.compareArray(log, ['key', 'descriptor']);

log = [];
assert.throws(TypeError, function () {
  Reflect.defineProperty(1, key, descriptor);
});
assert.compareArray(log, []);
"#,
    ));
}

#[test]
fn proxy_get_own_property_descriptor_enforces_target_invariants() {
    assert!(pass(
        r#"
var fixed = {};
Object.defineProperty(fixed, 'x', {value: 1, configurable: false});
assert.throws(TypeError, function () {
  Object.getOwnPropertyDescriptor(new Proxy(fixed, {
    getOwnPropertyDescriptor: function () { return undefined; }
  }), 'x');
});
assert.throws(TypeError, function () {
  Object.getOwnPropertyDescriptor(new Proxy({}, {
    getOwnPropertyDescriptor: function () {
      return {value: 1, configurable: false};
    }
  }), 'x');
});
var closed = Object.preventExtensions({x: 1});
assert.throws(TypeError, function () {
  Object.getOwnPropertyDescriptor(new Proxy(closed, {
    getOwnPropertyDescriptor: function () { return undefined; }
  }), 'x');
});
"#,
    ));
}

#[test]
fn proxy_define_property_enforces_target_invariants_after_true_trap() {
    assert!(pass(
        r#"
var closed = Object.preventExtensions({});
assert.throws(TypeError, function () {
  Reflect.defineProperty(new Proxy(closed, {
    defineProperty: function () { return true; }
  }), 'x', {value: 1});
});
var configurable = {};
Object.defineProperty(configurable, 'x', {configurable: true});
assert.throws(TypeError, function () {
  Object.defineProperty(new Proxy(configurable, {
    defineProperty: function () { return true; }
  }), 'x', {configurable: false});
});
var frozen = {};
Object.defineProperty(frozen, 'x', {value: 1, writable: false, configurable: false});
assert.throws(TypeError, function () {
  Reflect.defineProperty(new Proxy(frozen, {
    defineProperty: function () { return true; }
  }), 'x', {value: 2});
});
assert.sameValue(Reflect.defineProperty(new Proxy({}, {
  defineProperty: function () { return false; }
}), 'x', {value: 1}), false);
"#,
    ));
}

#[test]
fn proxy_has_and_delete_cannot_hide_fixed_target_properties() {
    assert!(pass(
        r#"
var target = {};
Object.defineProperty(target, 'fixed', {value: 1, configurable: false});
var hidden = new Proxy(target, {
  has: function () { return false; },
  deleteProperty: function () { return true; }
});
assert.throws(TypeError, function () { 'fixed' in hidden; });
assert.throws(TypeError, function () { Reflect.deleteProperty(hidden, 'fixed'); });

var closed = Object.preventExtensions({loose: 1});
var closedProxy = new Proxy(closed, {
  has: function () { return false; },
  deleteProperty: function () { return true; }
});
assert.throws(TypeError, function () { 'loose' in closedProxy; });
assert.throws(TypeError, function () { Reflect.deleteProperty(closedProxy, 'loose'); });
"#,
    ));
}

#[test]
fn proxy_set_cannot_lie_about_frozen_data_or_accessor_properties() {
    assert!(pass(
        r#"
var data = {};
Object.defineProperty(data, 'x', {
  value: 1, writable: false, configurable: false
});
var dataProxy = new Proxy(data, {set: function () { return true; }});
assert.sameValue(Reflect.set(dataProxy, 'x', 1), true);
assert.throws(TypeError, function () { Reflect.set(dataProxy, 'x', 2); });

var accessor = {};
Object.defineProperty(accessor, 'x', {
  get: function () { return 1; }, configurable: false
});
assert.throws(TypeError, function () {
  Reflect.set(new Proxy(accessor, {set: function () { return true; }}), 'x', 1);
});
"#,
    ));
}

#[test]
fn array_prototype_is_an_array_exotic_with_real_length() {
    assert!(pass(
        r#"
assert.sameValue(Array.isArray(Array.prototype), true);
assert.sameValue('length' in Array.prototype, true);
assert.sameValue(Array.prototype.length, 0);
assert.sameValue(Object.prototype.hasOwnProperty.call(Array.prototype, 'length'), true);
assert.sameValue(Object.prototype.propertyIsEnumerable.call(Array.prototype, 'length'), false);
var descriptor = Object.getOwnPropertyDescriptor(Array.prototype, 'length');
assert.sameValue(descriptor.writable, true);
assert.sameValue(descriptor.enumerable, false);
assert.sameValue(descriptor.configurable, false);
"#,
    ));
}

#[test]
fn object_has_own_uses_the_observable_own_property_operation() {
    assert!(pass(
        r#"
var descriptor = Object.getOwnPropertyDescriptor(Object, 'hasOwn');
assert.sameValue(Object.hasOwn.name, 'hasOwn');
assert.sameValue(Object.hasOwn.length, 2);
assert.sameValue(descriptor.writable, true);
assert.sameValue(descriptor.enumerable, false);
assert.sameValue(descriptor.configurable, true);

var proto = {inherited: true};
var object = Object.create(proto);
object.own = 1;
var symbol = Symbol('own');
object[symbol] = 2;
assert.sameValue(Object.hasOwn(object, 'own'), true);
assert.sameValue(Object.hasOwn(object, 'inherited'), false);
assert.sameValue(Object.hasOwn(object, symbol), true);
assert.sameValue(Object.hasOwn('abc', 1), true);
assert.sameValue(Object.hasOwn('abc', 'length'), true);

var log = [];
var key = {toString: function () { log.push('key'); return 'x'; }};
var proxy = new Proxy({x: 1}, {
  getOwnPropertyDescriptor: function (target, property) {
    log.push('trap:' + property);
    return Reflect.getOwnPropertyDescriptor(target, property);
  }
});
assert.sameValue(Object.hasOwn(proxy, key), true);
assert.compareArray(log, ['key', 'trap:x']);

log = [];
assert.throws(TypeError, function () { Object.hasOwn(null, key); });
assert.compareArray(log, []);
assert.throws(TypeError, function () { Object.hasOwn(undefined, key); });
assert.compareArray(log, []);
"#,
    ));
}

#[test]
fn object_assign_uses_observable_internal_methods_in_key_order() {
    assert!(pass(
        r#"
var symbol = Symbol('s');
var log = [];
var sourceTarget = {};
Object.defineProperty(sourceTarget, 'hidden', {value: 0, enumerable: false});
Object.defineProperty(sourceTarget, 'a', {
  enumerable: true,
  get: function () { log.push('get:a'); return 1; }
});
Object.defineProperty(sourceTarget, symbol, {
  enumerable: true,
  value: 2
});
var source = new Proxy(sourceTarget, {
  ownKeys: function () { log.push('ownKeys'); return [symbol, 'a', 'hidden']; },
  getOwnPropertyDescriptor: function (target, key) {
    log.push('desc:' + String(key));
    return Reflect.getOwnPropertyDescriptor(target, key);
  },
  get: function (target, key, receiver) {
    log.push('proxyGet:' + String(key));
    return Reflect.get(target, key, receiver);
  }
});
var writes = [];
var target = new Proxy({}, {
  set: function (object, key, value, receiver) {
    writes.push(String(key) + ':' + value);
    return Reflect.set(object, key, value, receiver);
  }
});
assert.sameValue(Object.assign(target, source), target);
assert.compareArray(log, [
  'ownKeys', 'desc:Symbol(s)', 'proxyGet:Symbol(s)',
  'desc:a', 'proxyGet:a', 'get:a', 'desc:hidden'
]);
assert.compareArray(writes, ['Symbol(s):2', 'a:1']);
assert.sameValue(target[symbol], 2);
assert.sameValue(target.a, 1);

assert.sameValue(Object.assign({}, null, undefined).constructor, Object);
var boxed = Object.assign('abc', {x: 1});
assert.sameValue(typeof boxed, 'object');
assert.sameValue(boxed.x, 1);
assert.throws(TypeError, function () { Object.assign(null, {x: 1}); });

var frozen = Object.preventExtensions({});
assert.throws(TypeError, function () { Object.assign(frozen, {x: 1}); });
"#,
    ));
}
