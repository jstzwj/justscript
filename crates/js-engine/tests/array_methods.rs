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
