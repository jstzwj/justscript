use js_engine::{Engine, ExecutionOutcome};

fn sync_pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn direct_eval_var_cannot_redeclare_parameter_during_initialization() {
    assert!(sync_pass(
        "var bodyRan = false;
         function ordinary(value = eval('var value = 1')) { bodyRan = true; }
         var arrow = (value = eval('var value = 1')) => { bodyRan = true; };
         var method = { m(value = eval('var value = 1')) { bodyRan = true; } }.m;
         for (var fn of [ordinary, arrow, method]) {
           var threw = false;
           try { fn(); } catch (error) { threw = error instanceof SyntaxError; }
           assert.sameValue(threw, true);
         }
         assert.sameValue(bodyRan, false);"
    ));
}

#[test]
fn direct_eval_var_with_distinct_name_remains_visible_from_body() {
    assert!(sync_pass(
        "function ordinary(value = eval('var introduced = 7; 3')) {
           return introduced + value;
         }
         assert.sameValue(ordinary(), 10);"
    ));
}

#[test]
fn non_simple_parameters_observe_self_and_later_tdz() {
    assert!(sync_pass(
        r#"
function self(x = x) {}
function later(x = y, y) {}
assert.throws(ReferenceError, function() { self(); });
assert.throws(ReferenceError, function() { later(); });
"#,
    ));
}

#[test]
fn expected_argument_count_stops_at_default_or_rest() {
    assert!(sync_pass(
        r#"
function ordinary(a, b = 1, c) {}
var object = { method(a, b = 1, c) {} };
class Class { method(a, b = 1, c) {} constructor(a, ...rest) {} }
assert.sameValue(ordinary.length, 1);
assert.sameValue(object.method.length, 1);
assert.sameValue(Class.prototype.method.length, 1);
assert.sameValue(Class.length, 1);
"#,
    ));
}

#[test]
fn parameter_closure_cannot_see_body_var_environment() {
    assert!(sync_pass(
        r#"
var x = 'outer', parameterProbe, bodyProbe;
function f(_ = parameterProbe = function() { return x; }) {
  var x = 'body';
  bodyProbe = function() { return x; };
}
f();
assert.sameValue(parameterProbe(), 'outer');
assert.sameValue(bodyProbe(), 'body');
"#,
    ));
}

#[test]
fn body_var_shadowing_parameter_starts_with_parameter_value() {
    assert!(sync_pass(
        r#"
function f(x = 7) { var x; return x; }
assert.sameValue(f(), 7);
assert.sameValue(f(9), 9);
"#,
    ));
}

#[test]
fn generator_parameter_prologue_runs_before_first_resume() {
    assert!(sync_pass(
        r#"
var body = 0;
function* later(x = y, y) { body += 1; }
assert.throws(ReferenceError, function() { later(); });
assert.sameValue(body, 0);
"#,
    ));
}

#[test]
fn direct_eval_cannot_declare_arguments_from_ordinary_parameter_initializer() {
    assert!(sync_pass(
        r#"
function ordinary(value = eval('var arguments')) {}
var object = { method(value = eval('var arguments')) {} };
function* generator(value = eval('var arguments')) {}
assert.throws(SyntaxError, ordinary);
assert.throws(SyntaxError, object.method);
assert.throws(SyntaxError, generator);
"#,
    ));
}

#[test]
fn arrow_parameter_eval_can_create_its_own_arguments_binding() {
    assert!(sync_pass(
        r#"
var observed;
var arrow = (value = eval("var arguments = 'parameter'")) => {
  observed = arguments;
};
arrow();
assert.sameValue(observed, 'parameter');
assert.sameValue(globalThis.arguments, undefined);
"#,
    ));
}

#[test]
fn arrow_parameter_eval_cannot_redeclare_an_arguments_parameter() {
    assert!(sync_pass(
        r#"
var preceding = (arguments, value = eval("var arguments = 1")) => {};
var following = (value = eval("var arguments = 1"), arguments) => {};
assert.throws(SyntaxError, preceding);
assert.throws(SyntaxError, following);
"#,
    ));
}

#[test]
fn direct_eval_in_function_body_is_not_treated_as_parameter_initialization() {
    assert!(sync_pass(
        r#"
function ordinary(value = 1) {
  eval("var arguments = 'body'");
  return arguments;
}
assert.sameValue(ordinary(), 'body');
"#,
    ));
}

#[test]
fn sloppy_direct_eval_var_environment_survives_in_closures() {
    assert!(sync_pass(
        r#"
function before() {
  var probe = function() { return created; };
  eval("var created = 7");
  return probe;
}
function after() {
  eval("var created = 9");
  return function() { return created; };
}
assert.sameValue(before()(), 7);
assert.sameValue(after()(), 9);
assert.sameValue(globalThis.created, undefined);
"#,
    ));
}

