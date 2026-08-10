use js_engine::{Engine, ExecutionOutcome, MemoryModuleLoader};

fn run_async(source: &str, loader: &MemoryModuleLoader) -> Engine {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    assert!(matches!(
        engine.execute_script_with_loader("main.js", source, loader),
        ExecutionOutcome::Completed(_)
    ));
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
