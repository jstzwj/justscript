use js_engine::{Engine, ExecutionOutcome};

fn sync_pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn create_realm_exposes_distinct_global_and_intrinsics() {
    assert!(sync_pass(
        r#"
        var realm = $262.createRealm();
        assert.notSameValue(realm.global, globalThis);
        assert.notSameValue(realm.global.Object, Object);
        assert.notSameValue(realm.global.Object.prototype, Object.prototype);
        assert.sameValue(realm.global.globalThis, realm.global);
        "#,
    ));
}

#[test]
fn foreign_eval_and_function_constructor_use_their_own_global() {
    assert!(sync_pass(
        r#"
        var other = $262.createRealm().global;
        var foreignEval = other.eval;
        foreignEval('var foreignOnly = 23;');
        assert.sameValue(typeof foreignOnly, 'undefined');
        assert.sameValue(other.foreignOnly, 23);

        var ForeignFunction = other.Function;
        var readGlobal = ForeignFunction('return globalThis');
        assert.sameValue(readGlobal(), other);

        // Syntactically this is an eval call, but only the current realm's
        // intrinsic is direct eval. A foreign intrinsic remains indirect.
        (function(eval) {
            var localOnly = 41;
            eval('var foreignViaEvalSyntax = typeof localOnly;');
        })(other.eval);
        assert.sameValue(other.foreignViaEvalSyntax, 'undefined');

        var constructed = new other.Function('return globalThis');
        assert.sameValue(constructed(), other);
        "#,
    ));
}

#[test]
fn foreign_functions_create_errors_and_generators_in_their_realm() {
    assert!(sync_pass(
        r#"
        var other = $262.createRealm().global;
        var throwForeign = other.Function('throw new TypeError("x")');
        assert.throws(other.TypeError, throwForeign);

        var foreignDefineProperty = other.Object.defineProperty;
        try {
            foreignDefineProperty(null, 'x', {});
            throw new Test262Error('foreign native did not throw');
        } catch (error) {
            assert.sameValue(error instanceof other.TypeError, true);
            assert.sameValue(error instanceof TypeError, false);
        }

        var g = other.eval('(function*() {})');
        var foreignGeneratorPrototype = Object.getPrototypeOf(g.prototype);
        g.prototype = null;
        assert.sameValue(Object.getPrototypeOf(g()), foreignGeneratorPrototype);
        "#,
    ));
}

#[test]
fn reflect_construct_fallback_uses_new_target_realm() {
    assert!(sync_pass(
        r#"
        var other = $262.createRealm().global;
        function LocalConstructor() {}
        var ForeignNewTarget = other.Function('');
        ForeignNewTarget.prototype = null;

        var instance = Reflect.construct(LocalConstructor, [], ForeignNewTarget);
        assert.sameValue(Object.getPrototypeOf(instance), other.Object.prototype);
        "#,
    ));
}

#[test]
fn tagged_template_cache_is_isolated_by_active_realm() {
    assert!(sync_pass(
        r#"
        var other = $262.createRealm().global;
        var local = (function(strings) { return strings; })`x`;
        var foreign = other.eval('(function(strings) { return strings; })`x`');
        assert.notSameValue(local, foreign);
        "#,
    ));
}

#[test]
fn alternating_engines_restore_their_error_prototype_registry() {
    let mut first = Engine::default_interpreter();
    first.install_test262_harness();
    assert!(matches!(
        first.execute("globalThis.savedTypeError = TypeError;"),
        ExecutionOutcome::Completed(_)
    ));

    // A separate engine has a separate persistent state, so both primary
    // realms have the numeric RealmId 1. Bootstrapping it must not leave its
    // legacy error-prototype view active when `first` runs again.
    let mut second = Engine::default_interpreter();
    second.install_test262_harness();
    assert!(matches!(
        second.execute("try { null.x; } catch (error) {}"),
        ExecutionOutcome::Completed(_)
    ));

    assert!(matches!(
        first.execute(
            "try { null.x; } catch (error) {\
                 assert.sameValue(Object.getPrototypeOf(error), savedTypeError.prototype);\
             }",
        ),
        ExecutionOutcome::Completed(_)
    ));
}
