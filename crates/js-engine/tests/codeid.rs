//! CodeId gate tests (stages 2-5).
//!
//! Bytecode registered in the engine `CodeStore` survives across `run`
//! executions, so a function declared in one Script (or by `eval`, or in a
//! module graph) stays callable later. Each `run`/`run_module` builds a fresh
//! `Interpreter`, but they share the engine-owned `PersistentVmState`, which is
//! the whole point of the refactor: function identity is `CodeId` (engine-
//! global bytecode identity), not a per-execution graph index.
//!
//! Gates:
//! - Script/eval (stages 2-4): 1 Script fn → next Script; 2 same-function_id
//!   Scripts don't cross-talk; 3 eval fn across executions; 4 native
//!   unaffected; 5-7 direct eval reads caller bytecode/locals/strictness.
//! - Module graph (stage 5): 8 two modules same function_id no cross-talk;
//!   9 two modules same template site → distinct objects; 10 same module same
//!   site repeated → identical object; 11 module generator resolves its
//!   bytecode; 12 module function survives across executions (graph gone);
//!   13 module direct eval reads caller bytecode.
//! - Private brand (stage 7A): 19 Script A vs Script B `#x` brand isolation;
//!   20 module class vs Script class; 21 repeated class expression within one
//!   execution; 22 eval class vs Script class; 23 wrong-receiver TypeError.
//! - import.meta (stage 7B): 24 cross-execution object identity (graph gone);
//!   25 escaped generator resumed in a later Script; 26 two instances differ;
//!   27 TLA before/after identical; 28 null prototype. (gate 29 — None
//!   module_instance → InterpError::Internal, not panic — is a js-vm unit test
//!   in interp.rs.)
//! - RealmId + template cache (stage 7C): 30 same realm, same Script site
//!   repeated → identical; 31 same realm, two distinct sites → distinct; 32
//!   two `eval` compilations of the same source → distinct (different CodeId);
//!   33 two realms sharing ONE PersistentVmState + ONE CodeId → distinct
//!   template objects (the RealmId regression catcher). (RealmId allocator
//!   overflow-no-wrap, function_id > 65 535, and cache-level realm isolation
//!   are js-vm unit tests in persistent.rs.)

use js_engine::{Engine, EngineConfig, ExecutionMode, MemoryModuleLoader};
use js_runtime::value::{Value, ValueData};
use js_runtime::RealmContext;
use js_vm::persistent::PersistentVmState;
use js_vm::Interpreter;
use std::cell::RefCell;
use std::rc::Rc;

fn engine() -> Engine {
    Engine::new(EngineConfig {
        mode: ExecutionMode::Interpret,
        ..EngineConfig::default()
    })
}

fn data(value: &Value) -> ValueData {
    value.data().clone()
}

/// gate 1: a function declared in Script A is callable from Script B (its
/// bytecode is retained by the engine code store after A's execution ends).
#[test]
fn gate1_script_function_survives_across_executions() {
    let mut engine = engine();
    engine
        .run("function helper() { return 42; }")
        .expect("Script A");
    let result = engine.run("helper()").expect("Script B");
    match data(&result.value) {
        ValueData::Integer(n) => assert_eq!(n, 42),
        v => panic!("expected Integer(42), got {v:?}"),
    }
}

/// gate 2: two Scripts both compile their function at function_id=1, yet each
/// resolves its OWN bytecode by CodeId. `a` captures A's `fa` (returns 1);
/// `b` captures B's `fb` (returns 2). Both `fa`/`fb` are the first function in
/// their module (function_id=1), but distinct CodeIds. `a() + b()` must be 3.
#[test]
fn gate2_same_function_id_does_not_cross_talk() {
    let mut engine = engine();
    engine
        .run("function fa() { return 1; } var a = fa;")
        .expect("Script A");
    engine
        .run("function fb() { return 2; } var b = fb;")
        .expect("Script B");
    let result = engine.run("a() + b()").expect("Script C");
    match data(&result.value) {
        ValueData::Integer(n) => assert_eq!(n, 3, "a() + b() should be 1 + 2"),
        v => panic!("expected Integer(3), got {v:?}"),
    }
}

/// gate 3: a function created by `eval` is callable across executions. The
/// eval-compiled bytecode is registered in the same engine store, so its
/// CodeId resolves in a later `run`.
#[test]
fn gate3_eval_function_survives_across_executions() {
    let mut engine = engine();
    engine
        .run("var f = (function () { return eval('function g() { return 7; } g'); })();")
        .expect("eval Script");
    let result = engine.run("f()").expect("caller Script");
    match data(&result.value) {
        ValueData::Integer(n) => assert_eq!(n, 7),
        v => panic!("expected Integer(7), got {v:?}"),
    }
}

