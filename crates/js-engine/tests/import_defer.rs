//! Permanent regression tests for the import-defer evaluation state machine
//! (Stage 8A).
//!
//! These pin the spec contracts that the deferred-namespace `[[Get]]`
//! (EnsureDeferredNamespaceEvaluation) and the module load/link/evaluate
//! pipeline must honor:
//! - a deferred module that cannot be synchronously evaluated (top-level
//!   `await`, or mid-evaluation) makes a namespace `[[Get]]` throw `TypeError`;
//! - a sync-ready deferred module is evaluated on first access and returns its
//!   exports;
//! - a deferred module is evaluated at most once (repeat `[[Get]]` is a cache
//!   hit on the `Evaluated` status);
//! - a cycle of deferred imports terminates (ReadyForSyncExecution's `seen`
//!   set + the `Evaluating` guard), no infinite loop;
//! - a `import defer` target whose transitive dependency fails to resolve
//!   rejects the dynamic-import Promise (defer delays Evaluation only, never
//!   loading/linking) and never evaluates the module.
//!
//! Each module returns its assertion as the completion value, so the test reads
//! a single `Boolean(true)` off the `RunResult`.

use js_engine::{Engine, EngineConfig, ExecutionMode, MemoryModuleLoader};
use js_runtime::value::{Value, ValueData};

fn engine() -> Engine {
    Engine::new(EngineConfig {
        mode: ExecutionMode::Interpret,
        ..EngineConfig::default()
    })
}

fn data(value: &Value) -> ValueData {
    value.data().clone()
}

/// A deferred module with a top-level `await` can NEVER be synchronously
/// evaluated from a namespace `[[Get]]`. Nothing eager-imports it here, so it
/// stays `Linked`; `ns.foo` MUST throw `TypeError` (ReadyForSyncExecution is
/// false because `[[HasTLA]]` is true), not panic and not run the body.
#[test]
fn deferred_namespace_with_tla_throws_typeerror() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert(
        "dep.js",
        "await Promise.resolve(1);\nexport const foo = 1;\n",
    );
    loader.insert(
        "entry.js",
        "import defer * as ns from './dep.js';\nlet r = false;\ntry { ns.foo; } catch (e) { r = e instanceof TypeError; }\nr;\n",
    );
    let mut engine = engine();
    let result = engine
        .run_module("entry.js", &loader)
        .expect("module graph");
    match data(&result.value) {
        ValueData::Boolean(b) => assert!(
            b,
            "ns.foo on a TLA deferred module must throw TypeError before evaluation"
        ),
        v => panic!("expected Boolean(true), got {v:?}"),
    }
}

/// A sync-ready deferred module (Linked, no TLA, no async deps) is evaluated on
/// the first namespace `[[Get]]` and its export is returned.
#[test]
fn sync_deferred_module_evaluates_on_first_access() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert("dep.js", "export const foo = 42;\n");
    loader.insert(
        "entry.js",
        "import defer * as ns from './dep.js';\nns.foo === 42;\n",
    );
    let mut engine = engine();
    let result = engine
        .run_module("entry.js", &loader)
        .expect("module graph");
    match data(&result.value) {
        ValueData::Boolean(b) => assert!(
            b,
            "ns.foo should evaluate the deferred module and return 42"
        ),
        v => panic!("expected Boolean(true), got {v:?}"),
    }
}

/// A deferred module is evaluated AT MOST ONCE: repeat namespace `[[Get]]`
/// hits the `Evaluated` status and never re-runs the body. The body records
/// its run count on `globalThis`; three accesses must leave it at 1.
#[test]
fn deferred_module_evaluated_at_most_once() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert(
        "dep.js",
        "globalThis.__runs = (globalThis.__runs || 0) + 1;\nexport const foo = 1;\n",
    );
    loader.insert(
        "entry.js",
        "import defer * as ns from './dep.js';\nns.foo;\nns.foo;\nns.foo;\nglobalThis.__runs === 1;\n",
    );
    let mut engine = engine();
    let result = engine
        .run_module("entry.js", &loader)
        .expect("module graph");
    match data(&result.value) {
        ValueData::Boolean(b) => assert!(b, "deferred module body must run exactly once"),
        v => panic!("expected Boolean(true), got {v:?}"),
    }
}

