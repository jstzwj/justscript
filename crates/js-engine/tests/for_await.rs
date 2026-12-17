//! Permanent regression tests for `for await...of` / async iteration
//! (Stage 9A). These pin the contracts the runtime-phase conformance tests
//! exercise, and each MUST fail when the async lowering is removed (the
//! compiler fell back to synchronous `for...of`):
//!
//! - `Symbol.asyncIterator` is preferred over `Symbol.iterator`; a sync
//!   iterable is still accepted via the async-from-sync path.
//! - the iterator result's `done` is observed before `value` (so a truthy
//!   `done` short-circuits the value read), and the `next()` result is
//!   validated to be an object.
//! - `break` / `return` / a body `throw` enter the asynchronous close path
//!   (`return()` is called and its result awaited), and a body throw rejects
//!   the surrounding async function (catchable by an enclosing `try/catch`).
//! - a rejection from `next()` (or the awaited value) is injected at the
//!   `for await` suspend point and is catchable by a `try/catch` around the
//!   loop — not swallowed into a silent resolution.
//! - each iteration gets a fresh lexical binding (per-iteration closures
//!   capture distinct values), and destructuring targets bind correctly.
//!
//! The harness machinery (`$DONE`) drains the microtask queue, so each test
//! drives the async function to completion inside `engine.execute`.

use js_engine::{Engine, EngineConfig, ExecutionMode, ExecutionOutcome, MemoryModuleLoader};
use js_runtime::value::ValueData;

/// Run a script whose async work calls `$DONE()` on success or `$DONE(error)`
/// on failure. Returns `true` only when the async test completed without
/// reporting an error (the contract holds).
fn async_pass(src: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    engine.execute(src);
    engine.test262_done_called() && engine.test262_done_error().is_none()
}

/// Run a module (top-level `await` allowed) whose body's final expression is
/// the test's boolean verdict. Returns `true` only when the module evaluated to
/// `true` — used to exercise the TOP-LEVEL module for-await close path that
/// async-function tests cannot reach (P0: a top-level AsyncIterClose must carry
/// its await-site so the module resume routes completion precedence).
fn module_pass(entry: &str, modules: &[(&str, &str)]) -> bool {
    let mut loader = MemoryModuleLoader::new();
    for (name, src) in modules {
        loader.insert((*name).to_string(), (*src).to_string());
    }
    let mut engine = Engine::new(EngineConfig {
        mode: ExecutionMode::Interpret,
        ..EngineConfig::default()
    });
    engine.install_test262_harness();
    match engine.run_module(entry, &loader) {
        Ok(result) => matches!(result.value.data(), ValueData::Boolean(true)),
        Err(_) => false,
    }
}

/// `Symbol.asyncIterator` wins over `Symbol.iterator` for `for await`. The
/// loop must consume the ASYNC iterator (whose `next` returns a Promise) and
/// not the sync one. Removing the async lowering makes the loop call the sync
/// `@@iterator` and the assertion fails.
#[test]
fn async_iterator_wins_over_sync_iterator() {
    assert!(async_pass(
        "async function f() {\n\
         \x20\x20let log = [];\n\
         \x20\x20const obj = {\n\
         \x20\x20\x20\x20[Symbol.iterator]() { throw new Test262Error('used sync iterator'); },\n\
         \x20\x20\x20\x20[Symbol.asyncIterator]() {\n\
         \x20\x20\x20\x20\x20\x20return { i: 0, next() { return Promise.resolve({ value: this.i++, done: this.i > 2 }); } };\n\
         \x20\x20\x20\x20}\n\
         \x20\x20};\n\
         \x20\x20for await (const x of obj) log.push(x);\n\
         \x20\x20assert.compareArray(log, [0, 1]);\n\
         }\n\
         f().then($DONE, $DONE);"
    ));
}

