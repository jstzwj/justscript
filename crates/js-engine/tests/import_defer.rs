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

/// `import defer * as ns` of a module with a top-level `await` EAGERLY
/// evaluates that target: `GatherAsynchronousTransitiveDependencies` pulls the
/// TLA module into the evaluation list, so by the time the importing module's
/// body runs the deferred module has completed and a namespace `[[Get]]` returns
/// its export. It does NOT throw — defer delays only synchronous evaluation; the
/// async evaluation of a TLA target still runs ahead of the importer. (Stage
/// 8A.1 left the module `Linked` and made `ns.foo` throw `TypeError`; Stage 8A.2
/// makes the gather evaluate it eagerly. Covers: defer directly to a TLA module,
/// TLA executes eagerly.)
#[test]
fn deferred_tla_module_is_eagerly_evaluated() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert(
        "dep.js",
        "globalThis.__depRan = (globalThis.__depRan || 0) + 1;\nawait Promise.resolve(1);\nexport const foo = 7;\n",
    );
    loader.insert(
        "entry.js",
        "import defer * as ns from './dep.js';\nns.foo === 7 && globalThis.__depRan === 1;\n",
    );
    let mut engine = engine();
    let result = engine
        .run_module("entry.js", &loader)
        .expect("module graph");
    match data(&result.value) {
        ValueData::Boolean(b) => assert!(
            b,
            "a deferred TLA module is eagerly evaluated; ns.foo returns its export, body runs once"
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

#[test]
fn reexported_deferred_namespace_preserves_identity_and_lazy_evaluation() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert("setup.js", "globalThis.__reexportLog = [];");
    loader.insert(
        "dep.js",
        "globalThis.__reexportLog.push('dep'); export let foo = 42;",
    );
    loader.insert(
        "bridge.js",
        r#"
import './setup.js';
import defer * as ns from './dep.js';
globalThis.__reexportLog.push('bridge');
export { ns };
"#,
    );
    loader.insert(
        "entry.js",
        r#"
import { ns } from './bridge.js';
const before = globalThis.__reexportLog.join(',');
const tag = ns[Symbol.toStringTag];
const value = ns.foo;
[before, tag, value, globalThis.__reexportLog.join(',')].join('|');
"#,
    );
    let mut engine = engine();
    let result = engine
        .run_module("entry.js", &loader)
        .expect("module graph");
    match data(&result.value) {
        ValueData::String(value) => {
            assert_eq!(value.as_str(), "bridge|Deferred Module|42|bridge,dep")
        }
        other => panic!("expected String result, got {other:?}"),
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

#[test]
fn deferred_namespace_operations_trigger_only_when_the_spec_requires() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert(
        "ignored.js",
        "globalThis.__ignoredRuns = 1; export const value = 1;",
    );
    loader.insert(
        "prototype.js",
        "globalThis.__prototypeRuns = 1; export const value = 2;",
    );
    loader.insert(
        "keys.js",
        "globalThis.__keysRuns = 1; export const value = 3;",
    );
    loader.insert(
        "entry.js",
        "import defer * as ignored from './ignored.js';
         import defer * as prototypeNs from './prototype.js';
         import defer * as keysNs from './keys.js';
         ignored.then;
         ignored[Symbol.toStringTag];
         Reflect.set(ignored, 'value', 10);
         Reflect.setPrototypeOf(ignored, {});
         const stayedLazy = globalThis.__ignoredRuns === undefined;
         Object.create(prototypeNs).value;
         const prototypeTriggered = globalThis.__prototypeRuns === 1;
         Reflect.ownKeys(keysNs);
         stayedLazy && prototypeTriggered && globalThis.__keysRuns === 1;",
    );
    let mut engine = engine();
    let result = engine
        .run_module("entry.js", &loader)
        .expect("module graph");
    assert!(matches!(data(&result.value), ValueData::Boolean(true)));
}

#[test]
fn defining_a_class_field_on_deferred_namespace_triggers_evaluation() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert(
        "dep.js",
        "globalThis.__fieldRuns = 1; export const value = 1;",
    );
    loader.insert(
        "entry.js",
        "import defer * as ns from './dep.js';
         class Base { constructor() { return ns; } }
         class Derived extends Base { missing = 1; }
         try { new Derived(); } catch (_) {}
         globalThis.__fieldRuns === 1;",
    );
    let mut engine = engine();
    let result = engine
        .run_module("entry.js", &loader)
        .expect("module graph");
    assert!(matches!(data(&result.value), ValueData::Boolean(true)));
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

/// A deferred target that ITSELF has no TLA, but eagerly imports a TLA module:
/// `GatherAsynchronousTransitiveDependencies` reaches past the sync wrapper and
/// eagerly evaluates only the TLA leaf. The sync wrapper stays lazy until its
/// own namespace is touched. (Covers: defer target reaches a TLA through a sync
/// wrapper; only the TLA cone is eagerly evaluated.)
#[test]
fn defer_reaches_tla_through_sync_wrapper_only_tla_eager() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert(
        "tla.js",
        "globalThis.__tlaRan = 1;\nawait Promise.resolve(0);\nexport const x = 5;\n",
    );
    loader.insert(
        "wrapper.js",
        "import './tla.js';\nglobalThis.__wrapperRan = 1;\nexport { x } from './tla.js';\n",
    );
    loader.insert(
        "entry.js",
        "import defer * as ns from './wrapper.js';\nconst tlaDone = globalThis.__tlaRan === 1;\nconst wrapperLazy = globalThis.__wrapperRan === undefined;\nns.x;\ntlaDone && wrapperLazy && globalThis.__wrapperRan === 1 && ns.x === 5;\n",
    );
    let mut engine = engine();
    let result = engine
        .run_module("entry.js", &loader)
        .expect("module graph");
    match data(&result.value) {
        ValueData::Boolean(b) => assert!(
            b,
            "only the TLA leaf (not the sync wrapper) is eagerly evaluated through a deferred target"
        ),
        v => panic!("expected Boolean(true), got {v:?}"),
    }
}

/// A TLA module's OWN synchronous dependencies are eagerly evaluated too, as
/// part of evaluating the TLA module (its `inner_evaluation` runs its Eval deps
/// before its body). The intermediate non-TLA deferred module stays lazy until
/// its namespace is touched. (Covers: the TLA's sync dependency is eagerly
/// evaluated.)
#[test]
fn sync_dependency_of_deferred_tla_is_eager() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert("dep.js", "globalThis.__depRan = 1;\nexport const d = 9;\n");
    loader.insert(
        "tla-with-dep.js",
        "import './dep.js';\nglobalThis.__tlaRan = 1;\nawait Promise.resolve(0);\nexport const x = 9;\n",
    );
    loader.insert(
        "imports-tla-with-dep.js",
        "import './tla-with-dep.js';\nglobalThis.__importsRan = 1;\nexport { x } from './tla-with-dep.js';\n",
    );
    loader.insert(
        "entry.js",
        "import defer * as ns from './imports-tla-with-dep.js';\nconst depDone = globalThis.__depRan === 1;\nconst tlaDone = globalThis.__tlaRan === 1;\nconst importsLazy = globalThis.__importsRan === undefined;\nns.x;\ndepDone && tlaDone && importsLazy && globalThis.__importsRan === 1;\n",
    );
    let mut engine = engine();
    let result = engine
        .run_module("entry.js", &loader)
        .expect("module graph");
    match data(&result.value) {
        ValueData::Boolean(b) => assert!(
            b,
            "the TLA's own sync dependency is eagerly evaluated with it; the wrapper stays lazy"
        ),
        v => panic!("expected Boolean(true), got {v:?}"),
    }
}

