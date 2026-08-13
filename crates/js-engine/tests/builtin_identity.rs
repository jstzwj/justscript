use js_engine::{Engine, ExecutionOutcome};

fn pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn native_static_methods_are_stable_real_properties() {
    assert!(pass(
        r#"
for (const [constructor, name] of [
  [Array, "isArray"],
  [Number, "isInteger"],
  [String, "fromCharCode"],
  [Symbol, "for"],
  [Promise, "resolve"]
]) {
  const first = constructor[name];
  assert.sameValue(first, constructor[name]);
  const descriptor = Object.getOwnPropertyDescriptor(constructor, name);
  assert.sameValue(descriptor.value, first);
  assert.sameValue(descriptor.writable, true);
  assert.sameValue(descriptor.enumerable, false);
  assert.sameValue(descriptor.configurable, true);
}
"#,
    ));
}

#[test]
fn native_static_methods_can_be_overridden_and_deleted() {
    assert!(pass(
        r#"
const original = String.fromCharCode;
const replacement = function () { return "replacement"; };
String.fromCharCode = replacement;
assert.sameValue(String.fromCharCode, replacement);
assert.sameValue(String.fromCharCode(65), "replacement");
assert.sameValue(delete String.fromCharCode, true);
assert.sameValue(String.fromCharCode, undefined);
Object.defineProperty(String, "fromCharCode", {
  value: original, writable: true, enumerable: false, configurable: true
});
assert.sameValue(String.fromCharCode(65), "A");
"#,
    ));
}

#[test]
fn native_static_method_identity_is_realm_local() {
    assert!(pass(
        r#"
const other = $262.createRealm().global;
assert.notSameValue(String.fromCharCode, other.String.fromCharCode);
assert.notSameValue(Number.isInteger, other.Number.isInteger);
assert.notSameValue(Promise.resolve, other.Promise.resolve);
assert.sameValue(other.String.fromCharCode, other.String.fromCharCode);
"#,
    ));
}

#[test]
fn intrinsic_methods_and_constructor_prototypes_have_spec_attributes() {
    assert!(pass(
        r#"
for (const [owner, name] of [
  [Object, "getPrototypeOf"],
  [Math, "atan2"],
  [JSON, "stringify"],
  [Reflect, "defineProperty"]
]) {
  const descriptor = Object.getOwnPropertyDescriptor(owner, name);
  assert.sameValue(descriptor.value, owner[name]);
  assert.sameValue(descriptor.writable, true);
  assert.sameValue(descriptor.enumerable, false);
  assert.sameValue(descriptor.configurable, true);
}

const prototype = Object.getOwnPropertyDescriptor(Object, "prototype");
assert.sameValue(prototype.value, Object.prototype);
assert.sameValue(prototype.writable, false);
assert.sameValue(prototype.enumerable, false);
assert.sameValue(prototype.configurable, false);

assert.sameValue(Object.getOwnPropertyDescriptor.length, 2);
assert.sameValue(Object.defineProperty.length, 3);
assert.sameValue(Object.defineProperties.length, 2);
"#,
    ));
}

#[test]
fn native_constructor_prototypes_are_read_only_properties() {
    assert!(pass(
        r#"
for (const constructor of [
  Array, String, Boolean, Number, Date, Error, EvalError, RangeError,
  ReferenceError, SyntaxError, TypeError, URIError
]) {
  const descriptor = Object.getOwnPropertyDescriptor(constructor, "prototype");
  assert.sameValue(descriptor.writable, false);
  assert.sameValue(descriptor.enumerable, false);
  assert.sameValue(descriptor.configurable, false);
}
"#,
    ));
}

#[test]
fn intrinsic_namespaces_inherit_object_prototype_semantics() {
    assert!(pass(
        r#"
for (const namespace of [Math, JSON, Reflect, console]) {
  assert.sameValue(Object.getPrototypeOf(namespace), Object.prototype);
}

Object.prototype.value = 17;
Object.defineProperty({}, "x", Math);
const target = {};
Object.defineProperty(target, "x", JSON);
assert.sameValue(target.x, 17);

Object.defineProperty(Object.prototype, "locked", {
  value: 1, writable: false, configurable: true
});
JSON.locked = 2;
assert.sameValue(Object.prototype.hasOwnProperty.call(JSON, "locked"), false);
assert.sameValue(JSON.locked, 1);
"#,
    ));
}

#[test]
fn bound_functions_enumerate_inherited_function_properties() {
    assert!(pass(
        r#"
Object.defineProperty(Function.prototype, "visible", {
  value: 1, enumerable: true, configurable: true
});
const bound = function () {}.bind(null);
let found = false;
for (const key in bound) {
  if (key === "visible") found = true;
}
assert.sameValue(found, true);
assert.sameValue(Object.prototype.hasOwnProperty.call(bound, "visible"), false);
"#,
    ));
}