/// A plain sync iterable (only `Symbol.iterator`) is accepted via the
/// async-from-sync path: `for await (x of [1,2,3])` yields the raw values
/// 1, 2, 3 (the wrapped value is unwrapped before binding).
#[test]
fn sync_iterable_async_from_sync_unwraps_values() {
    assert!(async_pass(
        "async function f() {\n\
         \x20\x20const out = [];\n\
         \x20\x20for await (const x of [1, 2, 3]) out.push(x);\n\
         \x20\x20assert.compareArray(out, [1, 2, 3]);\n\
         }\n\
         f().then($DONE, $DONE);"
    ));
}

/// `done` is read before `value`: a result with a truthy `done` and a throwing
/// `value` getter must NOT invoke the getter (the loop exits cleanly). This
/// pins the IteratorComplete-before-IteratorValue ordering.
#[test]
fn done_is_read_before_value() {
    assert!(async_pass(
        "async function f() {\n\
         \x20\x20let valueGet = 0;\n\
         \x20\x20const iter = {\n\
         \x20\x20\x20\x20[Symbol.asyncIterator]() {\n\
         \x20\x20\x20\x20\x20\x20return {\n\
         \x20\x20\x20\x20\x20\x20\x20\x20next() {\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20return Promise.resolve({ get value() { valueGet++; throw new Test262Error('value read'); }, done: true });\n\
         \x20\x20\x20\x20\x20\x20\x20\x20},\n\
         \x20\x20\x20\x20\x20\x20};\n\
         \x20\x20\x20\x20}\n\
         \x20\x20};\n\
         \x20\x20for await (const x of iter) { throw new Test262Error('body ran'); }\n\
         \x20\x20assert.sameValue(valueGet, 0, 'value getter not read when done');\n\
         }\n\
         f().then($DONE, $DONE);"
    ));
}

/// A non-object `next()` result rejects the async function with a TypeError
/// (the awaited result is validated to be an object).
#[test]
fn non_object_next_result_rejects_with_typeerror() {
    assert!(async_pass(
        "async function f() {\n\
         \x20\x20const iter = { [Symbol.asyncIterator]() { return { next() { return Promise.resolve(42); } }; } };\n\
         \x20\x20try { for await (const x of iter) {} throw new Test262Error('did not reject'); }\n\
         \x20\x20catch (e) { assert.sameValue(e.constructor, TypeError); }\n\
         }\n\
         f().then($DONE, $DONE);"
    ));
}

/// `break` enters the async close path: `return()` is called exactly once and
/// its (awaited) result is observed. Without the async lowering the sync
/// `IterClose` would call `return()` without awaiting, but the call still
/// happens — pin it via a side-effecting `return`.
#[test]
fn break_closes_async_iterator() {
    assert!(async_pass(
        "var closed = 0;\n\
         async function f() {\n\
         \x20\x20const iter = {\n\
         \x20\x20\x20\x20[Symbol.asyncIterator]() {\n\
         \x20\x20\x20\x20\x20\x20return {\n\
         \x20\x20\x20\x20\x20\x20\x20\x20i: 0,\n\
         \x20\x20\x20\x20\x20\x20\x20\x20next() { return Promise.resolve({ value: this.i++, done: false }); },\n\
         \x20\x20\x20\x20\x20\x20\x20\x20return() { closed++; return Promise.resolve({ done: true }); },\n\
         \x20\x20\x20\x20\x20\x20};\n\
         \x20\x20\x20\x20}\n\
         \x20\x20};\n\
         \x20\x20for await (const x of iter) { break; }\n\
         \x20\x20assert.sameValue(closed, 1, 'return() called on break');\n\
         }\n\
         f().then($DONE, $DONE);"
    ));
}

/// A `throw` in the loop body rejects the async function (propagates) AND
/// closes the iterator. The thrown constructor is preserved.
#[test]
fn body_throw_propagates_and_closes() {
    assert!(async_pass(
        "var closed = 0;\n\
         async function f() {\n\
         \x20\x20const iter = {\n\
         \x20\x20\x20\x20[Symbol.asyncIterator]() {\n\
         \x20\x20\x20\x20\x20\x20return {\n\
         \x20\x20\x20\x20\x20\x20\x20\x20i: 0,\n\
         \x20\x20\x20\x20\x20\x20\x20\x20next() { return Promise.resolve({ value: this.i++, done: false }); },\n\
         \x20\x20\x20\x20\x20\x20\x20\x20return() { closed++; return Promise.resolve({ done: true }); },\n\
         \x20\x20\x20\x20\x20\x20};\n\
         \x20\x20\x20\x20}\n\
         \x20\x20};\n\
         \x20\x20for await (const x of iter) { throw new TypeError('boom'); }\n\
         }\n\
         f().then(_ => { throw new Test262Error('expected rejection'); }, e => {\n\
         \x20\x20assert.sameValue(e.constructor, TypeError);\n\
         \x20\x20assert.sameValue(closed, 1, 'iterator closed on body throw');\n\
         }).then($DONE, $DONE);"
    ));
}