/// gate 4: native (builtin) call paths are unaffected — `Array.prototype.map`
/// (native) invoking a function callback, then `join` (native). The callback
/// is a Script function exercised through the native→`call_value`→`invoke`
/// path; natives themselves need no CodeId.
#[test]
fn gate4_native_functions_unaffected() {
    let mut engine = engine();
    let result = engine
        .run("[1, 2, 3].map(function (x) { return x + 1; }).join(',')")
        .expect("native path");
    match data(&result.value) {
        ValueData::String(s) => assert_eq!(s.as_str(), "2,3,4"),
        v => panic!("expected \"2,3,4\", got {v:?}"),
    }
}

/// gate 5: a function whose body runs `eval` is called from a LATER execution.
/// Direct eval reads the caller's bytecode via the frame's retained handle —
/// NOT via `module_index`, which points at the wrong module in the later
/// execution's graph. Before the FrameCodeSource fix, `eval("40 + 2")` read
/// the callee Script's function table as the caller's, resolving the wrong
/// function and dropping the eval result.
#[test]
fn gate5_direct_eval_reads_caller_bytecode_across_executions() {
    let mut engine = engine();
    engine
        .run("function f() { return eval('40 + 2'); }")
        .expect("Script A defines f");
    let result = engine.run("f()").expect("Script B calls f");
    match data(&result.value) {
        ValueData::Integer(n) => assert_eq!(n, 42),
        v => panic!("expected Integer(42), got {v:?}"),
    }
}

/// gate 6: direct eval accesses the CALLER'S local bindings (`outer_bindings`),
/// which live in the defining Script's bytecode. `f`'s `var x = 40` is in
/// Script A; `eval("x + 2")` invoked from Script B must still see it — the eval
/// path resolves `f`'s locals from the retained Script A bytecode, not the
/// Script B graph module that `module_index` would (wrongly) select.
#[test]
fn gate6_direct_eval_reads_caller_locals_across_executions() {
    let mut engine = engine();
    engine
        .run("function f() { var x = 40; return eval('x + 2'); }")
        .expect("Script A defines f");
    let result = engine.run("f()").expect("Script B calls f");
    match data(&result.value) {
        ValueData::Integer(n) => assert_eq!(n, 42),
        v => panic!("expected Integer(42), got {v:?}"),
    }
}

/// gate 7: direct eval inherits the caller's strictness (`caller_strict`, read
/// from the caller function's `is_strict`). `f` is strict (declared in a strict
/// Script), so its eval body is strict and a `var` declared inside the eval does
/// NOT leak into `f`'s scope (strict eval gets its own environment record). If
/// the eval path read strictness from the wrong module, the var would leak and
/// `typeof y` would be `"number"`.
#[test]
fn gate7_direct_eval_inherits_caller_strictness_across_executions() {
    let mut engine = engine();
    engine
        .run("'use strict'; function f() { eval('var y = 1'); return typeof y; }")
        .expect("Script A defines a strict f");
    let result = engine.run("f()").expect("Script B calls f");
    match data(&result.value) {
        ValueData::String(s) => assert_eq!(
            s.as_str(),
            "undefined",
            "strict eval var must not leak into the caller's scope"
        ),
        v => panic!("expected \"undefined\", got {v:?}"),
    }
}

// ===== Stage 5: module-graph CodeId gates =====

/// gate 8: two modules in one graph each declare a function at the same
/// `function_id` (the first hoisted module function). After Stage 5 each
/// carries its OWN module's CodeId, so `invoke` resolves the right bytecode;
/// `module_index` still selects the right graph module for the environment.
/// `fa() + fb()` must be 1 + 2 = 3.
#[test]
fn gate8_two_modules_same_function_id_no_cross_talk() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert("a.js", "export function f() { return 1; }");
    loader.insert("b.js", "export function f() { return 2; }");
    loader.insert(
        "main.js",
        "import { f as fa } from './a.js';\nimport { f as fb } from './b.js';\nfa() + fb();",
    );
    let mut engine = engine();
    let result = engine.run_module("main.js", &loader).expect("graph");
    match data(&result.value) {
        ValueData::Integer(n) => assert_eq!(n, 3, "fa() + fb() must be 1 + 2"),
        v => panic!("expected Integer(3), got {v:?}"),
    }
}

/// gate 9 (Stage 5 core): two modules each have a tagged-template call at the
/// SAME source site (site 0, inside an arrow at the same function_id). Before
/// Stage 5 both keyed on `CodeId::NULL` and shared ONE frozen template object
/// (violating ECMA-262 13.2.8.5 per-site identity). After Stage 5 each module
/// has its own CodeId, so `ca() !== cb()` is true.
#[test]
fn gate9_two_modules_same_template_site_distinct_objects() {
    let body = "export const call = () => tag`x`;\nfunction tag(s) { return s; }\n";
    let mut loader = MemoryModuleLoader::new();
    loader.insert("a.js", body);
    loader.insert("b.js", body);
    loader.insert(
        "main.js",
        "import { call as ca } from './a.js';\nimport { call as cb } from './b.js';\nca() !== cb();",
    );
    let mut engine = engine();
    let result = engine.run_module("main.js", &loader).expect("graph");
    match data(&result.value) {
        ValueData::Boolean(b) => assert!(b, "template objects from two modules must differ"),
        v => panic!("expected true, got {v:?}"),
    }
}

