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
fn eval_regexp_source_preserves_lone_utf16_surrogates() {
    assert!(pass(
        "for (var code of [0xd800, 0xdbff, 0xdc00, 0xdfff]) {\n\
           var unit = String.fromCharCode(code);\n\
           var pattern = eval('/' + unit + '/');\n\
           assert.sameValue(pattern.source, unit);\n\
           assert.sameValue(pattern.source.charCodeAt(0), code);\n\
           assert.sameValue(new RegExp(pattern).source, unit);\n\
           assert.sameValue(new RegExp(unit).source, unit);\n\
         }"
    ));
}

#[test]
fn regexp_exec_and_test_share_stateful_last_index_semantics() {
    assert!(pass(
        "var global = /a/g;\n\
         var first = global.exec('ba');\n\
         assert.sameValue(first.index, 1);\n\
         assert.sameValue(global.lastIndex, 2);\n\
         assert.sameValue(global.test('ba'), false);\n\
         assert.sameValue(global.lastIndex, 0);\n\
         var sticky = /a/y;\n\
         sticky.lastIndex = 1;\n\
         assert.sameValue(sticky.test('ba'), true);\n\
         assert.sameValue(sticky.lastIndex, 2);\n\
         sticky.lastIndex = 0;\n\
         assert.sameValue(sticky.test('ba'), false);\n\
         assert.sameValue(sticky.lastIndex, 0);\n\
         var unicodeIndex = /a/g;\n\
         var unicodeMatch = unicodeIndex.exec(String.fromCharCode(0xd83d, 0xde00) + 'a');\n\
         assert.sameValue(unicodeMatch.index, 2);\n\
         assert.sameValue(unicodeIndex.lastIndex, 3);\n\
         var fixed = /a/g;\n\
         Object.defineProperty(fixed, 'lastIndex', { writable: false });\n\
         assert.throws(TypeError, function () { fixed.exec('a'); });"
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

#[test]
fn named_capture_results_share_one_participating_group_model() {
    assert!(pass(
        r#"var first = /(?<x>a)|(?<x>b)/d.exec('b');
           assert.sameValue(Object.getPrototypeOf(first.groups), null);
           assert.sameValue(first.groups.x, 'b');
           assert.sameValue(first.indices.groups.x, first.indices[2]);
           assert.compareArray(first.indices[0], [0, 1]);
           var repeated = /(?:(?:(?<x>a)|(?<x>b))\k<x>){2}/.exec('aabb');
           assert.sameValue(repeated[1], undefined);
           assert.sameValue(repeated[2], 'b');
           assert.sameValue(repeated.groups.x, 'b');
           assert.sameValue('abxab'.replaceAll(/(?<x>a)|(?<x>b)/g, '[$<x>]'), '[a][b]x[a][b]');
           assert.compareArray('xab'.split(/(?<x>a)|(?<x>b)/), ['x', 'a', undefined, '', undefined, 'b', '']);"#,
    ));
}

#[test]
fn replacement_without_named_captures_preserves_dollar_angle_text() {
    assert!(pass(
        r#"var re = /(.)(.)|(x)/;
           assert.sameValue('abcd'.replace(re, '$<name>'), '$<name>cd');
           assert.sameValue('abcd'.replace(re, '$<42$1>'), '$<42a>cd');"#,
    ));
}

#[test]
fn new_expression_accepts_regexp_literal_as_callee_then_throws_at_runtime() {
    assert!(pass(
        "var threw = false;
         try { new /z/(); } catch (error) { threw = error instanceof TypeError; }
         assert.sameValue(threw, true);"
    ));
}

#[test]
fn lookbehind_matches_in_reverse_direction_and_preserves_capture_coordinates() {
    assert!(pass(
        "var fixed = 'abcdef'.match(/(?<=(?<a>\\w){3})f/u);
         assert.sameValue(fixed.groups.a, 'c');
         var greedy = 'abcdef'.match(/(?<=(?<a>\\w)+)f/u);
         assert.sameValue(greedy.groups.a, 'a');"
    ));
}
