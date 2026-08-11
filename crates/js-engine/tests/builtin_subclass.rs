use js_engine::{Engine, ExecutionOutcome};

fn pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn array_subclass_uses_array_constructor_length_semantics() {
    assert!(pass(
        "class A extends Array {}\n\
         var holes = new A(7);\n\
         assert.sameValue(holes.length, 7);\n\
         assert.sameValue(Object.getOwnPropertyDescriptor(holes, '0'), undefined);\n\
         var values = new A(7, 'x');\n\
         assert.sameValue(values.length, 2);\n\
         assert.sameValue(values[0], 7);\n\
         assert.sameValue(values[1], 'x');\n\
         assert.sameValue(values instanceof A, true);\n\
         assert.sameValue(values instanceof Array, true);"
    ));
}

#[test]
fn shrinking_array_length_deletes_elements_and_preserves_descriptor() {
    assert!(pass(
        "class A extends Array {}\n\
         var a = new A('x', 'y');\n\
         a.length = 1;\n\
         assert.sameValue(a[1], undefined);\n\
         var d = Object.getOwnPropertyDescriptor(a, 'length');\n\
         assert.sameValue(d.value, 1);\n\
         assert.sameValue(d.writable, true);\n\
         assert.sameValue(d.enumerable, false);\n\
         assert.sameValue(d.configurable, false);\n\
         assert.throws(RangeError, function () { a.length = 1.5; });\n\
         a[4294967295] = 'ordinary';\n\
         a['01'] = 'ordinary';\n\
         assert.sameValue(a.length, 1);"
    ));
}

#[test]
fn number_subclass_inherits_brand_checked_formatters() {
    assert!(pass(
        "class N extends Number {}\n\
         var n = new N(42);\n\
         assert.sameValue(n.toFixed(2), '42.00');\n\
         assert.sameValue(n.toExponential(2), '4.20e+1');\n\
         assert.throws(TypeError, function () { N.prototype.toFixed.call({}); });"
    ));
}

#[test]
fn string_subclass_inherits_brand_checked_trim() {
    assert!(pass(
        "class S extends String {}\n\
         var s = new S(' test262 ');\n\
         assert.sameValue(s.trim(), 'test262');\n\
         assert.throws(TypeError, function () { S.prototype.trim.call({}); });"
    ));
}

#[test]
fn proxy_is_constructable_without_a_prototype_property() {
    assert!(pass(
        "assert.sameValue(typeof Proxy, 'function');\n\
         assert.sameValue(Object.getOwnPropertyDescriptor(Proxy, 'prototype'), undefined);\n\
         assert.throws(TypeError, function () { class P extends Proxy {} });\n\
         var target = {}; var p = new Proxy(target, {}); p.x = 1;\n\
         assert.sameValue(target.x, 1);"
    ));
}

#[test]
fn generator_function_constructor_and_subclass_create_generators() {
    assert!(pass(
        r#"
var GeneratorFunction = Object.getPrototypeOf(function*() {}).constructor;
assert.sameValue(GeneratorFunction.name, "GeneratorFunction");
assert.sameValue(GeneratorFunction.length, 1);
var direct = GeneratorFunction("a", "yield a; yield a * 2;");
var directIterator = direct(3);
assert.sameValue(directIterator.next().value, 3);
assert.sameValue(directIterator.next().value, 6);

class Derived extends GeneratorFunction {}
var derived = new Derived("a", "yield a + 1;");
assert.sameValue(Object.getPrototypeOf(derived), Derived.prototype);
assert.sameValue(derived(4).next().value, 5);
"#,
    ));
}
