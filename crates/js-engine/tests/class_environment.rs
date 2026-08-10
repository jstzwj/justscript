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
fn static_elements_observe_the_initialized_inner_class_name() {
    assert!(sync_pass(
        r#"
var outer = 'outer';
var cls = class C {
  static field = C;
  static { this.block = C; }
};
assert.sameValue(outer, 'outer');
assert.sameValue(cls.field, cls);
assert.sameValue(cls.block, cls);
"#,
    ));
}

#[test]
fn computed_class_keys_observe_the_inner_name_tdz() {
    assert!(sync_pass(
        r#"
assert.throws(ReferenceError, () => class C { [C]() {} });
assert.throws(ReferenceError, () => class C { static [C] = 1; });
"#,
    ));
}

#[test]
fn static_private_field_checks_extensibility_after_class_name_binding() {
    assert!(sync_pass(
        r#"
assert.throws(TypeError, () => {
  class C {
    static #field = (Object.preventExtensions(C), 1);
  }
});
"#,
    ));
}

#[test]
fn sibling_static_blocks_have_independent_var_and_lexical_environments() {
    assert!(sync_pass(
        r#"
var outer = 'outer';
class C {
  static {
    var outer = 'first-var';
    let lexical = 'first-let';
    this.first = () => outer + ':' + lexical;
  }
  static {
    var outer = 'second-var';
    let lexical = 'second-let';
    this.second = () => outer + ':' + lexical;
  }
  static { this.observedOuter = outer; }
}
assert.sameValue(C.first(), 'first-var:first-let');
assert.sameValue(C.second(), 'second-var:second-let');
assert.sameValue(C.observedOuter, 'outer');
assert.sameValue(outer, 'outer');
"#,
    ));
}

#[test]
fn static_block_keeps_class_this_super_and_private_environment() {
    assert!(sync_pass(
        r#"
class Base { static inherited = 3; }
class C extends Base {
  static #value = 4;
  static {
    this.receiver = this;
    this.superValue = super.inherited;
    this.privateValue = C.#value;
  }
}
assert.sameValue(C.receiver, C);
assert.sameValue(C.superValue, 3);
assert.sameValue(C.privateValue, 4);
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

#[test]
fn repeated_direct_eval_classes_get_distinct_private_brands() {
    assert!(sync_pass(
        r#"
let source = `(class {
  #value = 1;
  read(other) { return other.#value; }
})`;
function make() { return new (eval(source))(); }
let first = make();
let second = make();
assert.sameValue(first.read(first), 1);
assert.sameValue(second.read(second), 1);
assert.throws(TypeError, () => first.read(second));
assert.throws(TypeError, () => second.read(first));
"#,
    ));
}

#[test]
fn eval_local_class_keeps_enclosing_private_environment_distinct() {
    assert!(sync_pass(
        r#"
class Outer {
  #outer = 41;
  makeReader() {
    return eval(`(class {
      #inner = 1;
      readOuter(value) { return value.#outer; }
      readInner(value) { return value.#inner; }
    })`);
  }
}
let outer = new Outer();
let Reader = outer.makeReader();
let reader = new Reader();
assert.sameValue(reader.readOuter(outer), 41);
assert.sameValue(reader.readInner(reader), 1);
assert.throws(TypeError, () => reader.readOuter(reader));
assert.throws(TypeError, () => reader.readInner(outer));
"#,
    ));
}