/// Stable flattening order across mixed Eval and Defer requests: a `import
/// defer` of a sync module contributes NOTHING to the evaluation list (no TLA in
/// its cone), so the module is evaluated at the position of its ordinary (Eval)
/// import, in source order, with its own Eval dependencies first. (Covers: a
/// mix of defer/Eval dependencies produces a stable flattened evaluation order.)
#[test]
fn mixed_defer_and_eval_dependencies_flatten_in_source_order() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert("setup.js", "globalThis.ev = [];\n");
    loader.insert("a.js", "globalThis.ev.push(10);\nexport const a = 1;\n");
    loader.insert("c.js", "globalThis.ev.push(30);\nexport const c = 1;\n");
    loader.insert(
        "b.js",
        "import './c.js';\nglobalThis.ev.push(20);\nexport const b = 1;\n",
    );
    loader.insert(
        "entry.js",
        "import './setup.js';\nimport defer * as nsB from './b.js';\nimport './a.js';\nimport './b.js';\nglobalThis.ev.length === 3 && globalThis.ev[0] === 10 && globalThis.ev[1] === 30 && globalThis.ev[2] === 20;\n",
    );
    let mut engine = engine();
    let result = engine
        .run_module("entry.js", &loader)
        .expect("module graph");
    match data(&result.value) {
        ValueData::Boolean(b) => assert!(
            b,
            "defer contributes nothing; the module evaluates at its Eval-import position in order"
        ),
        v => panic!("expected Boolean(true), got {v:?}"),
    }
}

