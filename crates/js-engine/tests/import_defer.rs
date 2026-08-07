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
