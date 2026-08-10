use js_engine::{Engine, ExecutionOutcome};

fn sync_pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn non_simple_parameters_observe_self_and_later_tdz() {
    assert!(sync_pass(
        r#"
function self(x = x) {}
function later(x = y, y) {}
assert.throws(ReferenceError, function() { self(); });
assert.throws(ReferenceError, function() { later(); });
"#,
    ));
}

#[test]
fn expected_argument_count_stops_at_default_or_rest() {
    assert!(sync_pass(
        r#"
function ordinary(a, b = 1, c) {}
var object = { method(a, b = 1, c) {} };
class Class { method(a, b = 1, c) {} constructor(a, ...rest) {} }
assert.sameValue(ordinary.length, 1);
assert.sameValue(object.method.length, 1);
assert.sameValue(Class.prototype.method.length, 1);
assert.sameValue(Class.length, 1);
"#,
    ));
}

#[test]
fn parameter_closure_cannot_see_body_var_environment() {
    assert!(sync_pass(
        r#"
var x = 'outer', parameterProbe, bodyProbe;
function f(_ = parameterProbe = function() { return x; }) {
  var x = 'body';
  bodyProbe = function() { return x; };
}
f();
assert.sameValue(parameterProbe(), 'outer');
assert.sameValue(bodyProbe(), 'body');
"#,
    ));
}

#[test]
fn body_var_shadowing_parameter_starts_with_parameter_value() {
    assert!(sync_pass(
        r#"
function f(x = 7) { var x; return x; }
assert.sameValue(f(), 7);
assert.sameValue(f(9), 9);
"#,
    ));
}

#[test]
fn generator_parameter_prologue_runs_before_first_resume() {
    assert!(sync_pass(
        r#"
var body = 0;
function* later(x = y, y) { body += 1; }
assert.throws(ReferenceError, function() { later(); });
assert.sameValue(body, 0);
"#,
    ));
}