/// A rejection from `next()` is injected at the `for await` suspend point and
/// is catchable by a `try/catch` wrapping the loop (not swallowed).
#[test]
fn next_rejection_catchable_around_loop() {
    assert!(async_pass(
        "async function f() {\n\
         \x20\x20const iter = {\n\
         \x20\x20\x20\x20[Symbol.asyncIterator]() {\n\
         \x20\x20\x20\x20\x20\x20return { next() { return Promise.reject('reject-at-next'); } };\n\
         \x20\x20\x20\x20}\n\
         \x20\x20};\n\
         \x20\x20let caught = null;\n\
         \x20\x20try { for await (const x of iter) { throw new Test262Error('body ran'); } }\n\
         \x20\x20catch (e) { caught = e; }\n\
         \x20\x20assert.sameValue(caught, 'reject-at-next');\n\
         }\n\
         f().then($DONE, $DONE);"
    ));
}

/// Each iteration gets a FRESH lexical binding: closures pushed inside the
/// body capture distinct per-iteration values (not a shared cell). Removing
/// the per-iteration cell renewal would make all closures capture the last
/// value.
#[test]
fn fresh_binding_per_iteration() {
    assert!(async_pass(
        "async function f() {\n\
         \x20\x20const fns = [];\n\
         \x20\x20for await (const x of [1, 2, 3]) fns.push(() => x);\n\
         \x20\x20assert.compareArray(fns.map(g => g()), [1, 2, 3]);\n\
         }\n\
         f().then($DONE, $DONE);"
    ));
}

/// A destructuring target binds the iteration value correctly, and the loop
/// runs the expected number of times.
#[test]
fn destructuring_target_binds_value() {
    assert!(async_pass(
        "async function f() {\n\
         \x20\x20let count = 0;\n\
         \x20\x20for await (const { a, b } of [{ a: 1, b: 2 }, { a: 3, b: 4 }]) {\n\
         \x20\x20\x20\x20assert.sameValue(a + b, [3, 7][count]);\n\
         \x20\x20\x20\x20count++;\n\
         \x20\x20}\n\
         \x20\x20assert.sameValue(count, 2);\n\
         }\n\
         f().then($DONE, $DONE);"
    ));
}

/// `for await` runs inside an async generator too (the await suspends the
/// generator correctly), producing the yielded values.
#[test]
fn for_await_inside_async_generator() {
    assert!(async_pass(
        "async function* g() {\n\
         \x20\x20for await (const x of [10, 20]) yield x * 2;\n\
         }\n\
         async function f() {\n\
         \x20\x20const out = [];\n\
         \x20\x20for await (const y of g()) out.push(y);\n\
         \x20\x20assert.compareArray(out, [20, 40]);\n\
         }\n\
         f().then($DONE, $DONE);"
    ));
}

/// A settled (already-resolved) Promise from `next()` still suspends through a
/// Promise job — the body runs in a later microtask, observable as the loop
/// body running AFTER the synchronous setup completes (the contract: every
/// `for await` await goes through the job queue, never inline).
#[test]
fn settled_promise_next_still_defers_body() {
    assert!(async_pass(
        "var order = [];\n\
         async function f() {\n\
         \x20\x20order.push('pre');\n\
         \x20\x20for await (const x of [Promise.resolve(1)]) order.push('body');\n\
         \x20\x20order.push('post');\n\
         }\n\
         const p = f();\n\
         order.push('sync-end');\n\
         // f() resolves only after the for-await completes, so 'body'/'post' are\n\
         // in `order` by the time the assertion runs. The contract being pinned:\n\
         // the body was DEFERRED past the synchronous tail ('sync-end'), proving\n\
         \x20\x20// the settled Promise still suspended through a job.\n\
         p.then(() => {\n\
         \x20\x20assert(order.indexOf('sync-end') < order.indexOf('body'), 'body deferred past sync end');\n\
         \x20\x20assert.compareArray(order, ['pre', 'sync-end', 'body', 'post']);\n\
         }).then($DONE, $DONE);"
    ));
}

