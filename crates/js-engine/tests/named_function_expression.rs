use js_engine::{Engine, ExecutionOutcome};

fn sync_pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

fn async_pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    engine.execute(source);
    engine.test262_done_called() && engine.test262_done_error().is_none()
}

#[test]
fn named_function_expression_has_inner_only_binding() {
    assert!(sync_pass(
        r#"
var outer = 'outside';
var fn = function inner() { return inner; };
assert.sameValue(fn(), fn);
assert.sameValue(typeof inner, 'undefined');
assert.sameValue(outer, 'outside');
"#,
    ));
}

#[test]
fn sloppy_assignment_to_function_name_is_ignored() {
    assert!(sync_pass(
        r#"
var fn = function inner() {
  inner = 1;
  (() => { inner = 2; })();
  eval('inner = 3');
  return inner;
};
assert.sameValue(fn(), fn);
"#,
    ));
}

#[test]
fn strict_assignment_to_function_name_throws() {
    assert!(sync_pass(
        r#"
var direct = function inner() { 'use strict'; inner = 1; };
var arrow = function inner() { 'use strict'; return () => { inner = 1; }; };
var evaluated = function inner() { 'use strict'; eval('inner = 1'); };
assert.throws(TypeError, direct);
assert.throws(TypeError, arrow());
assert.throws(TypeError, evaluated);
"#,
    ));
}

#[test]
fn parameters_and_body_vars_shadow_function_name_environment() {
    assert!(sync_pass(
        r#"
var parameter = function inner(inner = 3) { return inner; };
var bodyVar = function inner() { var inner = 4; return inner; };
assert.sameValue(parameter(), 3);
assert.sameValue(bodyVar(), 4);
"#,
    ));
}

#[test]
fn parameter_initializer_closure_sees_function_name() {
    assert!(sync_pass(
        r#"
var fn = function inner(callback = () => inner) { return callback(); };
assert.sameValue(fn(), fn);
"#,
    ));
}

#[test]
fn bound_call_keeps_original_function_name_identity() {
    assert!(sync_pass(
        r#"
var original = function inner() { return inner; };
var bound = original.bind(null);
assert.sameValue(bound(), original);
"#,
    ));
}

#[test]
fn named_generator_uses_inner_immutable_binding() {
    assert!(sync_pass(
        r#"
var sloppy = function* inner() { inner = 1; yield inner; };
assert.sameValue(sloppy().next().value, sloppy);
var strict = function* inner() { 'use strict'; inner = 1; };
assert.throws(TypeError, () => strict().next());
var parameter = function* inner(callback = () => inner) { yield callback(); };
assert.sameValue(parameter().next().value, parameter);
"#,
    ));
}

#[test]
fn named_async_functions_use_inner_immutable_binding() {
    assert!(async_pass(
        r#"
var asyncFn = async function inner() { inner = 1; return inner; };
var asyncGen = async function* inner() { inner = 1; yield inner; };
Promise.all([
  asyncFn().then(value => assert.sameValue(value, asyncFn)),
  asyncGen().next().then(result => assert.sameValue(result.value, asyncGen))
]).then(() => $DONE(), $DONE);
"#,
    ));
}

#[test]
fn generator_defaults_finish_nested_calls_before_suspending() {
    assert!(sync_pass(r#"
        function init() {
            var n = 0;
            for (var i = 0; i < 20; i++) n += i;
            return n;
        }
        var make = function* inner(x = init()) { yield x; };
        var result = [0].map(() => make().next().value);
        assert.sameValue(result[0], 190);
    "#));
}
