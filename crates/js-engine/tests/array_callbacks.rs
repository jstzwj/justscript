use js_engine::{Engine, ExecutionOutcome};

fn pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn callback_array_methods_forward_explicit_this_arg_in_strict_code() {
    assert!(pass(
        "'use strict';\n\
         var receiver = { calls: 0 };\n\
         function callback(value) {\n\
           assert.sameValue(this, receiver);\n\
           this.calls++;\n\
           return value > 0;\n\
         }\n\
         [1].forEach(callback, receiver);\n\
         [1].map(callback, receiver);\n\
         [1].filter(callback, receiver);\n\
         [1].find(callback, receiver);\n\
         [1].some(callback, receiver);\n\
         [1].every(callback, receiver);\n\
         assert.sameValue(receiver.calls, 6);"
    ));
}
