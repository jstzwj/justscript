use js_engine::{Engine, ExecutionOutcome};

fn sync_pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn functions_use_the_real_function_prototype() {
    assert!(sync_pass(
        r#"
function ordinary() {}
class C { method() {} }
assert.sameValue(typeof Function, 'function');
assert.sameValue(Function.prototype(), undefined);
assert.sameValue(Object.getPrototypeOf(ordinary), Function.prototype);
assert.sameValue(Object.getPrototypeOf(C), Function.prototype);
assert.sameValue(Object.getPrototypeOf(C.prototype.method), Function.prototype);
assert.sameValue('prototype' in Function.prototype, false);
"#,
    ));
}

#[test]
fn methods_are_callable_but_have_no_construct_or_prototype() {
    assert!(sync_pass(
        r#"
class C { method() {} static staticMethod() {} }
for (var fn of [C.prototype.method, C.staticMethod]) {
  assert.sameValue('prototype' in fn, false);
  assert.throws(TypeError, () => new fn());
}
"#,
    ));
}

#[test]
fn class_element_descriptors_match_method_definition() {
    assert!(sync_pass(
        r#"
class C {
  method() {}
  get value() { return 1; }
  set value(v) {}
}
var method = Object.getOwnPropertyDescriptor(C.prototype, 'method');
assert.sameValue(method.writable, true);
assert.sameValue(method.enumerable, false);
assert.sameValue(method.configurable, true);
var accessor = Object.getOwnPropertyDescriptor(C.prototype, 'value');
assert.sameValue(accessor.enumerable, false);
assert.sameValue(accessor.configurable, true);
var literal = Object.getOwnPropertyDescriptor({ get value() {} }, 'value');
assert.sameValue(literal.enumerable, true);
assert.sameValue(literal.configurable, true);
"#,
    ));
}

#[test]
fn class_prototype_property_is_non_writable() {
    assert!(sync_pass(
        r#"
class C {}
var descriptor = Object.getOwnPropertyDescriptor(C, 'prototype');
assert.sameValue(descriptor.writable, false);
assert.sameValue(descriptor.enumerable, false);
assert.sameValue(descriptor.configurable, false);
"#,
    ));
}

#[test]
fn anonymous_class_variable_initializers_receive_the_binding_name() {
    assert!(sync_pass(
        r#"
var C = class {};
let D = class {};
const E = class { constructor() {} };
assert.sameValue(C.name, 'C');
assert.sameValue(D.name, 'D');
assert.sameValue(E.name, 'E');
"#,
    ));
}

#[test]
fn uninferred_anonymous_functions_have_empty_names() {
    assert!(sync_pass(
        r#"
var ordinary = [function() {}][0];
var arrow = [() => {}][0];
var generator = [function*() {}][0];
var asyncFunction = [async function() {}][0];
assert.sameValue(ordinary.name, '');
assert.sameValue(arrow.name, '');
assert.sameValue(generator.name, '');
assert.sameValue(asyncFunction.name, '');
"#,
    ));
}

#[test]
fn bound_constructors_have_construct_but_no_own_prototype() {
    assert!(sync_pass(
        r#"
function Target(value) { this.value = value; }
var Bound = Target.bind(null, 42);
assert.sameValue(Object.getOwnPropertyDescriptor(Bound, 'prototype'), undefined);
var instance = new Bound();
assert.sameValue(instance.value, 42);
assert.sameValue(instance instanceof Target, true);
"#,
    ));
}

#[test]
fn class_heritage_observes_prototype_and_accepts_null() {
    assert!(sync_pass(
        r#"
var gets = 0;
function Base() {}
var Heritage = Base.bind(null);
Object.defineProperty(Heritage, 'prototype', {
  get() { gets++; return null; },
  configurable: true
});
class Derived extends Heritage {}
assert.sameValue(gets, 1);
assert.sameValue(Object.getPrototypeOf(Derived), Heritage);
assert.sameValue(Object.getPrototypeOf(Derived.prototype), null);
class NullBase extends null {}
assert.sameValue(Object.getPrototypeOf(NullBase), Function.prototype);
assert.sameValue(Object.getPrototypeOf(NullBase.prototype), null);
function Bad() {}
var InvalidHeritage = Bad.bind(null);
Object.defineProperty(InvalidHeritage, 'prototype', { value: 1 });
assert.throws(TypeError, () => { class Invalid extends InvalidHeritage {} });
"#,
    ));
}

#[test]
fn static_accessors_cannot_redefine_class_prototype() {
    assert!(sync_pass(
        r#"
assert.throws(TypeError, () => { class C { static get ['prototype']() {} } });
assert.throws(TypeError, () => { class C { static set ['prototype'](v) {} } });
"#,
    ));
}

