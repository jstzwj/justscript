use js_engine::{Engine, MemoryModuleLoader};
use js_runtime::value::ValueData;

fn module_pass(source: &str) -> bool {
    let mut loader = MemoryModuleLoader::new();
    loader.insert("entry.js", source);
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    engine.run_module("entry.js", &loader).is_ok()
}

#[test]
fn seal_and_freeze_apply_to_string_and_symbol_properties() {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    let result = engine
        .run(
            r#"
            var symbol = Symbol('s');
            var object = { data: 1 };
            Object.defineProperty(object, symbol, {
              get: function() { return 2; }, configurable: true
            });
            Object.seal(object);
            assert.sameValue(Object.isExtensible(object), false);
            assert.sameValue(Object.isSealed(object), true);
            assert.sameValue(Object.isFrozen(object), false);
            assert.sameValue(
              Object.getOwnPropertyDescriptor(object, 'data').writable, true
            );
            assert.sameValue(
              Object.getOwnPropertyDescriptor(object, symbol).configurable, false
            );
            Object.freeze(object);
            assert.sameValue(Object.isFrozen(object), true);
            assert.sameValue(
              Object.getOwnPropertyDescriptor(object, 'data').writable, false
            );
            true;
            "#,
        )
        .expect("integrity-level script");
    assert!(matches!(result.value.data(), ValueData::Boolean(true)));
}

#[test]
fn integrity_level_operations_accept_primitives() {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    let result = engine
        .run(
            r#"
            assert.sameValue(Object.preventExtensions(1), 1);
            assert.sameValue(Object.seal('x'), 'x');
            assert.sameValue(Object.freeze(true), true);
            assert.sameValue(Object.isSealed(1), true);
            assert.sameValue(Object.isFrozen(1), true);
            true;
            "#,
        )
        .expect("primitive integrity-level script");
    assert!(matches!(result.value.data(), ValueData::Boolean(true)));
}

#[test]
fn import_meta_supports_ordinary_object_integrity_levels() {
    assert!(module_pass(
        r#"
        assert.sameValue(typeof import.meta, 'object');
        assert.sameValue(Object.isExtensible(import.meta), true);
        import.meta.extra = 1;
        assert.sameValue(import.meta.extra, 1);
        assert.sameValue(delete import.meta.extra, true);
        var proto = {};
        Object.setPrototypeOf(import.meta, proto);
        assert.sameValue(Object.getPrototypeOf(import.meta), proto);
        Object.preventExtensions(import.meta);
        assert.sameValue(Object.isExtensible(import.meta), false);
        Object.seal(import.meta);
        assert.sameValue(Object.isSealed(import.meta), true);
        Object.freeze(import.meta);
        assert.sameValue(Object.isFrozen(import.meta), true);
        "#,
    ));
}