// ---- Stage 9A.1: Async-from-Sync adapter + close completion precedence ----

/// A body `throw` wins over a rejected `return()` during the async close: the
/// `observed` exception is the ORIGINAL thrown object, not the close rejection.
/// This pins the P0 fix (AsyncIteratorClose: a throw completion always wins) —
/// before the fix the close rejection was injected at the await site and
/// clobbered the in-flight body throw.
#[test]
fn body_throw_beats_rejected_close() {
    assert!(async_pass(
        "var original = { tag: 'original' };\n\
         var closeErr = { tag: 'closeErr' };\n\
         var observed = null;\n\
         async function f() {\n\
         \x20\x20const iter = {\n\
         \x20\x20\x20\x20[Symbol.asyncIterator]() {\n\
         \x20\x20\x20\x20\x20\x20return {\n\
         \x20\x20\x20\x20\x20\x20\x20\x20i: 0,\n\
         \x20\x20\x20\x20\x20\x20\x20\x20next() { return Promise.resolve({ value: this.i++, done: false }); },\n\
         \x20\x20\x20\x20\x20\x20\x20\x20return() { return Promise.reject(closeErr); },\n\
         \x20\x20\x20\x20\x20\x20};\n\
         \x20\x20\x20\x20}\n\
         \x20\x20};\n\
         \x20\x20try { for await (const x of iter) { throw original; } }\n\
         \x20\x20catch (e) { observed = e; }\n\
         \x20\x20assert.sameValue(observed, original, 'original body throw wins over rejected close');\n\
         }\n\
         f().then($DONE, $DONE);"
    ));
}

/// A `break` (or `return`) lets the close rejection propagate — the close
/// error overrides a normal/return completion (only a body THROW suppresses
/// it). Both `break` and `return` are pinned.
#[test]
fn break_and_return_propagate_rejected_close() {
    assert!(async_pass(
        "var closeErr = { tag: 'closeErr' };\n\
         var breakObserved = null, returnObserved = null;\n\
         function makeIter() {\n\
         \x20\x20return {\n\
         \x20\x20\x20\x20[Symbol.asyncIterator]() {\n\
         \x20\x20\x20\x20\x20\x20return {\n\
         \x20\x20\x20\x20\x20\x20\x20\x20i: 0,\n\
         \x20\x20\x20\x20\x20\x20\x20\x20next() { return Promise.resolve({ value: this.i++, done: false }); },\n\
         \x20\x20\x20\x20\x20\x20\x20\x20return() { return Promise.reject(closeErr); },\n\
         \x20\x20\x20\x20\x20\x20};\n\
         \x20\x20\x20\x20}\n\
         \x20\x20};\n\
         }\n\
         async function f() {\n\
         \x20\x20try { for await (const x of makeIter()) { break; } }\n\
         \x20\x20catch (e) { breakObserved = e; }\n\
         \x20\x20async function g() { for await (const x of makeIter()) { return 1; } }\n\
         \x20\x20try { await g(); }\n\
         \x20\x20catch (e) { returnObserved = e; }\n\
         \x20\x20assert.sameValue(breakObserved, closeErr, 'break propagates close rejection');\n\
         \x20\x20assert.sameValue(returnObserved, closeErr, 'return propagates close rejection');\n\
         }\n\
         f().then($DONE, $DONE);"
    ));
}