/// `import defer` of a sync module that ITSELF `import defer`s another sync
/// module: evaluating the outer namespace evaluates the outer module only; the
/// deferred grandchild stays lazy. GatherAsynchronousTransitiveDependencies
/// returns nothing for an all-sync cone, so nested defer does not pull the
/// grandchild in eagerly. (Covers: a synchronous deferred sub-dependency stays
/// lazy even through a deeper defer chain.)
#[test]
fn nested_sync_defer_grandchild_stays_lazy() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert(
        "leaf.js",
        "globalThis.__leafRan = 1;\nexport const lv = 1;\n",
    );
    loader.insert(
        "mid.js",
        "import defer * as leafNs from './leaf.js';\nglobalThis.__midRan = 1;\nexport const mv = 2;\n",
    );
    loader.insert(
        "entry.js",
        "import defer * as ns from './mid.js';\nns.mv;\nglobalThis.__midRan === 1 && globalThis.__leafRan === undefined;\n",
    );
    let mut engine = engine();
    let result = engine
        .run_module("entry.js", &loader)
        .expect("module graph");
    match data(&result.value) {
        ValueData::Boolean(b) => assert!(
            b,
            "a nested sync defer grandchild must stay lazy when the outer namespace is touched"
        ),
        v => panic!("expected Boolean(true), got {v:?}"),
    }
}

/// GatherAsynchronousTransitiveDependencies must NOT re-add a module that is
/// already mid-async-evaluation (`EvaluatingAsync`). Here `w` eagerly imports
/// the TLA module `s` (so `s` suspends at its await before `x` is processed),
/// and `x` defer-imports `z` whose cone reaches the SAME `s`. When `x`'s
/// `gather(z)` walks into `s`, it must skip it (status `EvaluatingAsync`).
///
/// Decisive order check: with the skip, `x` has NO async dependency, so it runs
/// synchronously DURING the entry's evaluation loop — before `s`'s await
/// resolves — yielding `["s-start", "x", "s-end", "w"]`. Without the skip,
/// gather would re-add `s`, making `x` await it, so `x` would run only after
/// `s-end`/`w` — a different order. (`z` itself stays lazy: its body never
/// runs, so "z" never appears.)
#[test]
fn gather_skips_module_already_in_async_evaluation() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert(
        "s.js",
        "globalThis.order = (globalThis.order || []).concat('s-start');\nawait Promise.resolve(0);\nglobalThis.order.push('s-end');\nexport const sv = 1;\n",
    );
    loader.insert(
        "w.js",
        "import './s.js';\nglobalThis.order.push('w');\nexport const wv = 1;\n",
    );
    loader.insert(
        "z.js",
        "import './s.js';\nglobalThis.order.push('z');\nexport const zv = 1;\n",
    );
    loader.insert(
        "x.js",
        "import defer * as zNs from './z.js';\nglobalThis.order.push('x');\nexport const xv = 1;\n",
    );
    loader.insert(
        "entry.js",
        "import './w.js';\nimport './x.js';\nconst o = globalThis.order;\no.length === 4 && o[0] === 's-start' && o[1] === 'x' && o[2] === 's-end' && o[3] === 'w';\n",
    );
    let mut engine = engine();
    let result = engine
        .run_module("entry.js", &loader)
        .expect("module graph");
    match data(&result.value) {
        ValueData::Boolean(b) => assert!(
            b,
            "gather must skip an already-EvaluatingAsync TLA module (x runs before s resumes)"
        ),
        v => panic!("expected Boolean(true), got {v:?}"),
    }
}

/// A deferred TLA module whose body throws is eagerly gathered + evaluated; on
/// resume it throws, so the entry rejects (the error propagates — it is not
/// swallowed into a silent pass, and the run does not hang or go incomplete).
/// This exercises the gather → evaluate → `Errored` path of the worklist.
#[test]
fn gathered_throwing_tla_module_propagates_error_to_entry() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert(
        "throw-tla.js",
        "globalThis.__runs = (globalThis.__runs || 0) + 1;\nawait Promise.resolve(0);\nthrow new Error('boom');\n",
    );
    loader.insert(
        "entry.js",
        "import defer * as ns from './throw-tla.js';\nglobalThis.__entryRan = true;\n",
    );
    let mut engine = engine();
    let result = engine.run_module("entry.js", &loader);
    assert!(
        result.is_err(),
        "entry must reject when a gathered deferred TLA dependency throws"
    );
}
