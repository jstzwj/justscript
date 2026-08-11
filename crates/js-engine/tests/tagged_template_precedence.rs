use js_engine::{Engine, ExecutionOutcome};

fn sync_pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn tagged_template_binds_inside_new_without_arguments() {
    assert!(sync_pass(
        r#"
        function Constructor(value) { this.value = value; }
        var template;
        function tag(strings) { template = strings; return Constructor; }
        var instance = new tag`content`;
        assert.sameValue(instance instanceof Constructor, true);
        assert.sameValue(instance.value, undefined);
        assert.sameValue(template[0], 'content');
        "#,
    ));
}

#[test]
fn tagged_template_binds_inside_new_with_constructor_arguments() {
    assert!(sync_pass(
        r#"
        function Constructor(value) { this.value = value; }
        function tag(strings) {
          assert.sameValue(strings[0], 'content');
          return Constructor;
        }
        var instance = new tag`content`('argument');
        assert.sameValue(instance instanceof Constructor, true);
        assert.sameValue(instance.value, 'argument');
        "#,
    ));
}

#[test]
fn template_after_parenthesized_new_tags_the_constructed_value() {
    assert!(sync_pass(
        r#"
        function Factory() {
          return function(strings) { return strings[0]; };
        }
        assert.sameValue(new Factory()`outside`, 'outside');
        "#,
    ));
}

#[test]
fn member_after_template_remains_part_of_new_callee() {
    assert!(sync_pass(
        r#"
        function Constructor() { this.ok = true; }
        function tag() { return { Constructor: Constructor }; }
        var instance = new tag`content`.Constructor;
        assert.sameValue(instance instanceof Constructor, true);
        assert.sameValue(instance.ok, true);
        "#,
    ));
}
