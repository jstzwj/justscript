use js_engine::{Engine, ExecutionOutcome};

fn pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn callback_methods_use_observable_array_like_operations_and_skip_holes() {
    assert!(pass(
        r#"
const log = [];
const proto = { 1: 4 };
const object = Object.create(proto);
Object.defineProperty(object, 'length', {
  get() { log.push('length'); return 3; }
});
const mapped = Array.prototype.map.call(object, function (value, index, receiver) {
  log.push(index + ':' + value);
  assert.sameValue(receiver, object);
  return value * 2;
});
assert.compareArray(log, ['length', '1:4']);
assert.sameValue(0 in mapped, false);
assert.sameValue(mapped[1], 8);
assert.sameValue(mapped.length, 3);
"#,
    ));
}

#[test]
fn reduce_and_reduce_right_find_sparse_inherited_initial_values() {
    assert!(pass(
        r#"
const object = Object.create({ 0: 1, 2: 3 });
object.length = 4;
const left = [];
const right = [];
assert.sameValue(Array.prototype.reduce.call(object, (a, v, i) => {
  left.push(i); return a + v;
}), 4);
assert.sameValue(Array.prototype.reduceRight.call(object, (a, v, i) => {
  right.push(i); return a + v;
}), 4);
assert.compareArray(left, [2]);
assert.compareArray(right, [0]);
"#,
    ));
}

#[test]
fn callback_is_checked_even_when_array_like_is_empty() {
    assert!(pass(
        r#"
for (const name of ['map', 'filter', 'forEach', 'reduce', 'reduceRight', 'some', 'every']) {
  let threw = false;
  try { Array.prototype[name].call({ length: 0 }, null); }
  catch (error) { threw = error instanceof TypeError; }
  assert.sameValue(threw, true, name);
}
"#,
    ));
}

#[test]
fn empty_array_does_not_invoke_revoked_callable_proxy_callback() {
    assert!(pass(
        r#"
const record = Proxy.revocable(function () {}, {});
record.revoke();
const result = Array.prototype.map.call([], record.proxy);
assert.sameValue(result.length, 0);
"#,
    ));
}

#[test]
fn index_searches_observe_has_get_and_from_index() {
    assert!(pass(
        r#"
const log = [];
const target = { length: 4, 1: 'x', 3: 'x' };
const object = new Proxy(target, {
  has(t, key) { if (key !== 'length') log.push('h' + key); return key in t; },
  get(t, key) { if (key !== 'length') log.push('g' + key); return t[key]; }
});
assert.sameValue(Array.prototype.indexOf.call(object, 'x', 2), 3);
assert.sameValue(Array.prototype.lastIndexOf.call(object, 'x', 2), 1);
assert.compareArray(log, ['h2', 'h3', 'g3', 'h2', 'h1', 'g1']);
"#,
    ));
}

#[test]
fn array_species_recognizes_nested_proxy_targets() {
    assert!(pass(
        r#"
const array = [];
const proxy = new Proxy(new Proxy(array, {}), {});
function Species() {}
array.constructor = { [Symbol.species]: Species };
const result = Array.prototype.filter.call(proxy, () => true);
assert.sameValue(Object.getPrototypeOf(result), Species.prototype);
"#,
    ));
}

#[test]
fn math_and_json_array_like_callbacks_observe_intrinsic_tags() {
    assert!(pass(
        r#"
Math.length = 1; Math[0] = 1;
JSON.length = 1; JSON[0] = 2;
const math = Array.prototype.map.call(Math, (_, __, value) =>
  Object.prototype.toString.call(value));
const json = Array.prototype.filter.call(JSON, (_, __, value) =>
  Object.prototype.toString.call(value) === '[object JSON]');
assert.sameValue(math[0], '[object Math]');
assert.sameValue(json[0], 2);
"#,
    ));
}

#[test]
fn concat_observes_spreadability_length_holes_and_inherited_elements() {
    assert!(pass(
        r#"
const log = [];
const source = Object.create({ 1: 'inherited' });
Object.defineProperty(source, Symbol.isConcatSpreadable, {
  get() { log.push('spreadable'); return true; }
});
Object.defineProperty(source, 'length', {
  get() { log.push('length'); return 3; }
});
source[2] = 'own';
const result = [].concat(source);
assert.compareArray(log, ['spreadable', 'length']);
assert.sameValue(0 in result, false);
assert.sameValue(result[1], 'inherited');
assert.sameValue(result[2], 'own');
assert.sameValue(result.length, 3);
"#,
    ));
}

#[test]
fn concat_species_proxy_observes_define_property() {
    assert!(pass(
        r#"
const keys = [];
const target = {};
const proxy = new Proxy(target, {
  defineProperty(t, key, descriptor) {
    keys.push(key);
    return Reflect.defineProperty(t, key, descriptor);
  }
});
function Species() { return proxy; }
const array = [1, 2];
array.constructor = { [Symbol.species]: Species };
const result = array.concat(3);
assert.sameValue(result, proxy);
assert.compareArray(keys, ['0', '1', '2', 'length']);
assert.sameValue(result.length, 3);
"#,
    ));
}

