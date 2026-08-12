use js_engine::{Engine, ExecutionOutcome};

fn pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn circular_arrays_and_objects_throw_type_error() {
    assert!(pass(
        r#"
const directArray = [];
directArray.push(directArray);
assert.throws(TypeError, () => JSON.stringify(directArray));

const indirectArray = [];
indirectArray.push([[indirectArray]]);
assert.throws(TypeError, () => JSON.stringify(indirectArray));

const directObject = {};
directObject.self = directObject;
assert.throws(TypeError, () => JSON.stringify(directObject));

const indirectObject = { child: { get parent() { return indirectObject; } } };
assert.throws(TypeError, () => JSON.stringify(indirectObject));
"#,
    ));
}

#[test]
fn repeated_sibling_reference_is_not_a_cycle() {
    assert!(pass(
        r#"
const child = { value: 1 };
assert.sameValue(JSON.stringify([child, child]), '[{"value":1},{"value":1}]');
assert.sameValue(JSON.stringify({ first: child, second: child }), '{"first":{"value":1},"second":{"value":1}}');
"#,
    ));
}

#[test]
fn stringify_invokes_getters_and_propagates_abrupt_completion() {
    assert!(pass(
        r#"
let calls = 0;
assert.sameValue(JSON.stringify({ get value() { calls++; return 3; } }), '{"value":3}');
assert.sameValue(calls, 1);

const marker = {};
let thrown;
try { JSON.stringify({ get value() { throw marker; } }); } catch (error) { thrown = error; }
assert.sameValue(thrown, marker);
"#,
    ));
}

#[test]
fn array_replacer_controls_recursive_property_order_and_removes_duplicates() {
    assert!(pass(
        r#"
const replacer = ['c', new String('b'), 1, 'a', 'c', {}, Symbol('ignored')];
const value = { a: { b: 2, c: 3, 1: 4 }, b: 1, c: 3, 1: 4, ignored: 5 };
assert.sameValue(
  JSON.stringify(value, replacer),
  '{"c":3,"b":1,"1":4,"a":{"c":3,"b":2,"1":4}}'
);
"#,
    ));
}
