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

#[test]
fn regexp_literals_preserve_nul_and_decode_unicode_escapes() {
    assert!(pass(
        "var nul = String.fromCharCode(0);\n\
         assert.sameValue(/\0/.source, nul);\n\
         assert.sameValue(/\\0/u.test(nul), true);\n\
         assert.sameValue(/\\u{3f}/u.test('?'), true);\n\
         assert.sameValue(/^[\\ud834\\udf06]$/u.test('\\ud834\\udf06'), true);"
    ));
}

#[test]
fn unicode_case_folding_and_forward_named_backreferences_work() {
    assert!(pass(
        "assert.sameValue(/\\u212a/i.test('k'), false);\n\
         assert.sameValue(/\\u212a/iu.test('k'), true);\n\
         assert.sameValue(/\\k<a>(?<a>x)/.test('x'), true);"
    ));
}

#[test]
fn regexp_to_string_is_installed_and_observes_get_order() {
    assert!(pass(
        "assert.sameValue((/a/gi).toString(), '/a/gi');
         assert.sameValue(eval('{}/1/g;').toString(), '/1/g');
         assert.sameValue(RegExp.prototype.toString(), '/(?:)/');
         var log = [];
         var receiver = {
           get source() { log.push('source'); return 'x'; },
           get flags() { log.push('flags'); return 'm'; }
         };
         assert.sameValue(RegExp.prototype.toString.call(receiver), '/x/m');
         assert.compareArray(log, ['source', 'flags']);
         assert.throws(TypeError, function() {
           RegExp.prototype.toString.call(1);
         });"
    ));
}