#[test]
fn sloppy_direct_eval_function_declaration_targets_caller_environment() {
    assert!(sync_pass(
        r#"
function outer() {
  eval("function declared() { return 11; }");
  return declared;
}
var escaped = outer();
assert.sameValue(escaped(), 11);
assert.sameValue(globalThis.declared, undefined);
"#,
    ));
}

#[test]
fn direct_eval_var_cannot_cross_a_block_lexical_environment() {
    assert!(sync_pass(
        r#"
function probe() {
  let x = 1;
  {
    eval("var x");
  }
}
assert.throws(SyntaxError, probe);
"#,
    ));
}

#[test]
fn eval_created_var_and_function_bindings_are_deletable() {
    assert!(sync_pass(
        r#"
function variable() {
  var probe;
  eval("delete x; probe = function() { return typeof x; }; var x");
  return probe;
}
function declaration() {
  var probe;
  eval("delete f; probe = function() { return typeof f; }; function f() {}");
  return probe;
}
assert.sameValue(variable()(), 'undefined');
assert.sameValue(declaration()(), 'undefined');
"#,
    ));
}

#[test]
fn strict_and_indirect_eval_do_not_capture_function_variable_environment() {
    assert!(sync_pass(
        r#"
function strictEval() {
  eval("'use strict'; var hidden = 1");
  return typeof hidden;
}
function indirectEval() {
  var local = 2;
  (0, eval)("var indirect = 3");
  return typeof local + ':' + indirect;
}
assert.sameValue(strictEval(), 'undefined');
assert.sameValue(indirectEval(), 'number:3');
"#,
    ));
}

#[test]
fn global_eval_rejects_new_var_on_non_extensible_global_object() {
    assert!(sync_pass(
        r#"
Object.preventExtensions(globalThis);
var caught;
try { eval("var cannotBeCreated"); } catch (error) { caught = error; }
assert.sameValue(caught instanceof TypeError, true);
assert.sameValue("cannotBeCreated" in globalThis, false);
"#,
    ));
}

#[test]
fn direct_eval_inherits_execution_context_metadata() {
    assert!(sync_pass(
        r#"
function NewTargetProbe() { return eval("new.target"); }
assert.sameValue(NewTargetProbe(), undefined);
assert.sameValue(new NewTargetProbe(), NewTargetProbe);
function LexicalProbe() { return (() => eval("new.target"))(); }
assert.sameValue(LexicalProbe(), undefined);
assert.sameValue(new LexicalProbe(), LexicalProbe);
assert.throws(SyntaxError, () => (() => eval("new.target"))());

var base = { marker: 41 };
var object = {
  method() { return eval("super.marker + 1"); }
};
Object.setPrototypeOf(object, base);
assert.sameValue(object.method(), 42);

var local = 1;
with ({ local: 9 }) {
  assert.sameValue(eval("local"), 9);
}
assert.sameValue(typeof (missingThroughParentheses), 'undefined');
"#,
    ));
}

#[test]
fn generator_preserves_eval_created_variable_environment_across_yield() {
    assert!(sync_pass(
        r#"
function* values() {
  eval("var created = 17");
  yield 1;
  return function() { return created; };
}
var iterator = values();
assert.sameValue(iterator.next().value, 1);
var final = iterator.next();
assert.sameValue(final.done, true);
assert.sameValue(final.value(), 17);
"#,
    ));
}

#[test]
fn parameter_initializers_see_arguments_outside_body_lexicals() {
    assert!(sync_pass(
        r#"
var captured = [];

var expression = function(x = captured.push(arguments)) {
  let arguments;
};
function declaration(x = captured.push(arguments)) {
  let arguments;
}
var generatorExpression = function*(x = captured.push(arguments)) {
  let arguments;
};
function* generatorDeclaration(x = captured.push(arguments)) {
  let arguments;
}

expression();
declaration();
generatorExpression().next();
generatorDeclaration().next();

assert.sameValue(captured.length, 4);
for (var value of captured) {
  assert.sameValue(Object.prototype.toString.call(value), '[object Arguments]');
  assert.sameValue(value.length, 0);
}
"#,
    ));
}

#[test]
fn parameter_closure_and_body_lexical_keep_distinct_cells() {
    assert!(sync_pass(
        r#"
var fromParameter;
function f(make = (fromParameter = function() { return arguments; })) {
  let arguments = 7;
  assert.sameValue(arguments, 7);
}
f();
assert.sameValue(Object.prototype.toString.call(fromParameter()), '[object Arguments]');
"#,
    ));
}