/// gate 10: the same template site executed twice MUST return the identical
/// frozen template object (ECMA-262 13.2.8.5 — the persistent cache hits on
/// `(CodeId, function_id, site)`). Two textual `` `v` `` literals are TWO
/// sites, so this wraps ONE literal in `once()` and calls it twice — the same
/// `GetTemplateObject` instruction runs twice with the same key.
#[test]
fn gate10_same_module_same_template_site_repeated_identity() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert(
        "m.js",
        "function tag(s) { return s; }\nfunction once() { return tag`v`; }\nconst a = once();\nconst b = once();\na === b;\n",
    );
    let mut engine = engine();
    let result = engine.run_module("m.js", &loader).expect("module");
    match data(&result.value) {
        ValueData::Boolean(b) => assert!(b, "same site repeated must return identical template"),
        v => panic!("expected true, got {v:?}"),
    }
}

/// gate 11: a module's generator function resolves its own bytecode through
/// `checkout_generator` (the generator's `code = f.code`, non-null after Stage
/// 5). `gen()` yields 1 then 2; summing across `next()` calls exercises the
/// generator body.
#[test]
fn gate11_module_generator_resolves_own_bytecode() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert(
        "m.js",
        "export function* gen() { yield 1; yield 2; }\nexport const run = () => {\n  const g = gen();\n  return g.next().value + g.next().value;\n};\n",
    );
    loader.insert("main.js", "import { run } from './m.js';\nrun();\n");
    let mut engine = engine();
    let result = engine.run_module("main.js", &loader).expect("graph");
    match data(&result.value) {
        ValueData::Integer(n) => assert_eq!(n, 3, "generator body must resolve"),
        v => panic!("expected Integer(3), got {v:?}"),
    }
}

/// gate 12 (strongest): a module function installed onto the global object is
/// called from a LATER Script execution AFTER the module graph is gone. Before
/// Stage 5 `helper.code` was NULL and `module_index` pointed at the (now empty)
/// graph — the call failed. After Stage 5 `helper.code` resolves the bytecode
/// from the engine code store across executions.
#[test]
fn gate12_module_function_survives_across_execution() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert("m.js", "export function helper() { return 42; }");
    loader.insert(
        "install.js",
        "import { helper } from './m.js';\nglobalThis.__h = helper;\n",
    );
    let mut engine = engine();
    engine
        .run_module("install.js", &loader)
        .expect("install module");
    let result = engine.run("__h()").expect("script call after graph gone");
    match data(&result.value) {
        ValueData::Integer(n) => assert_eq!(n, 42),
        v => panic!("expected Integer(42), got {v:?}"),
    }
}

/// gate 13: a module function whose body runs `eval` resolves the CALLER'S
/// bytecode (the module function's retained handle via its non-null CodeId),
/// not `module_index`. The eval reads `f`'s `var x = 40` and returns `x + 2`.
#[test]
fn gate13_module_direct_eval_reads_caller_bytecode() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert(
        "m.js",
        "export function f() { var x = 40; return eval('x + 2'); }\n",
    );
    loader.insert("main.js", "import { f } from './m.js';\nf();\n");
    let mut engine = engine();
    let result = engine.run_module("main.js", &loader).expect("graph");
    match data(&result.value) {
        ValueData::Integer(n) => assert_eq!(n, 42),
        v => panic!("expected Integer(42), got {v:?}"),
    }
}

/// gate 14: a module ASYNC function installed on the global object is called
/// from a LATER Script AFTER the module graph is gone. Unlike gate 12 (sync),
/// this exercises the async body's Promise-job / async-continuation path: the
/// continuation's frame is rebuilt from the generator/async state whose `code`
/// is the module function's non-null CodeId, resolving bytecode from the
/// CodeStore with the graph already destroyed. `helper()` resolves to 42; the
/// `.then` reaction runs during the Script's Promise-job drain and stashes the
/// value on the global, read by a third Script.
#[test]
fn gate14_module_async_function_survives_across_execution() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert(
        "m.js",
        "export async function helper() { return 42; }\nglobalThis.__asyncHelper = helper;\n",
    );
    let mut engine = engine();
    engine
        .run_module("m.js", &loader)
        .expect("install module (graph now destroyed)");
    // Call the async helper from a Script on a fresh (graph-less) interpreter;
    // its Promise reaction stashes the resolved value during the drain.
    engine
        .run("__asyncHelper().then(function (v) { globalThis.__r = v; });")
        .expect("call async helper");
    // A later Script reads the stashed value (set during the prior drain).
    let result = engine.run("globalThis.__r").expect("read result");
    match data(&result.value) {
        ValueData::Integer(n) => assert_eq!(n, 42, "async helper body must resolve via CodeId"),
        v => panic!("expected Integer(42), got {v:?}"),
    }
}

// ===== Stage 6: ModuleInstanceId gates =====