/// Async-from-Sync value unwrap: when an iteration value is a Promise whose
/// `constructor` getter throws, `AsyncFromSyncIteratorContinuation`'s
/// `PromiseResolve` is abrupt and rejects the next-result promise
/// (IfAbruptRejectPromise). The rejection surfaces at the `for await` await
/// site and is catchable. This pins the shared `PromiseResolve` reading
/// `value.constructor` (the microtask-precision contract).
#[test]
fn async_from_sync_value_constructor_getter_throws() {
    assert!(async_pass(
        "async function f() {\n\
         \x20\x20var p = Promise.resolve(0);\n\
         \x20\x20Object.defineProperty(p, 'constructor', { get() { throw new Test262Error('ctor'); } });\n\
         \x20\x20var caught = null;\n\
         \x20\x20try { for await (var x of [p]) {} }\n\
         \x20\x20catch (e) { caught = e; }\n\
         \x20\x20assert.sameValue(caught.constructor, Test262Error, 'constructor-getter rejection is catchable');\n\
         }\n\
         f().then($DONE, $DONE);"
    ));
}

/// `PromiseResolve` reads `value.constructor` observably. A `for await` over a
/// sync iterable holding a Promise must therefore perform the spec's
/// constructor lookups: one inside `AsyncFromSyncIteratorContinuation`
/// (PromiseResolve of the value) and one for the body's `await` of the
/// next-result Promise — per iteration with a Promise value, plus the final
/// done-iteration's await lookup. This pins that the engine does NOT short-
/// circuit PromiseResolve for a same-species Promise (the root cause of the
/// microtask-precision failures).
#[test]
fn promise_resolve_reads_constructor_during_for_await() {
    assert!(async_pass(
        "var lookups = 0;\n\
         async function f() {\n\
         \x20\x20// Let f().then attach first: SpeciesConstructor also reads constructor.\n\
         \x20\x20await 0;\n\
         \x20\x20var p = Promise.resolve(0);\n\
         \x20\x20Object.defineProperty(Promise.prototype, 'constructor', {\n\
         \x20\x20\x20\x20get() { lookups++; return Promise; },\n\
         \x20\x20\x20\x20configurable: true,\n\
         \x20\x20});\n\
         \x20\x20for await (var x of [p]) {}\n\
         \x20\x20// [p]: one Promise value iteration → 2 lookups (continuation + await);\n\
         \x20\x20// the done iteration's value is undefined (0 lookups) but its next-\n\
         \x20\x20// result is still awaited → 1 lookup. Total 3.\n\
         \x20\x20assert.sameValue(lookups, 3, 'PromiseResolve constructor lookups');\n\
         }\n\
         f().then($DONE, $DONE);"
    ));
}

/// A sync iterator whose `return()` yields `{ value: <rejected promise>,
/// done: true }`. Per ECMA-262 27.1.5.4 the continuation ALWAYS reads `value`
/// (IteratorValue) and `PromiseResolve`s it — even when `done` is true — so the
/// rejected value wrapper rejects the return() promise (with `done` true,
/// `onRejected` is undefined, so the rejection stands rather than closing). The
/// for-await `break` close (a non-throw completion) then PROPAGATES that
/// rejection, catchable by an enclosing `try/catch` with the original identity.
/// This pins that a rejected value inside a done close result IS awaited and
/// propagated (NOT ignored), matching the spec's "value is always read" rule —
/// the inverse of the old buggy short-circuit that skipped value when done.
#[test]
fn done_close_result_propagates_rejected_value() {
    assert!(async_pass(
        "var closed = 0;\n\
         async function f() {\n\
         \x20\x20const iter = {\n\
         \x20\x20\x20\x20[Symbol.iterator]() {\n\
         \x20\x20\x20\x20\x20\x20return {\n\
         \x20\x20\x20\x20\x20\x20\x20\x20i: 0,\n\
         \x20\x20\x20\x20\x20\x20\x20\x20next() { return { value: this.i++, done: this.i > 1 }; },\n\
         \x20\x20\x20\x20\x20\x20\x20\x20return() { closed++; return { value: Promise.reject(new Test262Error('propagated')), done: true }; },\n\
         \x20\x20\x20\x20\x20\x20};\n\
         \x20\x20\x20\x20}\n\
         \x20\x20};\n\
         \x20\x20var caught = null;\n\
         \x20\x20try { for await (const x of iter) { break; } } catch (e) { caught = e; }\n\
         \x20\x20assert.sameValue(closed, 1, 'return() called on break');\n\
         \x20\x20assert.sameValue(caught !== null, true, 'rejected value propagates through close');\n\
         \x20\x20assert.sameValue(caught.message, 'propagated', 'rejection preserves identity');\n\
         }\n\
         f().then($DONE, $DONE);"
    ));
}

