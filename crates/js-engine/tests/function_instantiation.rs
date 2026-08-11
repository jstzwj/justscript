use js_engine::{Engine, ExecutionOutcome};

fn pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn direct_function_declaration_is_initialized_before_body() {
    assert!(pass(
        "function outer() {\n\
           assert.sameValue(inner(), 7);\n\
           function inner() { return 7; }\n\
         }\n\
         outer();"
    ));
}

#[test]
fn last_duplicate_function_declaration_wins_before_var_initializer() {
    assert!(pass(
        "(function () {\n\
           assert.sameValue(f(), 2);\n\
           function f() { return 1; }\n\
           var f;\n\
           function f() { return 2; }\n\
           assert.sameValue(f(), 2);\n\
           f = 3;\n\
           assert.sameValue(f, 3);\n\
         }());"
    ));
}

#[test]
fn constructor_can_return_later_function_declaration() {
    assert!(pass(
        "function Factory(value) {\n\
           result.tag = value;\n\
           return result;\n\
           function result(x) { return x + 1; }\n\
         }\n\
         var result = new Factory('ok');\n\
         assert.sameValue(result.tag, 'ok');\n\
         assert.sameValue(result(1), 2);"
    ));
}

#[test]
fn hoisted_function_captures_body_lexical_cell() {
    assert!(pass(
        "function outer() {\n\
           function read() { return value; }\n\
           let value = 9;\n\
           return read;\n\
         }\n\
         assert.sameValue(outer()(), 9);"
    ));
}