/// gate 15 (reviewer design): the same bytecode instantiated twice (two
/// `run_module` of the same entry) MUST produce DISTINCT module instances —
/// independent Environment Records. Observed behaviorally: each instance's
/// `count` starts at 0 and increments independently. Both functions still
/// resolve their own bytecode (via their own CodeId), proving CodeId is
/// "sharable" (resolvable across executions) WITHOUT being de-duplicated.
/// `f1()=1, f2()=1, f1()=2, f2()=2`.
#[test]
fn gate15_two_instances_have_independent_environment_records() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert(
        "m.js",
        "let count = 0;\nexport function next() { return ++count; }\n",
    );
    loader.insert(
        "install.js",
        "import { next } from './m.js';\nif (!globalThis.__n) globalThis.__n = [];\nglobalThis.__n.push(next);\n",
    );
    let mut engine = engine();
    engine
        .run_module("install.js", &loader)
        .expect("instance 1");
    engine
        .run_module("install.js", &loader)
        .expect("instance 2");
    let result = engine
        .run(
            "var f1 = globalThis.__n[0]; var f2 = globalThis.__n[1];\
             String(f1()) + ',' + String(f2()) + ',' + String(f1()) + ',' + String(f2())",
        )
        .expect("call both");
    match data(&result.value) {
        ValueData::String(s) => assert_eq!(
            s.as_str(),
            "1,1,2,2",
            "two instances must have independent Environment Records"
        ),
        v => panic!("expected \"1,1,2,2\", got {v:?}"),
    }
}

/// gate 16: within ONE module instance, the function, generator, and its
/// continuation all carry the SAME ModuleInstanceId. The generator body reads
/// `import.meta` (resolved through `import_meta_objects`, keyed by
/// ModuleInstanceId) and calls a sibling function; after checkout/resume the
/// generator's `import.meta` is the SAME object another generator from the same
/// instance yields — proving the instance id propagates into generator state
/// and survives the resume boundary. `Object.is(meta1, meta2) === true`.
#[test]
fn gate16_one_instance_shares_id_across_function_generator_continuation() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert(
        "m.js",
        "function helper() { return 1; }\nexport function* gen() { yield helper(); yield import.meta; }\n",
    );
    loader.insert(
        "main.js",
        "import { gen } from './m.js';\nconst g1 = gen(); g1.next(); const a = g1.next().value;\nconst g2 = gen(); g2.next(); const b = g2.next().value;\nglobalThis.__same = (a === b);\n",
    );
    let mut engine = engine();
    engine.run_module("main.js", &loader).expect("graph");
    let result = engine.run("globalThis.__same").expect("read");
    match data(&result.value) {
        ValueData::Boolean(same) => assert!(
            same,
            "same-instance generators must resolve the same import.meta (shared ModuleInstanceId)"
        ),
        v => panic!("expected true, got {v:?}"),
    }
}

/// gate 17: a module generator that has ESCAPED its graph (the `run_module` is
/// over) is created and stepped from later Scripts, where no module graph is
/// active at all — `graph_slot` is `None` on every resume. It must still execute
/// correctly, resolving its bytecode by `CodeId` and mutating its captured
/// module-environment cell (`count`). The generator is created in one Script and
/// resumed in a SECOND Script, proving the suspended generator state survives
/// across executions with no active graph. `1,11` = (count→1, yield), then
/// (count+=10→11, yield).
#[test]
fn gate17_escaped_generator_resumes_with_no_graph_slot() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert(
        "m.js",
        "let count = 0;\nexport function* gen() { count += 1; yield count; count += 10; yield count; }\n",
    );
    loader.insert(
        "install.js",
        "import { gen } from './m.js';\nglobalThis.__gen = gen;\n",
    );
    let mut engine = engine();
    engine
        .run_module("install.js", &loader)
        .expect("install module (graph A now destroyed)");
    // Create the generator and take the first value in a graph-less Script.
    engine
        .run("globalThis.__g = globalThis.__gen(); globalThis.__a = globalThis.__g.next().value;")
        .expect("create + first next");
    // Resume the SAME generator in a separate Script — still no active graph.
    engine
        .run("globalThis.__b = globalThis.__g.next().value;")
        .expect("second next in a fresh graph-less Script");
    let result = engine
        .run("String(globalThis.__a) + ',' + String(globalThis.__b)")
        .expect("read");
    match data(&result.value) {
        ValueData::String(s) => assert_eq!(
            s.as_str(),
            "1,11",
            "escaped generator must resume via CodeId + captured cell with graph_slot = None"
        ),
        v => panic!("expected \"1,11\", got {v:?}"),
    }
}

