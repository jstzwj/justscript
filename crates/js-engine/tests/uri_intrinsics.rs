use js_engine::{Engine, ExecutionOutcome};

fn pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn uri_intrinsics_encode_expected_character_sets() {
    assert!(pass(
        r#"
assert.sameValue(encodeURIComponent(";/?:@&=+$,#"), "%3B%2F%3F%3A%40%26%3D%2B%24%2C%23");
assert.sameValue(encodeURI(";/?:@&=+$,#"), ";/?:@&=+$,#");
assert.sameValue(encodeURIComponent("AZaz09-_.!~*'()"), "AZaz09-_.!~*'()");
assert.sameValue(encodeURIComponent(String.fromCharCode(0x00e9)), "%C3%A9");
assert.sameValue(encodeURIComponent(String.fromCharCode(0xd83d, 0xde00)), "%F0%9F%98%80");
"#,
    ));
}

#[test]
fn uri_intrinsics_decode_utf8_and_preserve_uri_reserved_escapes() {
    assert!(pass(
        r#"
assert.sameValue(decodeURIComponent("%C3%A9"), String.fromCharCode(0x00e9));
assert.sameValue(decodeURIComponent("%F0%9F%98%80"), String.fromCharCode(0xd83d, 0xde00));
assert.sameValue(decodeURIComponent("%3f%2F%23"), "?/#");
assert.sameValue(decodeURI("%3f%2F%23"), "%3f%2F%23");
assert.sameValue(decodeURI("%41%C3%A9"), "A" + String.fromCharCode(0x00e9));
"#,
    ));
}

#[test]
fn malformed_uri_sequences_throw_uri_error() {
    assert!(pass(
        r#"
for (const input of ["%", "%0", "%GG", "%80", "%C0%80", "%E0%80%80", "%ED%A0%80", "%F4%90%80%80", "%F0%9F%98"]) {
  assert.throws(URIError, () => decodeURIComponent(input), input);
}
for (const input of [String.fromCharCode(0xd800), String.fromCharCode(0xdc00)]) {
  assert.throws(URIError, () => encodeURIComponent(input));
}
"#,
    ));
}

#[test]
fn uri_errors_use_shared_prototype_defaults_without_own_properties() {
    assert!(pass(
        r#"
let error;
try { decodeURIComponent("%"); } catch (caught) { error = caught; }
assert.sameValue(Object.getPrototypeOf(error), URIError.prototype);
assert.sameValue(error.name, "URIError");
assert.sameValue(error.message, "");
assert.sameValue(Object.prototype.hasOwnProperty.call(error, "name"), false);
assert.sameValue(Object.prototype.hasOwnProperty.call(error, "message"), false);
const explicit = new URIError("message");
assert.sameValue(Object.prototype.hasOwnProperty.call(explicit, "name"), false);
assert.sameValue(Object.prototype.hasOwnProperty.call(explicit, "message"), true);
assert.sameValue(explicit.message, "message");
"#,
    ));
}

#[test]
fn uri_intrinsics_observe_tostring_once_and_propagate_abrupt_completion() {
    assert!(pass(
        r#"
for (const intrinsic of [decodeURI, decodeURIComponent, encodeURI, encodeURIComponent]) {
  let calls = 0;
  const value = { toString() { calls++; return "a"; } };
  assert.sameValue(intrinsic(value), "a");
  assert.sameValue(calls, 1);
  const marker = {};
  let thrown;
  try { intrinsic({ toString() { throw marker; } }); } catch (error) { thrown = error; }
  assert.sameValue(thrown, marker);
}
"#,
    ));
}

#[test]
fn uri_intrinsics_have_standard_function_metadata() {
    assert!(pass(
        r#"
for (const [name, intrinsic] of [
  ["decodeURI", decodeURI],
  ["decodeURIComponent", decodeURIComponent],
  ["encodeURI", encodeURI],
  ["encodeURIComponent", encodeURIComponent]
]) {
  assert.sameValue(intrinsic.name, name);
  assert.sameValue(intrinsic.length, 1);
  assert.sameValue(Object.prototype.hasOwnProperty.call(intrinsic, "prototype"), false);
  assert.throws(TypeError, () => new intrinsic("x"));
}
"#,
    ));
}
