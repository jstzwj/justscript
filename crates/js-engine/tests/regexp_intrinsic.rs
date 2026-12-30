use js_engine::{Engine, ExecutionOutcome, MemoryModuleLoader};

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
fn regexp_constructor_observes_is_regexp_and_constructor_protocol() {
    assert!(pass(
        r#"
var like = { source: 'source text', flags: 'i', constructor: RegExp };
like[Symbol.match] = true;
assert.sameValue(RegExp(like), like);
var constructed = new RegExp(like);
assert.sameValue(constructed.source, 'source text');
assert.sameValue(constructed.flags, 'i');

like[Symbol.match] = false;
assert.notSameValue(RegExp(like), like);

var original = /x/g;
original.constructor = null;
assert.notSameValue(RegExp(original), original);

var order = [];
var observed = {
  get constructor() { order.push('constructor'); throw 17; },
  get source() { order.push('source'); return 'x'; },
  get flags() { order.push('flags'); return 'i'; }
};
observed[Symbol.match] = true;
try { RegExp(observed); } catch (error) { assert.sameValue(error, 17); }
assert.compareArray(order, ['constructor']);

order = [];
var override = {
  get source() { order.push('source'); return 'x'; },
  get flags() { order.push('flags'); throw 18; }
};
override[Symbol.match] = true;
var result = new RegExp(override, 'g');
assert.sameValue(result.source, 'x');
assert.sameValue(result.flags, 'g');
assert.compareArray(order, ['source']);

var other = $262.createRealm().global;
var C = new other.Function();
C.prototype = null;
var crossRealm = Reflect.construct(RegExp, [], C);
assert.sameValue(Object.getPrototypeOf(crossRealm), other.RegExp.prototype);
"#,
    ));
}

#[test]
fn regexp_constructor_rejects_reversed_ranges_and_quantifiers() {
    assert!(pass(
        r#"
for (const pattern of [
  '[z-a]', '[b-ac-e]', '[\\db-G]', '[b-G\\d]', '0{2,1}',
  'a**', 'a***', 'a++', 'a+++', 'a???', 'a????',
  '*a', '**a', '+a', '++a', '?a', '??a',
  'x{1}{1,}', 'x{1,2}{1}', 'x{1,}{1}', 'x{0,1}{1,}'
]) {
  assert.throws(SyntaxError, function () { new RegExp(pattern); }, pattern);
  try {
    new RegExp(pattern);
  } catch (error) {
    assert.sameValue(error instanceof SyntaxError, true, pattern);
  }
}
assert.sameValue(new SyntaxError('control') instanceof SyntaxError, true);
new RegExp('[\\d-a]');
new RegExp('[a-\\d]');
assert.throws(SyntaxError, function () { new RegExp('[\\d-a]', 'u'); });
"#,
    ));
}