#[test]
fn function_prototype_restricted_properties_are_poison_pills() {
    assert!(sync_pass(
        r#"
for (var name of ['caller', 'arguments']) {
  var descriptor = Object.getOwnPropertyDescriptor(Function.prototype, name);
  assert.sameValue(descriptor.get, descriptor.set);
  assert.sameValue(descriptor.enumerable, false);
  assert.sameValue(descriptor.configurable, true);
  assert.throws(TypeError, () => Function.prototype[name]);
  assert.throws(TypeError, () => { Function.prototype[name] = 1; });
  assert.sameValue(Reflect.deleteProperty(Function.prototype, name), true);
  assert.sameValue(Object.hasOwn(Function.prototype, name), false);
  Object.defineProperty(Function.prototype, name, descriptor);
}
"#,
    ));
}

#[test]
fn function_constructor_compiles_in_the_global_environment() {
    assert!(sync_pass(
        r#"
var outer = 40;
function make() {
  var outer = 1;
  return Function('left', 'right = 2', 'return outer + left + right');
}
var fn = make();
assert.sameValue(fn.name, 'anonymous');
assert.sameValue(fn.length, 1);
assert.sameValue(fn(3), 45);
var DynamicConstructor = new Function('this.value = 7');
assert.sameValue((new DynamicConstructor()).value, 7);
assert.throws(SyntaxError, () => Function('a = 1', 'a', 'return a'));
"#,
    ));
}

#[test]
fn dynamic_function_display_name_is_not_a_binding_and_sources_cannot_cross_boundaries() {
    assert!(sync_pass(
        r#"
var fn = Function("return () => { eval(''); return typeof anonymous }");
assert.sameValue(fn.name, "anonymous");
assert.sameValue(fn()(), "undefined");
globalThis.anonymous = 42;
assert.sameValue(Function("return anonymous")(), 42);
assert.sameValue(Function("anonymous", "return anonymous")(37), 37);
assert.sameValue(Function("π", "return π")(23), 23);
assert.sameValue(Function("return '\uD800'")().charCodeAt(0), 0xD800);
for (let C of [Function, (function*(){}).constructor,
               (async function(){}).constructor, (async function*(){}).constructor]) {
    assert.throws(SyntaxError, () => C("/*", "*/) {"));
    assert.throws(SyntaxError, () => C("x = function (", "}) {"));
    assert.throws(SyntaxError, () => C("} ; function other() {"));
}
"#,
    ));
}

#[test]
fn generator_functions_have_a_shared_function_prototype_parent() {
    assert!(sync_pass(
        r#"
function ordinary() {}
var first = function*() {};
var second = function*() {};
assert.sameValue(typeof first.prototype, 'object');
assert.notSameValue(first.prototype, second.prototype);
assert.sameValue(
  Object.getPrototypeOf(Object.getPrototypeOf(first)),
  Object.getPrototypeOf(ordinary)
);
assert.throws(TypeError, () => new first());
"#,
    ));
}

#[test]
fn generator_instances_use_real_per_function_prototype_objects() {
    assert!(sync_pass(
        r#"
var first = function*() {};
var second = function*() {};
var instance = first();

assert.sameValue(Object.getPrototypeOf(instance), first.prototype);
assert.notSameValue(first.prototype, second.prototype);
assert.compareArray(Object.getOwnPropertyNames(first.prototype), []);
assert.sameValue(instance instanceof first, true);
assert.sameValue(instance instanceof second, false);
"#,
    ));
}

#[test]
fn generator_uses_realm_default_when_public_prototype_is_not_object() {
    assert!(sync_pass(
        r#"
var generator = function*() {};
var GeneratorPrototype = Object.getPrototypeOf(generator).prototype;
generator.prototype = null;
assert.sameValue(Object.getPrototypeOf(generator()), GeneratorPrototype);
"#,
    ));
}

#[test]
fn generator_methods_are_inherited_unbound_and_receiver_checked() {
    assert!(sync_pass(
        r#"
var generator = function*() { yield 1; };
var instance = generator();
var inheritedNext = instance.next;
assert.sameValue(Object.prototype.hasOwnProperty.call(instance, 'next'), false);
assert.sameValue(inheritedNext.call(instance).value, 1);
assert.throws(TypeError, function() { inheritedNext.call({}); });

Object.defineProperty(instance, 'next', {
  value: function() { return { value: 9, done: true }; },
  configurable: true
});
assert.sameValue(instance.next().value, 9);
"#,
    ));
}

#[test]
fn sloppy_function_caller_is_unsupported_without_inheriting_the_poison_pill() {
    assert!(sync_pass(
        r#"
function sloppy() { return arguments.callee.caller; }
assert.sameValue(sloppy(), undefined);
function strict() { 'use strict'; return strict.caller; }
assert.throws(TypeError, strict);
"#,
    ));
}
