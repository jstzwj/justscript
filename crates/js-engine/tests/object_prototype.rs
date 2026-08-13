use js_engine::{Engine, ExecutionOutcome};

fn pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn is_prototype_of_walks_function_and_instance_chains() {
    assert!(pass(
        "function Base() {}\n\
         function Factory() {}\n\
         Factory.prototype = Base;\n\
         var value = new Factory();\n\
         assert.sameValue(Base.isPrototypeOf(value), true);\n\
         assert.sameValue(Function.prototype.isPrototypeOf(Base), true);\n\
         assert.sameValue(Object.prototype.isPrototypeOf(value), true);\n\
         assert.sameValue(Base.isPrototypeOf(1), false);"
    ));
}

#[test]
fn is_prototype_of_rejects_nullish_receiver() {
    assert!(pass(
        "assert.throws(TypeError, function () {\n\
           Object.prototype.isPrototypeOf.call(null, {});\n\
         });"
    ));
}

#[test]
fn math_sin_supports_closure_numeric_workloads() {
    assert!(pass(
        "function derivative(f, dx) {\n\
           return function (x) { return (f(x + dx) - f(x)) / dx; };\n\
         }\n\
         var d = derivative(Math.sin, 0.0001);\n\
         assert.sameValue(Math.abs(d(0) - d(2 * Math.PI)) < 1 / 65536, true);"
    ));
}

#[test]
fn to_string_builtin_tag_comes_from_internal_slots_not_class() {
    assert!(pass(
        r#"
// ECMA-262 §20.1.3.6: builtinTag derives from internal slots ONLY. Math, the
// iterators, Promise, and the Map/Set family classify via their observable
// @@toStringTag data properties — nulling or deleting those falls back to
// "Object", never the VM class name.
var toString = Object.prototype.toString;
assert.sameValue(toString.call(Math), "[object Math]");
assert.sameValue(toString.call(JSON), "[object JSON]");

// Array iterator: the tag lives on %ArrayIteratorPrototype% as a data prop.
var arrIter = [][Symbol.iterator]();
var arrIterProto = Object.getPrototypeOf(arrIter);
assert.sameValue(toString.call(arrIter), "[object Array Iterator]");
Object.defineProperty(arrIterProto, Symbol.toStringTag, { configurable: true, value: null });
assert.sameValue(toString.call(arrIter), "[object Object]");
delete arrIterProto[Symbol.toStringTag];
assert.sameValue(toString.call(arrIter), "[object Iterator]");

// Map / Set: deleting %MapPrototype%[@@toStringTag] exposes the slot-free tag.
var map = new Map();
delete Map.prototype[Symbol.toStringTag];
assert.sameValue(toString.call(map), "[object Object]");

// Promise: same, tag is a data prop on %PromisePrototype%.
var promise = new Promise(function () {});
assert.sameValue(toString.call(promise), "[object Promise]");
delete Promise.prototype[Symbol.toStringTag];
assert.sameValue(toString.call(promise), "[object Object]");

// The slot-based tags survive a nulled prototype tag.
assert.sameValue(toString.call(new Date()), "[object Date]");
assert.sameValue(toString.call(new Error()), "[object Error]");
assert.sameValue(toString.call([]), "[object Array]");
assert.sameValue(toString.call(new Number(1)), "[object Number]");
assert.sameValue(toString.call(/x/), "[object RegExp]");

// BigInt: wrapper tag is a data prop on %BigIntPrototype%.
Object.defineProperty(BigInt.prototype, Symbol.toStringTag, { configurable: true, value: null });
assert.sameValue(toString.call(0n), "[object Object]");
"#,
    ));
}

#[test]
fn to_string_observable_tag_get_checks_primitive_and_wrapper() {
    assert!(pass(
        r#"
// The observable Get of @@toStringTag is evaluated even on primitive
// receivers (they box to their wrapper and walk the family prototype).
var toString = Object.prototype.toString;
Number.prototype[Symbol.toStringTag] = "test262";
assert.sameValue(toString.call(0), "[object test262]");
assert.sameValue(toString.call(new Number(1)), "[object test262]");
Boolean.prototype[Symbol.toStringTag] = "test262";
assert.sameValue(toString.call(true), "[object test262]");
String.prototype[Symbol.toStringTag] = "test262";
assert.sameValue(toString.call(""), "[object test262]");
Object.defineProperty(Symbol.prototype, Symbol.toStringTag, { value: "test262" });
assert.sameValue(toString.call(Symbol("x")), "[object test262]");
"#,
    ));
}

#[test]
fn to_string_proxy_of_function_reports_callable_tag() {
    assert!(pass(
        r#"
var toString = Object.prototype.toString;
var functionProxy = new Proxy(function () {}, {});
var functionProxyProxy = new Proxy(functionProxy, {});
assert.sameValue(toString.call(functionProxy), "[object Function]");
assert.sameValue(toString.call(functionProxyProxy), "[object Function]");
var generatorProxy = new Proxy(function* () {}, {});
assert.sameValue(toString.call(generatorProxy), "[object GeneratorFunction]");
// A non-array/non-callable proxy has no internal slots -> "Object".
assert.sameValue(toString.call(new Proxy(new Error(), {})), "[object Object]");
assert.sameValue(toString.call(new Proxy(new Date(), {})), "[object Object]");
assert.sameValue(toString.call(new Proxy([], {})), "[object Array]");
"#,
    ));
}