#[test]
fn regexp_escape_preserves_utf16_and_encodes_each_character_class() {
    let source = r#"
assert.sameValue(RegExp.escape('foo'), '\\x66oo');
assert.sameValue(RegExp.escape('1+1'), '\\x31\\+1');
assert.sameValue(RegExp.escape('/[]{}(),-=<>#&!%:;@~\'`"'),
  '\\/\\[\\]\\{\\}\\(\\)\\x2c\\x2d\\x3d\\x3c\\x3e\\x23\\x26\\x21\\x25\\x3a\\x3b\\x40\\x7e\\x27\\x60\\x22');
assert.sameValue(RegExp.escape('\t\n\v\f\r \u2028\u2029'),
  '\\t\\n\\v\\f\\r\\x20\\u2028\\u2029');
assert.sameValue(RegExp.escape('\ud800😀\udfff'), '\\ud800😀\\udfff');
assert.throws(TypeError, function () { RegExp.escape(1); });
assert.sameValue(RegExp.escape.length, 1);
assert.sameValue(RegExp.escape.name, 'escape');
assert.sameValue(Object.prototype.hasOwnProperty.call(RegExp.escape, 'prototype'), false);
assert.sameValue(Object.getOwnPropertyDescriptor(RegExp, 'escape').enumerable, false);
const other = $262.createRealm().global;
assert.sameValue(other.RegExp.escape.call(null, 'a'), '\\x61');
"#;
    assert!(pass(source));

    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    let outcome =
        engine.execute_script_with_loader("regexp-escape.js", source, &MemoryModuleLoader::new());
    assert!(
        matches!(outcome, ExecutionOutcome::Completed(_)),
        "{outcome:?}"
    );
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
         assert.sameValue(RegExp.length, 2);\n\
         var species = Object.getOwnPropertyDescriptor(RegExp, Symbol.species);\n\
         var receiver = {};\n\
         assert.sameValue(species.get.call(receiver), receiver);\n\
         assert.sameValue(species.set, undefined);\n\
         assert.sameValue(species.enumerable, false);\n\
         assert.sameValue(species.configurable, true);\n\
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

#[test]
fn changing_legacy_input_keeps_matched_subject_and_captures_alive() {
    for mode in [js_engine::ExecutionMode::Interpret, js_engine::ExecutionMode::Jit] {
        if mode == js_engine::ExecutionMode::Jit && !cfg!(feature = "jit") {
            continue;
        }
        let mut engine = Engine::new(js_engine::EngineConfig {
            mode,
            jit_threshold: 1,
            ..Default::default()
        });
        engine.install_test262_harness();
        engine.run(r#"
            function match(s) { return /(A)(B)?/.test(s) }
            for(let i=0;i<32;i++) match("AB");
            assert.sameValue(match(["left", "\uD800", "A", "right"].join("")), true);
            RegExp.input = "x";
        "#).unwrap();
        engine.collect_garbage();
        engine.run(r#"
            assert.sameValue(RegExp.input, "x");
            assert.sameValue(RegExp.leftContext, "left\uD800");
            assert.sameValue(RegExp.rightContext, "right");
            assert.sameValue(RegExp.lastMatch, "A");
            assert.sameValue(RegExp.lastParen, "");
            assert.sameValue(RegExp.$1, "A");
            assert.sameValue(RegExp.$2, "");
        "#).unwrap();
    }
}

#[test]
fn regexp_last_index_coercion_and_abrupt_updates_preserve_match_record() {
    assert!(pass(r#"
        var r = /b/g, calls=0;
        r.lastIndex = {valueOf(){ calls++; return 1 }};
        assert.sameValue(r.exec("bbc").index, 1);
        assert.sameValue(r.lastIndex, 2);
        assert.sameValue(calls, 1);
        var other = /(z)/g;
        Object.freeze(other);
        assert.throws(TypeError, () => other.test("z"));
        assert.throws(TypeError, () => other.exec("x"));
        assert.sameValue(RegExp.lastMatch, "b");
        assert.sameValue(RegExp.input, "bbc");
        var single = /b/;
        single.lastIndex = {valueOf(){ throw 42 }};
        var caught = false;
        try { single.test("b") } catch(e) { caught = e === 42 }
        assert.sameValue(caught, true);
    "#));
}

#[test]
fn split_preserves_captures_limit_and_exposed_species_last_index() {
    assert!(pass(r#"
        let retained;
        function split(re, s, n){
            re.constructor = { [Symbol.species]: function(r, f) {
                return retained = new RegExp(r, f)
            }};
            return s.split(re, n)
        }
        let a=split(/(,)|(\|)/,"a,b|cd");
        assert.sameValue(a.join(':'), 'a:,::b::|:cd');
        assert.sameValue(a[2], undefined);
        assert.sameValue(a[4], undefined);
        assert.sameValue(retained.lastIndex, 0);
        assert.sameValue(split(/(,)|(\|)/,"a,b|cd",2).join(':'), 'a:,');
        assert.sameValue(retained.lastIndex, 2);
        assert.sameValue(split(/(?:)/u,"A😀B").join(':'), 'A:😀:B');
        assert.sameValue(retained.lastIndex, 3);
        assert.sameValue(split(/$/,"x").length, 1);
        assert.sameValue(retained.lastIndex, 0);
        assert.sameValue(split(/x/,"x").join(':'), ':');
        assert.sameValue(retained.lastIndex, 1);
    "#));
}

#[test]
fn split_invokes_species_exec_on_every_observable_attempt() {
    assert!(pass(r#"
        let accesses=0, calls=0, re=/,/;
        re.constructor={[Symbol.species]:function(r,flags){
            let made = new RegExp(r,flags);
            Object.defineProperty(made,'exec',{get(){
                accesses++;
                return function(s){calls++; return RegExp.prototype.exec.call(this,s)}
            }});
            return made;
        }};
        assert.sameValue("a,b".split(re).join(':'), 'a:b');
        assert.sameValue(accesses, 3);
        assert.sameValue(calls, 3);
        re.constructor={[Symbol.species]:function(r,flags){
            return Object.freeze(new RegExp(r,flags))
        }};
        assert.throws(TypeError, () => "abc".split(re));
    "#));
}

#[test]
fn string_replacement_keeps_utf16_substitutions_and_final_match() {
    assert!(pass(r#"
        let re=/(?<first>a)(b)?/g;
        let value="a ab".replace(re, "[$$:$&:$1:$2:$<first>]");
        assert.sameValue(value,"[$:a:a::a] [$:ab:a:b:a]");
        assert.sameValue(re.lastIndex,0);
        assert.sameValue(RegExp.lastMatch, "ab");
        assert.sameValue(RegExp.$2,"b");
        assert.sameValue("😀".replace(/(?:)/gu, "-"), "-😀-");
        assert.sameValue("\udc00x".replace(/x/,"\ud800"), "\udc00\ud800");
        assert.sameValue("abc".replace(/b/,"$`$&$'"), "aabcc");
        let sticky=/x/y;
        sticky.lastIndex=1;
        assert.sameValue("xx".replace(sticky,"y"),"xy");
        assert.sameValue(sticky.lastIndex,2);
    "#));
}

#[test]
fn regexp_flags_and_exec_are_checked_after_replace_setup() {
    assert!(pass(r#"
        let order="", re=/a/g;
        Object.defineProperty(re, "global", { get(){
            order+="g";
            Object.defineProperty(this,"exec",{get(){order+="e";return RegExp.prototype.exec}});
            return true;
        }});
        assert.sameValue("a.a".replace(re,{toString(){order+="s";return "x"}}), "x.x");
        assert.sameValue(order, "sgeee");
        let log="";
        Object.defineProperty(RegExp.prototype, "ignoreCase", {
            get(){log+="i"; return true}, configurable:true
        });
        assert.sameValue(/x/g.flags, "gi");
        assert.sameValue(log,"i");
        let r=/a/g, seen="";
        assert.sameValue("aa".replace(r, function(x,i){ seen+=r.lastIndex; return i }), "01");
        assert.sameValue(seen,"00");
    "#));
}
