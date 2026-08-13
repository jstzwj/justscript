use js_engine::{Engine, ExecutionOutcome};

fn pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn async_function_ctor_is_subclass_of_function() {
    assert!(pass(
        r#"
// ECMA-262 §26.4: %AsyncFunction% is a subclassable constructor whose
// [[Prototype]] is %Function% (NOT %FunctionPrototype%). Its .prototype's
// [[Prototype]] is %FunctionPrototype%. This mirrors AsyncFunction-is-subclass.
async function foo() {}
var AsyncFunction = foo.constructor;
assert.sameValue(Object.getPrototypeOf(AsyncFunction), Function);
assert.sameValue(Object.getPrototypeOf(AsyncFunction.prototype), Function.prototype);
assert(foo instanceof Function);
"#,
    ));
}

#[test]
fn generator_family_ctors_are_subclasses_of_function() {
    assert!(pass(
        r#"
// %GeneratorFunction% and %AsyncGeneratorFunction% are likewise subclasses of
// %Function% — Object.getPrototypeOf(ctor) === Function, not Function.prototype.
function* gen() {}
var GeneratorFunction = gen.constructor;
assert.sameValue(Object.getPrototypeOf(GeneratorFunction), Function);
assert.sameValue(Object.getPrototypeOf(GeneratorFunction.prototype), Function.prototype);

async function* agen() {}
var AsyncGeneratorFunction = agen.constructor;
assert.sameValue(Object.getPrototypeOf(AsyncGeneratorFunction), Function);
assert.sameValue(Object.getPrototypeOf(AsyncGeneratorFunction.prototype), Function.prototype);
"#,
    ));
}

#[test]
fn async_function_ctor_proto_from_ctor_realm() {
    assert!(pass(
        r#"
// ECMA-262 CreateDynamicFunction step 18: GetPrototypeFromConstructor(newTarget,
// %AsyncFunction.prototype%). When newTarget.prototype is not an Object, the
// fallback is %AsyncFunction.prototype% of the realm of newTarget (cross-realm).
var AsyncFunction = Object.getPrototypeOf(async function() {}).constructor;
var other = $262.createRealm().global;
var OtherAsyncFunction = Object.getPrototypeOf(other.eval("(0, async function() {})")).constructor;
var newTarget = new other.Function();
for (var value of [undefined, null, true, "", Symbol(), 1]) {
    newTarget.prototype = value;
    var fn = Reflect.construct(AsyncFunction, [], newTarget);
    assert.sameValue(Object.getPrototypeOf(fn), OtherAsyncFunction.prototype);
}
// When newTarget.prototype IS an object, that object is used.
newTarget.prototype = {};
var fn = Reflect.construct(AsyncFunction, [], newTarget);
assert.sameValue(Object.getPrototypeOf(fn), newTarget.prototype);
"#,
    ));
}

#[test]
fn async_function_proto_has_own_tostring_tag() {
    assert!(pass(
        r#"
// %AsyncFunctionPrototype% is an ordinary object (proto %FunctionPrototype%)
// with a non-enumerable, configurable @@toStringTag data property.
var AsyncFunction = Object.getPrototypeOf(async function() {}).constructor;
assert.sameValue(Object.getPrototypeOf(AsyncFunction.prototype), Function.prototype);
var desc = Object.getOwnPropertyDescriptor(AsyncFunction.prototype, Symbol.toStringTag);
assert.sameValue(desc.value, "AsyncFunction");
assert.sameValue(desc.writable, false);
assert.sameValue(desc.enumerable, false);
assert.sameValue(desc.configurable, true);
assert.sameValue(Object.prototype.toString.call(async function() {}), "[object AsyncFunction]");
"#,
    ));
}
