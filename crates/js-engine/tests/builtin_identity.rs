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
