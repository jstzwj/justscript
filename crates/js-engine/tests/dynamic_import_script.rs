use js_engine::{Engine, ExecutionOutcome, MemoryModuleLoader};

fn run_async(source: &str, loader: &MemoryModuleLoader) -> Engine {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    let outcome = engine.execute_script_with_loader("main.js", source, loader);
    assert!(
        matches!(outcome, ExecutionOutcome::Completed(_)),
        "script failed: {outcome:?}"
    );
    assert!(engine.test262_done_called());
    if let Some(error) = engine.test262_done_error() {
        panic!(
            "unexpected $DONE error: {:?} ({error:?})",
            error.error_name()
        );
    }
    engine
}

#[test]
fn classic_script_import_resolves_module_namespace() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert("dep.js", "export const value = 42;");
    run_async(
        r#"
import('./dep.js')
  .then(ns => assert.sameValue(ns.value, 42))
  .then($DONE, $DONE);
"#,
        &loader,
    );
}

#[test]
fn promise_reaction_can_start_script_dynamic_import() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert("dep.js", "export default 'loaded';");
    run_async(
        r#"
Promise.resolve()
  .then(() => import('./dep.js'))
  .then(ns => assert.sameValue(ns.default, 'loaded'))
  .then($DONE, $DONE);
"#,
        &loader,
    );
}

#[test]
fn runtime_script_specifier_is_resolved_by_the_host() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert("dep.js", "export const value = 17;");
    run_async(
        r#"
let suffix = 'dep.js';
import('./' + suffix)
  .then(ns => assert.sameValue(ns.value, 17))
  .then($DONE, $DONE);
"#,
        &loader,
    );
}

#[test]
fn runtime_specifier_uses_observable_to_string() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert("dep.js", "export const value = 23;");
    run_async(
        r#"
let calls = 0;
let specifier = { toString() { calls++; return './dep.js'; } };
import(specifier)
  .then(ns => {
    assert.sameValue(ns.value, 23);
    assert.sameValue(calls, 1);
  })
  .then($DONE, $DONE);
"#,
        &loader,
    );
}

#[test]
fn abrupt_runtime_specifier_coercion_rejects_instead_of_throwing() {
    let loader = MemoryModuleLoader::new();
    run_async(
        r#"
let original = new TypeError('specifier');
let promise;
try {
  promise = import({ toString() { throw original; } });
} catch (error) {
  throw new Test262Error('import threw synchronously');
}
promise.then(
  () => { throw new Test262Error('import unexpectedly fulfilled'); },
  error => assert.sameValue(error, original)
).then($DONE, $DONE);
"#,
        &loader,
    );
}

#[test]
fn async_function_can_resolve_sequential_runtime_specifiers() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert("first.js", "export const value = 1;");
    loader.insert("second.js", "export const value = 2;");
    run_async(
        r#"
async function run() {
  let firstName = './first.js';
  let secondName = './second.js';
  let first = await import(firstName);
  let second = await import(secondName);
  assert.sameValue(first.value, 1);
  assert.sameValue(second.value, 2);
}
run().then($DONE, $DONE);
"#,
        &loader,
    );
}

#[test]
fn runtime_import_attributes_are_observed_and_select_module_type() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert("value.json", "41");
    run_async(
        r#"
let gets = 0;
let options = {
  get with() {
    gets++;
    return { type: 'json' };
  }
};
import('./value.json', options)
  .then(ns => {
    assert.sameValue(ns.default, 41);
    assert.sameValue(gets, 1);
  })
  .then($DONE, $DONE);
"#,
        &loader,
    );
}

#[test]
fn source_phase_of_source_text_module_rejects_syntax_error() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert("dep.js", "export const value = 1;");
    run_async(
        r#"
import.source('./dep.js').then(
  () => { throw new Test262Error('source phase unexpectedly fulfilled'); },
  error => assert.sameValue(error.constructor, SyntaxError)
).then($DONE, $DONE);
"#,
        &loader,
    );
}

#[test]
fn dynamic_import_defer_keeps_sync_module_lazy_until_namespace_get() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert(
        "dep.js",
        "globalThis.dynamicDeferLog.push('evaluated'); export const value = 7;",
    );
    run_async(
        r#"
globalThis.dynamicDeferLog = [];
import.defer('./dep.js').then(ns => {
  assert.sameValue(dynamicDeferLog.length, 0);
  assert.sameValue(ns.value, 7);
  assert.sameValue(dynamicDeferLog.length, 1);
}).then($DONE, $DONE);
"#,
        &loader,
    );
}

#[test]
fn dynamic_import_promise_methods_have_prototype_identity() {
    let loader = MemoryModuleLoader::new();
    run_async(
        r#"
let promise = import('missing.js');
with (promise) {
  assert.sameValue(then, Promise.prototype.then);
  assert.sameValue(constructor, Promise);
}
promise.then(
  () => { throw new Test262Error('missing import unexpectedly fulfilled'); },
  () => undefined
).then($DONE, $DONE);
"#,
        &loader,
    );
}

#[test]
fn dynamically_imported_module_can_import_another_module() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert(
        "first.js",
        "export const result = import('./second.js').then(ns => ns.value);",
    );
    loader.insert("second.js", "export const value = 9;");
    run_async(
        r#"
import('./first.js')
  .then(ns => ns.result)
  .then(value => assert.sameValue(value, 9))
  .then($DONE, $DONE);
"#,
        &loader,
    );
}

#[test]
fn repeated_script_import_reuses_module_and_namespace() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert(
        "dep.js",
        "globalThis.evaluations = (globalThis.evaluations || 0) + 1; export const value = 1;",
    );
    run_async(
        r#"
Promise.all([import('./dep.js'), import('./dep.js')])
  .then(([first, second]) => {
    assert.sameValue(first, second);
    assert.sameValue(evaluations, 1);
  })
  .then($DONE, $DONE);
"#,
        &loader,
    );
}

#[test]
fn script_dynamic_import_load_failure_rejects() {
    let loader = MemoryModuleLoader::new();
    run_async(
        r#"
import('./missing.js').then(
  () => { throw new Test262Error('import unexpectedly fulfilled'); },
  error => assert.sameValue(error.constructor, TypeError)
).then($DONE, $DONE);
"#,
        &loader,
    );
}

#[test]
fn script_dynamic_import_link_failure_rejects_with_syntax_error() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert("bad.js", "export { missing } from './dep.js';");
    loader.insert("dep.js", "export const present = 1;");
    run_async(
        r#"
import('./bad.js').then(
  () => { throw new Test262Error('import unexpectedly fulfilled'); },
  error => assert.sameValue(error.constructor, SyntaxError)
).then($DONE, $DONE);
"#,
        &loader,
    );
}

#[test]
fn script_dynamic_import_waits_for_top_level_await() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert(
        "dep.js",
        "export const before = 1; await Promise.resolve(); export const after = 2;",
    );
    run_async(
        r#"
import('./dep.js')
  .then(ns => {
    assert.sameValue(ns.before, 1);
    assert.sameValue(ns.after, 2);
  })
  .then($DONE, $DONE);
"#,
        &loader,
    );
}