/// gate 18 (P0 regression guard): a function from instance A, invoked WHILE
/// instance B's graph is active, must NOT alias A's identity to B's slot 0.
/// During `install2` (graph B), `globalThis.__next` (instance A's function,
/// whose instance mapping is gone) is called. Its `graph_slot` resolves to
/// `None` (A is not in B's mapping); it runs by `CodeId` on A's captured cell.
/// Observed: A's `count` and B's `count` increment independently (1,1); A's
/// `import.meta` and B's `import.meta` are distinct objects; calling A's `meta`
/// again returns the SAME object (stable, not aliased to B). Before the
/// `graph_slot: Option<usize>` fix, A would have been silently mapped to slot 0
/// of graph B, corrupting any host-graph lookup A made.
#[test]
fn gate18_cross_graph_call_does_not_alias_to_slot_zero() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert(
        "m.js",
        "let count = 0;\nexport function next() { return ++count; }\nexport function meta() { return import.meta; }\n",
    );
    loader.insert(
        "install1.js",
        "import { next, meta } from './m.js';\nglobalThis.__next = next;\nglobalThis.__meta = meta;\n",
    );
    loader.insert(
        "install2.js",
        "import { next, meta } from './m.js';\n\
         const crossNext = globalThis.__next();\n\
         const selfNext = next();\n\
         const crossMeta = globalThis.__meta();\n\
         const selfMeta = meta();\n\
         globalThis.__crossNext = crossNext;\n\
         globalThis.__selfNext = selfNext;\n\
         globalThis.__metaDistinct = (crossMeta !== selfMeta);\n\
         globalThis.__crossMetaStable = (globalThis.__meta() === crossMeta);\n",
    );
    let mut engine = engine();
    engine
        .run_module("install1.js", &loader)
        .expect("instance A");
    // install2 runs with graph B active and calls instance A's escaped functions
    // mid-execution — the exact cross-graph scenario.
    engine
        .run_module("install2.js", &loader)
        .expect("instance B");
    let result = engine
        .run(
            "String(globalThis.__crossNext) + ',' + String(globalThis.__selfNext) + ','\
             + String(globalThis.__metaDistinct) + ',' + String(globalThis.__crossMetaStable)",
        )
        .expect("read");
    match data(&result.value) {
        ValueData::String(s) => assert_eq!(
            s.as_str(),
            "1,1,true,true",
            "instance A called during graph B must stay isolated (no slot-0 aliasing)"
        ),
        v => panic!("expected \"1,1,true,true\", got {v:?}"),
    }
}

// ===== Stage 7A: private-brand isolation gates =====
//
// A private brand is engine/agent identity: it must be unique across every
// interpreter the engine creates, so `#x` of a class defined in one execution
// can never resolve against `#x` of a class defined in another. Before Stage
// 7A the brand counter lived on `Interpreter` and reset to 1 every `run` /
// `run_module`, so two structurally-identical classes in two executions shared
// a brand — and a private read on the wrong class's instance silently returned
// the other's value instead of throwing TypeError. Each gate observes the
// collision behaviorally via `read(other) { return other.#x; }`: cross-access
// throws TypeError iff the brands differ.

/// gate 19 (Stage 7A regression catcher): a class defined in Script A and a
/// structurally-identical class defined in Script B must get DISTINCT private
/// brands. `read` is A's method (carries A's brand, retained on the escaped
/// instance across executions); called with a B instance it reads `other.#x`
/// keyed by A's brand. Pre-fix both classes got brand 1 (each execution reset
/// the counter) so the lookup hit B's `#x` and returned 2; post-fix the
/// engine-wide counter gives B a different brand → key miss → TypeError.
#[test]
fn gate19_script_classes_in_distinct_executions_do_not_share_a_brand() {
    let mut engine = engine();
    engine
        .run("class A { #x = 1; read(other) { return other.#x; } }\nglobalThis.__a = new A();")
        .expect("Script A defines + escapes an A instance");
    engine
        .run("class B { #x = 2; }\nglobalThis.__b = new B();")
        .expect("Script B defines + escapes a B instance");
    let result = engine
        .run(
            "var threw = false;\n\
             try { globalThis.__a.read(globalThis.__b); } catch (e) { threw = (e instanceof TypeError); }\n\
             threw;",
        )
        .expect("cross-access Script");
    match data(&result.value) {
        ValueData::Boolean(b) => assert!(
            b,
            "Script A #x and Script B #x must not share a private brand (cross-access must throw TypeError)"
        ),
        v => panic!("expected Boolean(true), got {v:?}"),
    }
}

/// gate 20: a class defined inside a module graph and a class defined in a
/// later Script must not share a brand. The module execution and the Script
/// execution use different interpreters; pre-fix both reset the counter to 1
/// and the brands collided. `install` runs in the module execution and escapes
/// an A instance; the Script escapes a B instance; a final Script's cross-access
/// must throw TypeError.
#[test]
fn gate20_module_class_and_script_class_do_not_share_a_brand() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert(
        "m.js",
        "export function install() {\n  class A { #x = 1; read(other) { return other.#x; } }\n  globalThis.__a = new A();\n}\n",
    );
    loader.insert("main.js", "import { install } from './m.js';\ninstall();\n");
    let mut engine = engine();
    engine.run_module("main.js", &loader).expect("module graph");
    engine
        .run("class B { #x = 2; }\nglobalThis.__b = new B();")
        .expect("Script B");
    let result = engine
        .run(
            "var threw = false;\n\
             try { globalThis.__a.read(globalThis.__b); } catch (e) { threw = (e instanceof TypeError); }\n\
             threw;",
        )
        .expect("cross-access Script");
    match data(&result.value) {
        ValueData::Boolean(b) => assert!(
            b,
            "module class #x and Script class #x must not share a private brand"
        ),
        v => panic!("expected Boolean(true), got {v:?}"),
    }
}

