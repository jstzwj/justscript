use js_engine::{Engine, ExecutionOutcome};

fn sync_pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn long_chain_short_circuits_computed_keys_and_arguments() {
    assert!(sync_pass(
        "var calls = 0;\n\
         var value = null?.[calls++].m(calls++).x;\n\
         assert.sameValue(value, undefined);\n\
         assert.sameValue(calls, 0);"
    ));
}

#[test]
fn optional_calls_preserve_the_reference_receiver() {
    assert!(sync_pass(
        "var object = { value: 42, method() { return this.value; } };\n\
         assert.sameValue(object?.method(), 42);\n\
         assert.sameValue((object?.method)(), 42);\n\
         assert.sameValue(object.method?.(), 42);\n\
         assert.sameValue((object.method)?.(), 42);\n\
         assert.sameValue(object?.method?.(), 42);\n\
         assert.sameValue((object?.method)?.(), 42);"
    ));
}

#[test]
fn optional_eval_call_is_indirect() {
    assert!(sync_pass(
        "var marker = 'global';\n\
         function probe() { var marker = 'local'; return eval?.('marker'); }\n\
         assert.sameValue(probe(), 'global');"
    ));
}

#[test]
fn nullish_optional_call_skips_arguments() {
    assert!(sync_pass(
        "var calls = 0; var fn = null;\n\
         assert.sameValue(fn?.(calls++), undefined);\n\
         assert.sameValue(calls, 0);"
    ));
}

#[test]
fn non_optional_tail_after_call_still_throws() {
    assert!(sync_pass(
        "var object = { method() { return undefined; } };\n\
         assert.throws(TypeError, function() { object?.method().x; });"
    ));
}

#[test]
fn parenthesized_chain_boundary_evaluates_arguments_before_call_error() {
    assert!(sync_pass(
        "var calls = 0;\n\
         assert.throws(TypeError, function() { (null?.method)(calls++); });\n\
         assert.sameValue(calls, 1);"
    ));
}
