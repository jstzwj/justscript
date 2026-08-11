use js_engine::{Engine, ExecutionOutcome};

fn sync_pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn eval_script_uses_script_global_declaration_instantiation() {
    assert!(sync_pass(
        r#"
        $262.evalScript('var fromScript = 1; function declared() {}');
        assert.sameValue(globalThis.fromScript, 1);
        assert.sameValue(globalThis.declared, declared);
        assert.sameValue(delete fromScript, false);
        assert.sameValue(delete declared, false);
        "#,
    ));
}

#[test]
fn eval_script_lexicals_persist_and_conflict_across_scripts() {
    assert!(sync_pass(
        r#"
        $262.evalScript('let lexical = 3;');
        assert.sameValue($262.evalScript('lexical'), 3);
        assert.throws(SyntaxError, function() {
          $262.evalScript('var lexical;');
        });
        "#,
    ));
}

#[test]
fn eval_script_lexicals_conflict_with_var_record_and_restricted_globals() {
    assert!(sync_pass(
        r#"
        var priorVar;
        function priorFunction() {}
        assert.throws(SyntaxError, function() {
          $262.evalScript('let priorVar;');
        });
        assert.throws(SyntaxError, function() {
          $262.evalScript('let priorFunction;');
        });

        Object.defineProperty(globalThis, 'restricted', { configurable: false });
        assert.throws(SyntaxError, function() {
          $262.evalScript('let restricted;');
        });
        "#,
    ));
}

#[test]
fn eval_script_returns_the_script_completion_value() {
    assert!(sync_pass(
        r#"
        assert.sameValue($262.evalScript('1; 2;'), 2);
        "#,
    ));
}
