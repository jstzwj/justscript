//! Cross-realm host imports exercise module loading, live bindings and the
//! boundary between language values and wrapped foreign functions.
use js_engine::{Engine, EngineConfig, ExecutionMode, MemoryModuleLoader};
use js_runtime::value::ValueData;

fn check(loader: &MemoryModuleLoader) {
    for mode in [
        ExecutionMode::Interpret,
        #[cfg(feature = "jit")]
        ExecutionMode::Jit,
    ] {
        let mut engine = Engine::new(EngineConfig {
            mode,
            jit_threshold: 1,
            ..EngineConfig::default()
        });
        let result = engine.run_module("app/main.js", loader).unwrap();
        assert!(
            matches!(result.value.data(), ValueData::Boolean(true)),
            "{mode:?}: {:?}",
            result.value
        );
    }
}

#[test]
fn imports_use_the_target_module_map_and_resume_in_the_target_realm() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert(
        "app/state.js",
        r#"
        globalThis.loads = (globalThis.loads || 0) + 1;
        export let count = 0;
        export function next() { return ++count; }
    "#,
    );
    loader.insert(
        "app/entry.js",
        r#"
        import { next } from './state.js';
        await Promise.resolve();
        export const marker = globalThis.marker;
        export function tick() { return next() + ':' + globalThis.marker; }
        export const total = globalThis.loads;
        export const object = {};
    "#,
    );
    loader.insert(
        "app/main.js",
        r#"
        import { next } from './state.js';
        globalThis.marker = 'parent';
        const left = new ShadowRealm(), right = new ShadowRealm();
        left.evaluate("globalThis.marker = 'left'");
        right.evaluate("globalThis.marker = 'right'");
        const key = './entry.js';
        const first = await left.importValue(key, 'tick');
        const again = await left.importValue(key, 'tick');
        const second = await right.importValue(key, 'tick');
        const stored = await right.importValue(key, 'marker');
        const total = await left.importValue(key, 'total');
        first() === '1:left' && again() === '2:left' &&
            second() === '1:right' && stored === 'right' &&
            total === 1 && next() === 1 && globalThis.loads === 1 &&
            globalThis.marker === 'parent' && Object.getPrototypeOf(first) === Function.prototype;
    "#,
    );
    check(&loader);
}

#[test]
fn import_errors_stay_in_the_callers_realm() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert(
        "app/deps.js",
        "export const data = {}; export const value = 42;",
    );
    loader.insert("app/bad.js", "throw new Error('foreign');");
    loader.insert("app/invalid.js", "export const bad = ;");
    loader.insert(
        "app/main.js",
        r#"
        const realm = new ShadowRealm();
        let caught = 0, order = '';
        try {
          realm.importValue({ toString() { order += 's'; throw 123; } }, {});
        } catch (e) { if (e === 123) caught++; }
        try { realm.importValue('./deps.js', { toString() { order += 'n'; } }); }
        catch (e) { if (e instanceof TypeError) caught++; }
        for (const path of ['./missing.js', './bad.js', './invalid.js', './deps.js']) {
          try { await realm.importValue(path, 'data'); }
          catch (e) { if (Object.getPrototypeOf(e) === TypeError.prototype) caught++; }
        }
        try { await realm.importValue('./deps.js', 'missing'); }
        catch (e) { if (Object.getPrototypeOf(e) === TypeError.prototype) caught++; }
        const result = await realm.importValue('./deps.js', 'value');
        order === 's' && caught === 7 && result === 42;
    "#,
    );
    check(&loader);
}

#[test]
fn import_without_a_host_rejects_asynchronously() {
    let mut engine = Engine::default_interpreter();
    engine
        .run(
            r#"
        var result = 0;
        new ShadowRealm().importValue('./missing.js', 'x').catch(e => {
            if (e instanceof TypeError) result++;
        });
        assert.sameValue(result, 0);
    "#,
        )
        .unwrap();
    let result = engine.run("result === 1").unwrap();
    assert!(matches!(result.value.data(), ValueData::Boolean(true)));
}

#[test]
fn deferred_json_preserves_the_initialized_default_export() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert("app/data.json", r#"{"answer":42}"#);
    loader.insert(
        "app/main.js",
        r#"
        import defer * as ns from './data.json' with { type: 'json' };
        const value = ns.default;
        const again = await import('./data.json', { with: { type: 'json' } });
        ns[Symbol.toStringTag] === 'Deferred Module' && value.answer === 42 &&
            value === again.default && Object.getPrototypeOf(value) === Object.prototype;
    "#,
    );
    check(&loader);
}

#[test]
fn reimporting_an_async_cycle_member_reuses_the_root_error() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert(
        "app/root.js",
        "import './leaf.js'; await 0; throw new Error('cycle');",
    );
    loader.insert(
        "app/leaf.js",
        "import './root.js'; await 0; export const x = 1;",
    );
    loader.insert(
        "app/main.js",
        r#"
        let first, second;
        try { await import('./root.js'); } catch (e) { first = e; }
        try { await import('./leaf.js'); } catch (e) { second = e; }
        first instanceof Error && first.message === 'cycle' && second === first;
    "#,
    );
    check(&loader);
}

#[test]
fn bytes_modules_preserve_binary_data_and_use_intrinsic_prototypes() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert_bytes("app/raw.bin", vec![0xff, 0, 0x80, 0xc0, 42]);
    loader.insert("app/text.txt", "ø");
    loader.insert(
        "app/main.js",
        r#"
        import data from './raw.bin' with {type:'bytes'};
        import defer * as ns from './raw.bin' with {type:'bytes'};
        import utf8 from './text.txt' with {type:'bytes'};
        import text from './text.txt' with {type:'text'};
        const again = await import('./raw.bin', {with:{type:'bytes'}});
        let rejected = false;
        try { data.fill(0); } catch (e) { rejected = e instanceof TypeError; }
        data === again.default && ns.default === data && data.length === 5 &&
            data instanceof Uint8Array && data.buffer instanceof ArrayBuffer &&
            rejected && data.buffer.immutable && data.join() === '255,0,128,192,42' &&
            utf8.join() === '195,184' && text === 'ø';
    "#,
    );
    check(&loader);
}