// ============================================================================
// Stage 9A.2 permanent gates — top-level module close (P0), the spec-conformant
// Async-from-Sync continuation (P1#1), and per-realm Promise prototype (P1#2).
// ============================================================================

/// TOP-LEVEL module `for await` close (P0). A top-level AsyncIterClose must
/// carry its await-site so the module resume path (`resume_module_in_graph`)
/// routes completion precedence through the SAME shared `route_await_completion`
/// as an async-function close — not drop the site and treat the settled result
/// as an ordinary await (the bug: a rejected/non-object `return()` overrode an
/// in-flight body throw, and a fulfilled non-object was not validated). Covers
/// all four crossings of {body-throw, break} × {rejected, non-object} close.
#[test]
fn top_level_module_close_completion_precedence() {
    assert!(module_pass(
        "entry.js",
        &[(
            "entry.js",
            // A native async iterator whose `return()` is configurable per case.
            "function mkIter(returnFactory) {\n\
             \x20\x20return {\n\
             \x20\x20\x20\x20[Symbol.asyncIterator]() {\n\
             \x20\x20\x20\x20\x20\x20return {\n\
             \x20\x20\x20\x20\x20\x20\x20\x20i: 0,\n\
             \x20\x20\x20\x20\x20\x20\x20\x20next() { return Promise.resolve({ value: this.i++, done: this.i > 2 }); },\n\
             \x20\x20\x20\x20\x20\x20\x20\x20return() { return returnFactory(); },\n\
             \x20\x20\x20\x20\x20\x20};\n\
             \x20\x20\x20\x20}\n\
             \x20\x20};\n\
             }\n\
             \x20let r = true;\n\
             \x20// body throw + rejected close → ORIGINAL throw wins (close suppressed).\n\
             \x20{ let e = null;\n\
             \x20\x20\x20try { for await (const x of mkIter(() => Promise.reject(new Test262Error('close')))) { throw new Test262Error('orig'); } }\n\
             \x20\x20\x20catch (err) { e = err; }\n\
             \x20\x20\x20r = r && e && e.message === 'orig'; }\n\
             \x20// body throw + non-object fulfilled close → ORIGINAL throw wins.\n\
             \x20{ let e = null;\n\
             \x20\x20\x20try { for await (const x of mkIter(() => Promise.resolve(42))) { throw new Test262Error('orig2'); } }\n\
             \x20\x20\x20catch (err) { e = err; }\n\
             \x20\x20\x20r = r && e && e.message === 'orig2'; }\n\
             \x20// break + rejected close → close error PROPAGATES.\n\
             \x20{ let e = null;\n\
             \x20\x20\x20try { for await (const x of mkIter(() => Promise.reject(new Test262Error('close3')))) { break; } }\n\
             \x20\x20\x20catch (err) { e = err; }\n\
             \x20\x20\x20r = r && e && e.message === 'close3'; }\n\
             \x20// break + non-object fulfilled close → TypeError PROPAGATES.\n\
             \x20{ let e = null;\n\
             \x20\x20\x20try { for await (const x of mkIter(() => Promise.resolve(42))) { break; } }\n\
             \x20\x20\x20catch (err) { e = err; }\n\
             \x20\x20\x20r = r && (e instanceof TypeError); }\n\
             \x20r;\n",
        )],
    ));
}

