use js_engine::{Engine, EngineError, ExecutionOutcome};
use js_syntax::ProgramKind;

fn pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn invalid_json_throws_catchable_syntax_error() {
    assert!(pass(
        r#"
for (const input of ["", "12 34", "[1,]", "{'x': 1}", "undefined"]) {
  let error;
  try { JSON.parse(input); } catch (caught) { error = caught; }
  assert.sameValue(error instanceof SyntaxError, true, input);
  assert.sameValue(Object.getPrototypeOf(error), SyntaxError.prototype, input);
}
"#,
    ));
}

#[test]
fn uncaught_json_syntax_error_retains_call_site() {
    let mut engine = Engine::default_interpreter();
    let outcome = engine.execute_named("json.js", "JSON.parse('{');", ProgramKind::Script);
    let ExecutionOutcome::Failed(EngineError::Exception(error)) = outcome else {
        panic!("invalid JSON must be a JavaScript exception");
    };
    assert_eq!(error.value.error_name().as_deref(), Some("SyntaxError"));
    assert_eq!(error.source.as_ref().unwrap().name, "json.js");
    assert!(error.to_string().contains("json.js:1:1"));
}

#[test]
fn json_parse_observes_string_hint_once() {
    assert!(pass(
        r#"
const log = [];
const result = JSON.parse({
  toString() { log.push("toString"); return '"ok"'; },
  valueOf() { log.push("valueOf"); return '"wrong"'; }
});
assert.sameValue(result, "ok");
assert.compareArray(log, ["toString"]);
"#,
    ));
}

#[test]
fn json_parse_propagates_tostring_abrupt_completion() {
    assert!(pass(
        r#"
const marker = {};
let thrown;
try { JSON.parse({ toString() { throw marker; } }); } catch (error) { thrown = error; }
assert.sameValue(thrown, marker);

const getterMarker = {};
thrown = undefined;
try {
  JSON.parse({
    get toString() { throw getterMarker; }
  });
} catch (error) { thrown = error; }
assert.sameValue(thrown, getterMarker);
"#,
    ));
}