/// A cycle of mutual `import defer` dependencies terminates: ReadyForSync's
/// `seen` set and the `Evaluating` guard break the recursion, so accessing the
/// namespace evaluates each module once and returns the export (no hang).
#[test]
fn deferred_cycle_terminates() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert(
        "a.js",
        "import defer * as bns from './b.js';\nexport const aval = 1;\n",
    );
    loader.insert(
        "b.js",
        "import defer * as ans from './a.js';\nexport const bval = 2;\n",
    );
    loader.insert(
        "entry.js",
        "import defer * as ns from './a.js';\nns.aval === 1;\n",
    );
    let mut engine = engine();
    let result = engine
        .run_module("entry.js", &loader)
        .expect("module graph");
    match data(&result.value) {
        ValueData::Boolean(b) => assert!(b, "deferred cycle must terminate and resolve the export"),
        v => panic!("expected Boolean(true), got {v:?}"),
    }
}

/// A `import defer` target whose transitive dependency fails to resolve makes
/// the dynamic-import Promise REJECT (defer delays Evaluation only, never
/// loading/linking), and the importing module is never evaluated.
#[test]
fn deferred_transitive_link_failure_rejects_dynamic_import() {
    let mut loader = MemoryModuleLoader::new();
    // `missing.js` is deliberately absent — `re.js` imports it statically.
    loader.insert("re.js", "import './missing.js';\n");
    loader.insert(
        "main.js",
        "import defer * as ns from './re.js';\nglobalThis.__evaluated = true;\n",
    );
    loader.insert(
        "entry.js",
        "let rejected = false;\ntry { await import('./main.js'); } catch (e) { rejected = true; }\nrejected && globalThis.__evaluated !== true;\n",
    );
    let mut engine = engine();
    let result = engine
        .run_module("entry.js", &loader)
        .expect("module graph");
    match data(&result.value) {
        ValueData::Boolean(b) => assert!(
            b,
            "dynamic import must reject on a deferred transitive link failure, without evaluating"
        ),
        v => panic!("expected Boolean(true), got {v:?}"),
    }
}

/// Evaluating a deferred PARENT module does NOT evaluate its `import defer`
/// children: defer delays a child's evaluation until ITS OWN namespace is
/// touched. `ReadyForSyncExecution` scans the whole requested cone (so it can
/// guarantee no suspension), but the actual evaluation runs only the parent's
/// ordinary (Eval-phase) imports. Here the parent defer-imports the child;
/// touching the parent's namespace runs the parent body exactly once and leaves
/// the child un-evaluated. (Stage 8A used the all-phase adjacency for
/// evaluation too, wrongly evaluating the defer child.)
#[test]
fn parent_deferred_evaluation_skips_sync_defer_child() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert(
        "child.js",
        "globalThis.__childRuns = (globalThis.__childRuns || 0) + 1;\nexport const childVal = 1;\n",
    );
    loader.insert(
        "parent.js",
        "import defer * as childNs from './child.js';\nglobalThis.__parentRuns = (globalThis.__parentRuns || 0) + 1;\nexport const parentVal = 10;\n",
    );
    loader.insert(
        "entry.js",
        "import defer * as parentNs from './parent.js';\nparentNs.parentVal;\nglobalThis.__parentRuns === 1 && globalThis.__childRuns === undefined;\n",
    );
    let mut engine = engine();
    let result = engine
        .run_module("entry.js", &loader)
        .expect("module graph");
    match data(&result.value) {
        ValueData::Boolean(b) => assert!(
            b,
            "evaluating the parent namespace must not evaluate its defer child"
        ),
        v => panic!("expected Boolean(true), got {v:?}"),
    }
}