/// gate 21: within ONE execution, each evaluation of a class expression
/// allocates a fresh brand (the engine-wide counter still increments within an
/// execution). A factory returning a class, called twice, yields two classes
/// whose `#x` do not collide. This guards against any accidental seeding that
/// would make same-execution classes share a brand.
#[test]
fn gate21_repeated_class_expression_keeps_distinct_brands() {
    let mut engine = engine();
    let result = engine.run(
        "function make() {\n  return class { #x = 1; read(other) { return other.#x; } };\n}\n\
         const A = make();\nconst B = make();\n\
         const a = new A();\nconst b = new B();\n\
         var threw = false;\n\
         try { a.read(b); } catch (e) { threw = (e instanceof TypeError); }\n\
         threw;",
    );
    let result = result.expect("factory Script");
    match data(&result.value) {
        ValueData::Boolean(b) => assert!(
            b,
            "two evaluations of a class expression must get distinct private brands"
        ),
        v => panic!("expected Boolean(true), got {v:?}"),
    }
}

/// gate 22: a class created by `eval` and a class created by a later Script
/// must not share a brand. The eval-compiled class escapes an A instance; the
/// Script escapes a B instance; the cross-access must throw TypeError. Pre-fix
/// the eval execution and the Script execution both started the counter at 1.
#[test]
fn gate22_eval_class_and_script_class_do_not_share_a_brand() {
    let mut engine = engine();
    engine
        .run(
            "var A = eval('(class { #x = 1; read(other) { return other.#x; } })');\n\
             globalThis.__a = new A();",
        )
        .expect("eval creates + escapes an A instance");
    engine
        .run("class B { #x = 2; }\nglobalThis.__b = new B();")
        .expect("Script B");
    let result = engine
        .run(
            "var threw = false;\n\
             try { globalThis.__a.read(globalThis.__b); } catch (e) { threw = (e instanceof TypeError); }\n\
             threw;",
        )
        .expect("cross-access Script");
    match data(&result.value) {
        ValueData::Boolean(b) => assert!(
            b,
            "eval class #x and Script class #x must not share a private brand"
        ),
        v => panic!("expected Boolean(true), got {v:?}"),
    }
}

/// gate 23: accessing a private member on a receiver that does not have it
/// throws TypeError. A plain object `{}` has no private elements, so `a.read({})`
/// (reading A's `#x` brand on it) is a key miss → TypeError. A basic guard that
/// the brand migration did not break private-access error handling.
#[test]
fn gate23_private_access_on_wrong_receiver_throws_type_error() {
    let mut engine = engine();
    let result = engine.run(
        "class A { #x = 1; read(other) { return other.#x; } }\n\
         const a = new A();\n\
         var threw = false;\n\
         try { a.read({}); } catch (e) { threw = (e instanceof TypeError); }\n\
         threw;",
    );
    let result = result.expect("wrong-receiver Script");
    match data(&result.value) {
        ValueData::Boolean(b) => assert!(
            b,
            "private access on a receiver lacking the field must throw TypeError"
        ),
        v => panic!("expected Boolean(true), got {v:?}"),
    }
}

// ===== Stage 7B: import.meta cross-execution identity gates =====
//
// `import.meta` is keyed by ModuleInstanceId and now lives in the engine-
// spanning PersistentVmState, so the object materialized during a module
// execution stays identical when the module's escaped function/generator reads
// it again from a LATER execution (after the original graph is gone). Pre-7B
// the map was per-Interpreter, so a later execution re-materialized a fresh
// object and `===` broke.

/// gate 24 (Stage 7B regression catcher): the `import.meta` object read during
/// the module execution (`__meta`) and the one read by re-calling the escaped
/// `meta` function from a graph-less Script must be STRICTLY EQUAL. The install
/// module's graph is destroyed before the Script runs, so the second read
/// happens on a fresh interpreter. Pre-7B its per-execution map was empty → a
/// brand-new object → not `===`.
#[test]
fn gate24_import_meta_identity_survives_graph_destruction() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert("m.js", "export function meta() { return import.meta; }\n");
    loader.insert(
        "install.js",
        "import { meta } from './m.js';\n\
         globalThis.__meta = meta();\n\
         globalThis.__metaFn = meta;\n",
    );
    let mut engine = engine();
    engine
        .run_module("install.js", &loader)
        .expect("install (graph now destroyed)");
    let result = engine
        .run("globalThis.__meta === globalThis.__metaFn()")
        .expect("re-read from a graph-less Script");
    match data(&result.value) {
        ValueData::Boolean(b) => assert!(
            b,
            "import.meta must keep identity after its graph is destroyed (escaped fn re-read)"
        ),
        v => panic!("expected Boolean(true), got {v:?}"),
    }
}