/// `done: true` STILL reads and awaits `value` (ECMA-262 27.1.5.4 step 4 —
/// IteratorValue is always performed, regardless of done). A done result whose
/// `value` getter throws must make the for-await REJECT with that error (not
/// exit cleanly). This is the async-from-sync path; it pins that the engine no
/// longer short-circuits value when done (the old buggy behavior).
#[test]
fn done_true_reads_and_awaits_value_getter() {
    assert!(async_pass(
        "async function f() {\n\
         \x20\x20const iter = {\n\
         \x20\x20\x20\x20[Symbol.iterator]() {\n\
         \x20\x20\x20\x20\x20\x20return { next() { return { done: true, get value() { throw new Test262Error('vg'); } }; } };\n\
         \x20\x20\x20\x20}\n\
         \x20\x20};\n\
         \x20\x20let caught = null;\n\
         \x20\x20try { for await (const x of iter) { throw new Test262Error('body ran'); } }\n\
         \x20\x20catch (e) { caught = e; }\n\
         \x20\x20assert.sameValue(caught !== null, true, 'done-iteration value getter rejection propagates');\n\
         \x20\x20assert.sameValue(caught.message, 'vg', 'rejection preserves identity');\n\
         }\n\
         f().then($DONE, $DONE);"
    ));
}

/// Every abrupt from the sync iterator work — a `next()` call throw, a `done`
/// getter throw, a `value` getter throw — surfaces through the Async-from-Sync
/// wrapper as a REJECTED Promise (ECMA-262 27.5.1.1.1 IfAbruptRejectPromise),
/// reachable via the for-await's await path and catchable by a `try/catch`
/// around the loop. Never a synchronous throw escaping the native method.
#[test]
fn async_from_sync_abrupt_surfaces_as_rejection() {
    assert!(async_pass(
        "async function f() {\n\
         \x20\x20// next() throws synchronously.\n\
         \x20\x20let c1 = null;\n\
         \x20\x20try { for await (const x of { [Symbol.iterator]() { return { next() { throw new Test262Error('next'); } }; } }) {} }\n\
         \x20\x20catch (e) { c1 = e; }\n\
         \x20\x20assert.sameValue(c1 && c1.message, 'next', 'next() throw → rejection');\n\
         \x20\x20// done getter throws.\n\
         \x20\x20let c2 = null;\n\
         \x20\x20try { for await (const x of { [Symbol.iterator]() { return { next() { return { get done() { throw new Test262Error('done'); }, value: 1 }; } }; } }) {} }\n\
         \x20\x20catch (e) { c2 = e; }\n\
         \x20\x20assert.sameValue(c2 && c2.message, 'done', 'done getter throw → rejection');\n\
         \x20\x20// value getter throws (done false).\n\
         \x20\x20let c3 = null;\n\
         \x20\x20try { for await (const x of { [Symbol.iterator]() { return { next() { return { done: false, get value() { throw new Test262Error('value'); } }; } }; } }) {} }\n\
         \x20\x20catch (e) { c3 = e; }\n\
         \x20\x20assert.sameValue(c3 && c3.message, 'value', 'value getter throw → rejection');\n\
         }\n\
         f().then($DONE, $DONE);"
    ));
}

/// The missing-`return` branch: a sync iterator with NO `return()` method —
/// `%AsyncFromSyncIteratorPrototype%.return` resolves to
/// `{ value: suppliedValue, done: true }` (ECMA-262 27.1.5.2.2 step 8), so a
/// for-await `break` completes normally (no close error). Pins the supplied-
/// value/done-true resolution and that the missing branch is not treated as an
/// error.
#[test]
fn wrapper_return_missing_resolves_done() {
    assert!(async_pass(
        "async function f() {\n\
         \x20\x20const iter = {\n\
         \x20\x20\x20\x20[Symbol.iterator]() {\n\
         \x20\x20\x20\x20\x20\x20// No `return()` at all.\n\
         \x20\x20\x20\x20\x20\x20return { i: 0, next() { return { value: this.i++, done: this.i > 2 }; } };\n\
         \x20\x20\x20\x20}\n\
         \x20\x20};\n\
         \x20\x20let saw = [];\n\
         \x20\x20for await (const x of iter) { saw.push(x); if (x === 0) break; }\n\
         \x20\x20assert.compareArray(saw, [0], 'break over an iterator with no return() completes normally');\n\
         }\n\
         f().then($DONE, $DONE);"
    ));
}