/// A deferred module whose body throws caches the ORIGINAL error on the shared
/// evaluation-state table: two namespace accesses re-throw the SAME error
/// object (identity), and the body runs exactly once (the second access is a
/// cache hit on the `Errored` status). (Stage 8A left the status stranded at
/// `Evaluating`, so the second access threw a fresh `TypeError` instead.)
#[test]
fn throwing_deferred_module_same_error_twice() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert(
        "dep.js",
        "globalThis.__runs = (globalThis.__runs || 0) + 1;\nthrow new Error('boom');\n",
    );
    loader.insert(
        "entry.js",
        "import defer * as ns from './dep.js';\nlet e1 = null, e2 = null;\ntry { ns.foo; } catch (e) { e1 = e; }\ntry { ns.foo; } catch (e) { e2 = e; }\ne1 instanceof Error && e2 instanceof Error && e1 === e2 && globalThis.__runs === 1;\n",
    );
    let mut engine = engine();
    let result = engine
        .run_module("entry.js", &loader)
        .expect("module graph");
    match data(&result.value) {
        ValueData::Boolean(b) => assert!(
            b,
            "a throwing deferred module must re-throw the same error and run its body once"
        ),
        v => panic!("expected Boolean(true), got {v:?}"),
    }
}

/// A module that throws during evaluation caches its error on the SINGLE shared
/// table, so a `dynamic import(...)` that triggers the failure and a LATER
/// deferred-namespace access re-throw / reject with the SAME error object. The
/// engine's `fail_module` and the VM's `evaluate_deferred_sync` share one cached
/// value (no separate `evaluation_error` field).
#[test]
fn dynamic_import_failure_then_namespace_same_error() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert("dep.js", "throw new Error('boom');\n");
    loader.insert(
        "entry.js",
        "import defer * as ns from './dep.js';\nlet dynErr = null, nsErr = null;\ntry { await import('./dep.js'); } catch (e) { dynErr = e; }\ntry { ns.foo; } catch (e) { nsErr = e; }\ndynErr instanceof Error && nsErr instanceof Error && dynErr === nsErr;\n",
    );
    let mut engine = engine();
    let result = engine
        .run_module("entry.js", &loader)
        .expect("module graph");
    match data(&result.value) {
        ValueData::Boolean(b) => assert!(
            b,
            "dynamic import and deferred namespace must surface the same cached error"
        ),
        v => panic!("expected Boolean(true), got {v:?}"),
    }
}

/// Two dynamic imports of the SAME partially-loaded module both REJECT. A
/// partially-loaded record (its load failed mid-recursion because a transitive
/// dependency is missing) is cached as `Failed`; the old `loaded: bool` cache
/// mis-resolved the second request as a success. With `ModuleLoadState`, the
/// second request reproduces the failure — neither import hangs nor resolves.
#[test]
fn two_dynamic_imports_of_partially_loaded_module_both_reject() {
    let mut loader = MemoryModuleLoader::new();
    // `partial.js` statically imports a missing module, so its load fails
    // midway and its record stays behind as `Failed`.
    loader.insert("partial.js", "import './missing.js';\n");
    loader.insert(
        "entry.js",
        "let r1 = null, r2 = null;\ntry { await import('./partial.js'); } catch (e) { r1 = true; }\ntry { await import('./partial.js'); } catch (e) { r2 = true; }\nr1 === true && r2 === true;\n",
    );
    let mut engine = engine();
    let result = engine
        .run_module("entry.js", &loader)
        .expect("module graph");
    match data(&result.value) {
        ValueData::Boolean(b) => assert!(
            b,
            "two dynamic imports of a partially-loaded module must both reject"
        ),
        v => panic!("expected Boolean(true), got {v:?}"),
    }
}
