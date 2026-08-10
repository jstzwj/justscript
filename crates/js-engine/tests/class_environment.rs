use js_engine::{Engine, ExecutionOutcome};

fn sync_pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn named_class_expression_has_an_immutable_inner_binding() {
    assert!(sync_pass(
        r#"
var C = 'outer';
var cls = class C {
  probe() { return C; }
  modify() { C = null; }
};
assert.sameValue(C, 'outer');
assert.sameValue(cls.prototype.probe(), cls);
assert.throws(TypeError, () => cls.prototype.modify());
assert.sameValue(cls.prototype.probe(), cls);
"#,
    ));
}

#[test]
fn class_declaration_inner_binding_is_distinct_from_outer_binding() {
    assert!(sync_pass(
        r#"
class C { probe() { return C; } }
var cls = C;
C = 1;
assert.sameValue(C, 1);
assert.sameValue(cls.prototype.probe(), cls);
"#,
    ));
}

#[test]
fn heritage_closures_capture_the_class_name_environment() {
    assert!(sync_pass(
        r#"
var probe, modify;
var C = 'outer';
var cls = class C extends (
  probe = () => C,
  modify = () => C = null,
  Object
) {};
assert.sameValue(C, 'outer');
assert.sameValue(probe(), cls);
assert.throws(TypeError, modify);
assert.sameValue(probe(), cls);
"#,
    ));
}

#[test]
fn class_heritage_observes_the_inner_name_tdz() {
    assert!(sync_pass(
        r#"
var outer = 'unchanged';
assert.throws(ReferenceError, () => {
  outer = class C extends C {};
});
assert.sameValue(outer, 'unchanged');
"#,
    ));
}

#[test]
fn repeated_class_evaluation_renews_the_inner_name_cell() {
    assert!(sync_pass(
        r#"
function make() { return class C { static probe() { return C; } }; }
var first = make();
var second = make();
assert.notSameValue(first, second);
assert.sameValue(first.probe(), first);
assert.sameValue(second.probe(), second);
"#,
    ));
}

#[test]
fn direct_eval_uses_the_binding_map_at_its_call_site() {
    assert!(sync_pass(
        r#"
let x = 'outer';
let inside;
{
  let x = 'inner';
  inside = eval('x');
}
let outside = eval('x');
assert.sameValue(inside, 'inner');
assert.sameValue(outside, 'outer');
"#,
    ));
}

#[test]
fn direct_eval_in_class_code_observes_the_inner_name_cell() {
    assert!(sync_pass(
        r#"
assert.throws(ReferenceError, () => class C extends eval('C') {});
let cls = class C { static probe() { return eval('C'); } };
assert.sameValue(cls.probe(), cls);
"#,
    ));
}