/// gate 25: an escaped module generator that yields `import.meta` is created
/// and stepped across TWO graph-less Scripts (fresh interpreter each). Both
/// yields must produce the SAME object. The generator's `import.meta` is keyed
/// by its module instance id; the second yield (a later execution) must hit the
/// engine-spanning cache rather than re-materialize. Pre-7B the two yields ran
/// on different per-execution maps → different objects.
#[test]
fn gate25_import_meta_stable_across_generator_resume_in_later_script() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert(
        "m.js",
        "export function* gen() { yield import.meta; yield import.meta; }\n",
    );
    loader.insert(
        "install.js",
        "import { gen } from './m.js';\nglobalThis.__gen = gen;\n",
    );
    let mut engine = engine();
    engine
        .run_module("install.js", &loader)
        .expect("install (graph now destroyed)");
    engine
        .run(
            "globalThis.__g = globalThis.__gen();\n\
             globalThis.__a = globalThis.__g.next().value;",
        )
        .expect("create + first yield (Script 1)");
    engine
        .run("globalThis.__b = globalThis.__g.next().value;")
        .expect("second yield (Script 2, fresh interpreter)");
    let result = engine
        .run("globalThis.__a === globalThis.__b")
        .expect("compare");
    match data(&result.value) {
        ValueData::Boolean(b) => assert!(
            b,
            "generator import.meta must stay identical across yields in separate executions"
        ),
        v => panic!("expected Boolean(true), got {v:?}"),
    }
}

/// gate 26: two instantiations of the same entry (two `run_module`) get
/// DISTINCT `import.meta` objects — each instantiation allocates a fresh
/// ModuleInstanceId (Stage 6), so each caches its own object. Guards against
/// the migration accidentally keying on something shared (CodeId/graph).
#[test]
fn gate26_two_instances_have_distinct_import_meta() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert("m.js", "export function meta() { return import.meta; }\n");
    loader.insert(
        "install.js",
        "import { meta } from './m.js';\n\
         if (!globalThis.__metas) globalThis.__metas = [];\n\
         globalThis.__metas.push(meta());\n",
    );
    let mut engine = engine();
    engine
        .run_module("install.js", &loader)
        .expect("instance 1");
    engine
        .run_module("install.js", &loader)
        .expect("instance 2");
    let result = engine
        .run("globalThis.__metas[0] !== globalThis.__metas[1]")
        .expect("compare");
    match data(&result.value) {
        ValueData::Boolean(b) => assert!(
            b,
            "two module instances must have distinct import.meta objects"
        ),
        v => panic!("expected Boolean(true), got {v:?}"),
    }
}

/// gate 27: within ONE module instance, `import.meta` is identical before and
/// after a top-level `await`. The TLA suspends and resumes the same instance,
/// so both reads hit the same cache entry. The TLA lives in a dependency module
/// imported by a plain entry.
#[test]
fn gate27_import_meta_identical_across_top_level_await() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert(
        "tla.js",
        "globalThis.__before = import.meta;\n\
         await Promise.resolve(1);\n\
         globalThis.__after = import.meta;\n",
    );
    loader.insert("main.js", "import './tla.js';\n");
    let mut engine = engine();
    engine
        .run_module("main.js", &loader)
        .expect("graph (TLA resolved)");
    let result = engine
        .run("globalThis.__before === globalThis.__after")
        .expect("compare");
    match data(&result.value) {
        ValueData::Boolean(b) => assert!(
            b,
            "import.meta must be identical before and after a top-level await"
        ),
        v => panic!("expected Boolean(true), got {v:?}"),
    }
}

/// gate 28: `import.meta` is an ordinary object with a NULL prototype (per
/// ECMA-262 GetModuleNamespace / module meta semantics). `Object.getPrototypeOf`
/// must return `null`.
#[test]
fn gate28_import_meta_has_null_prototype() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert(
        "m.js",
        "export const protoIsNull = Object.getPrototypeOf(import.meta) === null;\n",
    );
    loader.insert(
        "main.js",
        "import { protoIsNull } from './m.js';\nprotoIsNull;\n",
    );
    let mut engine = engine();
    let result = engine.run_module("main.js", &loader).expect("graph");
    match data(&result.value) {
        ValueData::Boolean(b) => assert!(b, "import.meta must have a null prototype"),
        v => panic!("expected Boolean(true), got {v:?}"),
    }
}

// ===== Stage 7C: RealmId + per-realm template-cache gates =====

/// gate 30 (Stage 7C): within ONE realm and ONE compilation, the same template
/// site executed twice MUST return the identical frozen object. Adding
/// `RealmId` to the cache key and widening `function_id` to `u32` must not
/// break same-realm, same-site dedup. `once()` wraps a single `` `v` ``
/// literal so both calls hit the same `(RealmId, CodeId, function_id, site)`
/// key.
#[test]
fn gate30_same_realm_same_script_site_repeated_identical() {
    let mut engine = engine();
    let result = engine
        .run(
            "function tag(s) { return s; }\nfunction once() { return tag`v`; }\nconst a = once();\nconst b = once();\na === b;\n",
        )
        .expect("script");
    match data(&result.value) {
        ValueData::Boolean(b) => assert!(
            b,
            "same site repeated in one realm must return the identical template"
        ),
        v => panic!("expected Boolean(true), got {v:?}"),
    }
}

