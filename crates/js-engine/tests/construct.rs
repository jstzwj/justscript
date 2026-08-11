use js_engine::{Engine, ExecutionOutcome};

fn sync_pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn class_constructor_gets_arguments_and_super_spread() {
    assert!(sync_pass(
        r#"
var calls = 0;
class Base {
  constructor() {
    assert.sameValue(arguments.length, 3);
    assert.sameValue(arguments[0], 1);
    assert.sameValue(arguments[1], 2);
    assert.sameValue(arguments[2], 3);
    calls += 1;
  }
}
class Derived extends Base { constructor() { super(...[1, 2, 3]); } }
new Derived();
assert.sameValue(calls, 1);
"#,
    ));
}

#[test]
fn second_super_constructs_then_throws_reference_error() {
    assert!(sync_pass(
        r#"
var calls = 0, caught;
function Base() { calls += 1; }
class Derived extends Base {
  constructor() {
    super();
    try { super(); } catch (error) { caught = error; }
  }
}
new Derived();
assert.sameValue(calls, 2, 'Construct runs before BindThisValue rejects');
assert.sameValue(caught.constructor, ReferenceError);
"#,
    ));
}

#[test]
fn second_super_does_not_run_instance_fields_twice() {
    assert!(sync_pass(
        r#"
var baseCalls = 0;
var fieldCalls = 0;
class Base { constructor() { baseCalls++; } }
class Derived extends Base {
  field = ++fieldCalls;
  constructor() {
    super();
    assert.throws(ReferenceError, () => super());
  }
}
new Derived();
assert.sameValue(baseCalls, 2);
assert.sameValue(fieldCalls, 1);
"#,
    ));
}

#[test]
fn derived_this_is_bound_before_instance_fields_run() {
    assert!(sync_pass(
        r#"
var readThis;
var fromField;
class Base { constructor() { assert.throws(ReferenceError, readThis); } }
class Derived extends Base {
  field = (fromField = readThis());
  constructor() {
    readThis = () => this;
    super();
  }
}
var instance = new Derived();
assert.sameValue(fromField, instance);
"#,
    ));
}

#[test]
fn super_constructor_is_captured_before_argument_evaluation() {
    assert!(sync_pass(
        r#"
function First() { this.selected = 'first'; }
function Second() { this.selected = 'second'; }
class Derived extends First {
  constructor() { super(Object.setPrototypeOf(Derived, Second)); }
}
assert.sameValue(new Derived().selected, 'first');
"#,
    ));
}

#[test]
fn super_checks_constructability_after_arguments() {
    assert!(sync_pass(
        r#"
var evaluated = false, caught;
class Derived extends Object {
  constructor() {
    try { super(evaluated = true); } catch (error) { caught = error; }
  }
}
Object.setPrototypeOf(Derived, parseInt);
try { new Derived(); } catch (_) {}
assert.sameValue(evaluated, true);
assert.sameValue(caught.constructor, TypeError);
"#,
    ));
}

#[test]
fn reflect_construct_and_super_share_explicit_new_target() {
    assert!(sync_pass(
        r#"
var seen;
class Base { constructor() { seen = new.target; } }
class Derived extends Base { constructor() { super(); } }
function NewTarget() {}
var instance = Reflect.construct(Derived, [], NewTarget);
assert.sameValue(seen, NewTarget);
assert.sameValue(Object.getPrototypeOf(instance), NewTarget.prototype);
"#,
    ));
}

#[test]
fn reflect_apply_calls_without_new_target_and_checks_callable_first() {
    assert!(sync_pass(
        r#"
var observed = false;
var argumentsList = {};
Object.defineProperty(argumentsList, "length", {
  get: function() { observed = true; return 0; }
});
assert.throws(TypeError, function() {
  Reflect.apply({}, null, argumentsList);
});
assert.sameValue(observed, false);

var seenNewTarget = null;
var seenThis;
function target(a, b) {
  seenNewTarget = new.target;
  seenThis = this;
  return a + b;
}
var receiver = {};
assert.sameValue(Reflect.apply(target, receiver, [2, 3]), 5);
assert.sameValue(seenNewTarget, undefined);
assert.sameValue(seenThis, receiver);
assert.sameValue(Reflect.apply.length, 3);
"#,
    ));
}

