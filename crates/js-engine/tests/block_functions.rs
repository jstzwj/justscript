use js_engine::{Engine, ExecutionOutcome};

fn sync_pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn strict_block_function_is_initialized_at_scope_entry() {
    assert!(sync_pass(
        "'use strict';\n\
         {\n\
           assert.sameValue(value(), 42);\n\
           function value() { return 42; }\n\
         }\n\
         assert.throws(ReferenceError, function() { value; });"
    ));
}

#[test]
fn strict_block_function_does_not_leak_from_function_body() {
    assert!(sync_pass(
        "function probe() {\n\
           'use strict';\n\
           { function hidden() {} }\n\
           assert.throws(ReferenceError, function() { hidden; });\n\
         }\n\
         probe();"
    ));
}

#[test]
fn async_and_generator_block_declarations_are_lexical_in_sloppy_code() {
    assert!(sync_pass(
        "{\n\
           assert.sameValue(typeof af, 'function');\n\
           assert.sameValue(typeof gf, 'function');\n\
           async function af() {}\n\
           function* gf() {}\n\
         }\n\
         assert.throws(ReferenceError, function() { af; });\n\
         assert.throws(ReferenceError, function() { gf; });"
    ));
}

#[test]
fn switch_caseblock_instantiates_functions_before_case_tests() {
    assert!(sync_pass(
        "'use strict';\n\
         var selected = false;\n\
         switch (0) {\n\
           case typeof fn === 'function' ? 0 : 1:\n\
             selected = true;\n\
             function fn() {}\n\
         }\n\
         assert.sameValue(selected, true);\n\
         assert.throws(ReferenceError, function() { fn; });"
    ));
}

#[test]
fn sloppy_annex_b_ordinary_function_keeps_outer_var_binding() {
    assert!(sync_pass(
        "function probe() {\n\
           { function visible() { return 7; } }\n\
           return visible();\n\
         }\n\
         assert.sameValue(probe(), 7);"
    ));
}