/// gate 31 (Stage 7C): two DISTINCT template sites in one realm/compilation
/// MUST yield distinct objects. `` `x` `` and `` `y` `` are two sites (operands
/// 0 and 1) in the same Script body (same `function_id`), same RealmId/CodeId;
/// only `site` differs, so the keys differ.
#[test]
fn gate31_same_realm_two_distinct_sites_distinct() {
    let mut engine = engine();
    let result = engine
        .run("function tag(s) { return s; }\nconst a = tag`x`;\nconst b = tag`y`;\na !== b;\n")
        .expect("script");
    match data(&result.value) {
        ValueData::Boolean(b) => assert!(b, "two distinct sites must yield distinct templates"),
        v => panic!("expected Boolean(true), got {v:?}"),
    }
}

/// gate 32 (Stage 7C): two `eval` compilations of the SAME source get DISTINCT
/// `CodeId`s, so their template objects (same realm, same textual site) MUST
/// differ — the `CodeId` component of the key keeps per-compilation templates
/// isolated. Without `CodeId` in the key both evals would resolve one shared
/// object.
#[test]
fn gate32_two_evals_same_source_distinct_templates() {
    let mut engine = engine();
    let result = engine
        .run(
            "function tag(s) { return s; }\nglobalThis.__a = eval(\"tag`x`\");\nglobalThis.__b = eval(\"tag`x`\");\nglobalThis.__a !== globalThis.__b;\n",
        )
        .expect("script");
    match data(&result.value) {
        ValueData::Boolean(b) => assert!(
            b,
            "two eval compilations of the same source must yield distinct templates"
        ),
        v => panic!("expected Boolean(true), got {v:?}"),
    }
}

/// gate 33 (Stage 7C core — the RealmId regression catcher): two realms sharing
/// ONE `PersistentVmState` and ONE `CodeId` MUST get distinct template objects
/// for the same call site. Drop `RealmId` from the cache key and both realms
/// key on `(CodeId, function_id, site)` → the second realm's
/// `GetTemplateObject` returns the FIRST realm's frozen object (a cross-realm
/// leak, violating ECMA-262 13.2.8.5's per-realm cache).
///
/// Built at the interpreter level so both realms can share a `CodeId`: the
/// bytecode is compiled + registered ONCE, then run in two separate realms
/// (each with its own `RealmId`) via `run_registered_code` (which resolves the
/// module from the shared store by id alone — no competing `module` argument).
/// The realms share the `PersistentVmState` (and thus the template cache); ONLY
/// `RealmId` distinguishes the two executions — so this gate fails the moment
/// `RealmId` is removed from the key.
#[test]
fn gate33_two_realms_same_codeid_template_objects_differ() {
    // Shared engine state across both realms (the template cache lives here).
    let shared = Rc::new(RefCell::new(PersistentVmState::new()));
    let realm_a = shared.borrow_mut().allocate_realm_id().expect("realm A id");
    let realm_b = shared.borrow_mut().allocate_realm_id().expect("realm B id");
    assert_ne!(realm_a, realm_b, "two realms must get distinct ids");

    // Compile + register ONCE → one CodeId shared by both realms. From here on
    // the registered id is the ONLY bytecode identity anyone holds: each realm
    // runs it via `run_registered_code`, which resolves the module from the
    // shared store (no `module` argument to disagree with the id). The script's
    // completion value IS the template object (the tag returns its template
    // arg), so no globalThis plumbing is needed.
    let src = "(function (s) { return s; })`x`";
    let module = Rc::new(
        js_bytecode::compile_program(&js_parser::parse(src).expect("parse")).expect("compile"),
    );
    let code_id = shared.borrow_mut().register_code(module).expect("register");
    // `module` is now moved into the shared store; from here the registered id
    // is the ONLY bytecode identity anyone holds.

    // Realm A.
    let mut interp_a = Interpreter::new(RealmContext::fresh(realm_a), shared.clone());
    let template_a = interp_a.run_registered_code(code_id).expect("run realm A");

    // Realm B — same CodeId, same site; only RealmId differs.
    let mut interp_b = Interpreter::new(RealmContext::fresh(realm_b), shared.clone());
    let template_b = interp_b.run_registered_code(code_id).expect("run realm B");

    // The two template objects MUST be distinct frozen objects (one per realm).
    // Compare by object-handle pointer identity: without `RealmId` in the key,
    // both realms would resolve the SAME cached handle → `ptr_eq` true → this
    // assertion would fail. That is exactly the regression this gate catches.
    match (template_a.data(), template_b.data()) {
        (ValueData::Object(a), ValueData::Object(b)) => assert!(
            !js_runtime::gc::Gc::ptr_eq(a, b),
            "template objects for the same CodeId+site in two realms must be distinct"
        ),
        other => panic!("expected two template Objects, got {other:?}"),
    }
}
