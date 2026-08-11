use js_engine::{Engine, ExecutionOutcome};

fn pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn literals_and_constructor_share_regexp_prototype() {
    assert!(pass(
        "var literal = /a/gi;\n\
         assert.sameValue(literal instanceof RegExp, true);\n\
         assert.sameValue(literal.constructor, RegExp);\n\
         assert.sameValue(Object.getPrototypeOf(literal), RegExp.prototype);\n\
         assert.sameValue(literal.test('A'), true);\n\
         assert.sameValue(literal.exec('cat')[0], 'a');"
    ));
}

#[test]
fn regexp_call_reuses_but_construct_clones_regexp_argument() {
    assert!(pass(
        "var original = /x/g;\n\
         assert.sameValue(RegExp(original), original);\n\
         var copy = new RegExp(original);\n\
         assert.notSameValue(copy, original);\n\
         assert.sameValue(copy.source, 'x');\n\
         assert.sameValue(copy.flags, 'g');\n\
         assert.throws(SyntaxError, function () { RegExp('', 'gg'); });"
    ));
}

#[test]
fn regexp_constructor_is_subclassable() {
    assert!(pass(
        "class R extends RegExp {}\n\
         var value = new R('a', 'i');\n\
         assert.sameValue(value instanceof R, true);\n\
         assert.sameValue(value instanceof RegExp, true);\n\
         assert.sameValue(value.test('A'), true);"
    ));
}

#[test]
fn regexp_intrinsic_and_math_exp_have_function_type() {
    assert!(pass(
        "assert.sameValue(typeof RegExp, 'function');\n\
         assert.sameValue(typeof Math.exp, 'function');\n\
         assert.sameValue(Math.exp(0), 1);"
    ));
}