#[test]
fn base_class_constructor_super_property_uses_class_prototype_home_object() {
    assert!(sync_pass(
        r#"
class Base {
  constructor() {
    assert.sameValue(super.toString.call(this), "[object Object]");
  }
  write() { super.marker = 1; }
}
var instance = new Base();
instance.write();
assert.sameValue(instance.marker, 1);
assert.sameValue(Object.prototype.marker, undefined);
"#,
    ));
}

#[test]
fn arrow_captures_new_target_but_nested_function_does_not() {
    assert!(sync_pass(
        r#"
function Target() {
  var arrow = () => new.target;
  function ordinary() { return new.target; }
  return { arrow: arrow(), ordinary: ordinary() };
}
function NewTarget() {}
var result = Reflect.construct(Target, [], NewTarget);
assert.sameValue(result.arrow, NewTarget);
assert.sameValue(result.ordinary, undefined);
"#,
    ));
}

#[test]
fn derived_constructor_return_rules_use_initialized_this_binding() {
    assert!(sync_pass(
        r#"
class Base {}
class MissingSuper extends Base { constructor() {} }
class Primitive extends Base { constructor() { return 1; } }
var replacement = {};
class ObjectReturn extends Base { constructor() { return replacement; } }
assert.throws(ReferenceError, function() { new MissingSuper(); });
assert.throws(TypeError, function() { new Primitive(); });
assert.sameValue(new ObjectReturn(), replacement);
"#,
    ));
}

#[test]
fn callability_does_not_imply_constructability() {
    assert!(sync_pass(
        r#"
var object = { method() {} };
var arrow = () => {};
function* generator() {}
function ordinary() {}
assert.throws(TypeError, function() { new object.method(); });
assert.throws(TypeError, function() { new arrow(); });
assert.throws(TypeError, function() { new generator(); });
assert.sameValue(new ordinary().constructor, ordinary);
"#,
    ));
}

#[test]
fn symbol_is_valid_heritage_but_throws_when_constructed() {
    assert!(sync_pass(
        r#"
class Derived extends Symbol {}
assert.throws(TypeError, function() { new Derived(); });
"#,
    ));
}

#[test]
fn return_from_catch_runs_finally_before_derived_this_check() {
    assert!(sync_pass(
        r#"
class Derived extends Object {
  constructor() {
    try { throw null; }
    catch (_) { return; }
    finally { super(); }
  }
}
assert.sameValue(typeof new Derived(), "object");

class ArrowDerived extends Object {
  constructor() {
    var initialize = () => super();
    try { throw null; }
    catch (_) { return; }
    finally { initialize(); }
  }
}
assert.sameValue(typeof new ArrowDerived(), "object");
"#,
    ));
}

#[test]
fn reflect_construct_checks_constructors_before_argument_list() {
    assert!(sync_pass(
        r#"
var reads = 0;
var list = { get length() { reads += 1; return 0; } };
assert.throws(TypeError, function() { Reflect.construct({}, list); });
assert.sameValue(reads, 0);
assert.throws(TypeError, function() { Reflect.construct(function() {}, list, {}); });
assert.sameValue(reads, 0);
"#,
    ));
}

#[test]
fn reflect_construct_observes_generic_array_like_arguments() {
    assert!(sync_pass(
        r#"
var log = [];
var list = {
  get length() { log.push('length'); return 2; },
  get 0() { log.push('zero'); return 3; },
  get 1() { log.push('one'); return 4; }
};
function Target(a, b) { this.sum = a + b; }
var result = Reflect.construct(Target, list);
assert.sameValue(result.sum, 7);
assert.sameValue(log.join(','), 'length,zero,one');
var thrown = new Test262Error('length');
assert.throws(Test262Error, function() {
  Reflect.construct(Target, { get length() { throw thrown; } });
});
"#,
    ));
}