/// The missing-`throw` branch via async-generator `yield*` delegation: a sync
/// iterator with NO `throw()` — `%AsyncFromSyncIteratorPrototype%.throw` closes
/// the sync iterator (NormalCompletion IteratorClose, calling `return()` if
/// present) and then REJECTS with a fresh TypeError (ECMA-262 27.1.5.2.3 step 8)
/// — the input value is NOT the rejection. Exercised by throwing into an async
/// generator that delegates `yield*` to the sync iterable: the wrapper's
/// `throw` is reached, the iterator is closed (`return()` called), and the
/// generator rejects with a TypeError.
#[test]
fn wrapper_throw_missing_closes_and_rejects_typeerror() {
    assert!(async_pass(
        "var closed = 0;\n\
         async function* delegate() {\n\
         \x20\x20const iter = {\n\
         \x20\x20\x20\x20[Symbol.iterator]() {\n\
         \x20\x20\x20\x20\x20\x20return {\n\
         \x20\x20\x20\x20\x20\x20\x20\x20i: 0,\n\
         \x20\x20\x20\x20\x20\x20\x20\x20next() { return { value: this.i++, done: this.i > 3 }; },\n\
         \x20\x20\x20\x20\x20\x20\x20\x20return() { closed++; return { value: 'r', done: true }; },\n\
         \x20\x20\x20\x20\x20\x20};\n\
         \x20\x20\x20\x20}\n\
         \x20\x20};\n\
         \x20\x20yield* iter;\n\
         }\n\
         async function f() {\n\
         \x20\x20const g = delegate();\n\
         \x20\x20await g.next();           // yields 0\n\
         \x20\x20let caught = null;\n\
         \x20\x20try { await g.throw(new Test262Error('input')); }\n\
         \x20\x20catch (e) { caught = e; }\n\
         \x20\x20assert.sameValue(caught !== null, true, 'missing throw rejects');\n\
         \x20\x20assert.sameValue(caught instanceof TypeError, true, 'rejected with a fresh TypeError, not the input');\n\
         \x20\x20assert.sameValue(closed, 1, 'iterator closed (return called) before the TypeError');\n\
         }\n\
         f().then($DONE, $DONE);"
    ));
}

/// PER-REALM `%PromisePrototype%` (P1#2). Two engines (= two realms) on one
/// thread must keep INDEPENDENT Promise prototypes: wiring realm B's `%Promise%`
/// as `constructor` must NOT rewrite realm A's prototype (the old shared
/// thread-local singleton did, corrupting A's `PromiseResolve` species check).
/// Each realm's promises — built before AND after the other realm exists — still
/// resolve `.constructor` to their OWN `%Promise%`.
#[test]
fn promise_prototype_isolated_across_realms() {
    let mut a = Engine::default_interpreter();
    a.install_test262_harness();
    // Build a Promise in realm A (wires A's per-realm prototype + constructor).
    let _ = a.execute("globalThis.__pa = Promise.resolve(1);");
    // Creating realm B wires B's %Promise% onto B's OWN prototype. With the old
    // shared thread-local %PromisePrototype% this single line overwrote A's
    // `constructor` wiring.
    let mut b = Engine::default_interpreter();
    b.install_test262_harness();
    let _ = b.execute("Promise.resolve(2);");
    let verdict = a.execute(
        "globalThis.__pa.constructor === Promise && Promise.resolve(3).constructor === Promise",
    );
    match verdict {
        ExecutionOutcome::Completed(v) => match v.data() {
            ValueData::Boolean(true) => {}
            other => panic!(
                "realm A species check failed after realm B existed: {:?}",
                other
            ),
        },
        ExecutionOutcome::Failed(e) => panic!("realm A threw: {}", e),
    }
    let verdict = b.execute("Promise.resolve(4).constructor === Promise");
    match verdict {
        ExecutionOutcome::Completed(v) => match v.data() {
            ValueData::Boolean(true) => {}
            other => panic!("realm B species check failed: {:?}", other),
        },
        ExecutionOutcome::Failed(e) => panic!("realm B threw: {}", e),
    }
}