#[test]
fn concat_checks_species_before_spreadability() {
    assert!(pass(
        r#"
const calls = [];
const array = [];
Object.defineProperty(array, 'constructor', {
  get() { calls.push('constructor'); return Array; }
});
Object.defineProperty(array, Symbol.isConcatSpreadable, {
  get() { calls.push('spreadable'); return false; }
});
array.concat();
assert.compareArray(calls, ['constructor', 'spreadable']);
"#,
    ));
}

#[test]
fn foreign_intrinsic_array_constructor_uses_current_realm_species_default() {
    assert!(pass(
        r#"
const array = [];
const foreignArray = $262.createRealm().global.Array;
let speciesReads = 0;
Object.defineProperty(foreignArray, Symbol.species, {
  get() { speciesReads++; return foreignArray; }
});
array.constructor = foreignArray;
const result = array.concat();
assert.sameValue(Object.getPrototypeOf(result), Array.prototype);
assert.sameValue(speciesReads, 0);
"#,
    ));
}

#[test]
fn includes_find_and_fill_share_observable_array_like_semantics() {
    assert!(pass(
        r#"
for (const method of [Array.prototype.includes, Array.prototype.find, Array.prototype.fill]) {
  assert.throws(TypeError, function () { method.call(null, function () {}); });
  assert.throws(TypeError, function () { method.call(undefined, function () {}); });
}
assert.sameValue([NaN].includes(NaN), true);

var gets = [];
var found = Array.prototype.find.call(new Proxy({length: 2}, {
  get: function (target, key, receiver) {
    gets.push(String(key));
    return Reflect.get(target, key, receiver);
  }
}), function (value, index) { return index === 1 && value === undefined; });
assert.sameValue(found, undefined);
assert.compareArray(gets, ['length', '0', '1']);

var writes = [];
var target = {length: 2};
Object.defineProperty(target, '0', {set: function (value) { writes.push(value); }});
Array.prototype.fill.call(target, 7, 0, 1);
assert.compareArray(writes, [7]);
"#,
    ));
}

#[test]
fn dense_fill_rechecks_resize_descriptors_and_prototype_after_coercion() {
    assert!(pass(r#"
let a = new Array(2048);
let start = { valueOf() {
    a.length = 10;
    Object.defineProperty(a, 99, { value: 3, writable: false });
    return 20;
} };
assert.throws(TypeError, () => a.fill(7, start));
assert.sameValue(a[98], 7);
assert.sameValue(a[99], 3);
assert.sameValue(a.length, 100);
let b = new Array(256), hits = 0;
let proto = Object.create(Array.prototype);
Object.defineProperty(proto, 113, { set(v) { hits += v } });
Object.setPrototypeOf(b, proto);
assert.sameValue(b.fill(42), b);
assert.sameValue(hits, 42);
assert.sameValue(Object.hasOwn(b, 113), false);
assert.sameValue(b[112], 42);
assert.sameValue(b[114], 42);
let c = new Array(32);
Object.defineProperty(c, "length", { writable: false });
c.fill(1, 10, 15);
assert.sameValue(c[14], 1);
assert.sameValue(9 in c, false);
assert.sameValue(15 in c, false);
assert.sameValue(c.length, 32);
"#));
}

#[test]
fn bulk_array_writes_keep_gc_roots_and_observable_push_pop_order() {
    assert!(pass(r#"
let a = new Array(1500);
$262.gc();
a.fill({x: 42}, 25, 1400);
$262.gc();
assert.sameValue(a[25], a[1399]);
assert.sameValue(a[979].x, 42);
assert.sameValue(24 in a, false);
assert.sameValue(1400 in a, false);
let b = [1, 2], proto = Object.create(Array.prototype);
let log = '';
Object.defineProperty(proto, 2, {
    set(x){ log += 's' + x },
    get(){ log += 'g'; return 7 }
});
Object.setPrototypeOf(b, proto);
assert.sameValue(b.push(3,4), 4);
assert.sameValue(b.pop(), 4);
assert.sameValue(b.pop(), 7);
assert.sameValue(log, 's3g');
assert.sameValue(b.length, 2);
let c = [1,2,3];
Object.defineProperty(c, 'length', { writable: false });
assert.throws(TypeError, () => c.pop());
assert.sameValue(c.length, 3);
assert.sameValue(2 in c, false);
assert.throws(TypeError, () => c.push(9));
"#));
}

#[test]
fn dense_array_literals_can_exceed_the_register_and_constant_index_width() {
    let elements = (0..65_537).map(|i| format!("[{i}]")).collect::<Vec<_>>().join(",");
    let source = format!(
        "const a=[{elements}]; assert.sameValue(a.length,65537);
         assert.sameValue(a[0][0],0); assert.sameValue(a[65536][0],65536);
         let total=0; for (let i=65533;i<a.length;i++) total+=a[i][0];
         assert.sameValue(total,262138);"
    );
    assert!(pass(&source));
}
