//! Round 6B.1 async-generator state machine regression tests.
//!
//! The Round 6B.1 rewrite replaced the ad-hoc `yield*`/plain-`yield` await
//! plumbing with an explicit per-generator state machine:
//! `AsyncGeneratorState { active_request, queue, await_site }`. These tests pin
//! the frozen invariants:
//!
//! 1. A pending `yield` value does NOT resume the generator body when the
//!    promise settles — the settled value only completes the active request's
//!    IteratorResult; the body resumes on the next consumer request.
//! 2. Requests are serialized: a request issued while one is active is queued
//!    and only starts after the active one settles.
//! 3. A rejected `yield` value is injected as a Throw at the `yield`
//!    expression (catchable by `try/catch`); uncaught it rejects the consumer's
//!    `.next()` promise.
//! 4. `yield*` forwards values VERBATIM (never awaited) and awaits delegate
//!    results via the same Promise-job mechanism.

use js_engine::{Engine, EngineConfig, ExecutionMode};
use js_runtime::value::{Value, ValueData};

/// Run `setup`, letting the engine drain promise jobs (including async-generator
/// reactions), then run `observe` on the SAME engine to read the outcome. This
/// is how asynchronous completion is observed: `.then`/reaction callbacks fire
/// during the job drain after the top-level script completes.
fn settle_and_read(setup: &str, observe: &str) -> Value {
    let mut engine = Engine::new(EngineConfig {
        mode: ExecutionMode::Interpret,
        ..EngineConfig::default()
    });
    // `canon(v)` canonicalizes an IteratorResult's key order (the underlying
    // property table is a hash map, so `JSON.stringify` order is unspecified).
    // It MUST be defined inside the SAME script that uses it: a global function
    // defined in one `run` cannot be invoked from a later `run` (its module
    // table is gone). Each setup below therefore defines `canon` itself.
    engine
        .run(setup)
        .unwrap_or_else(|e| panic!("setup failed: {e}\n--- src ---\n{setup}"));
    engine
        .run(observe)
        .unwrap_or_else(|e| panic!("observe failed: {e}\n--- expr ---\n{observe}"))
        .value
}

fn assert_str(setup: &str, observe: &str, expected: &str) {
    match settle_and_read(setup, observe).data() {
        ValueData::String(s) => assert_eq!(s.as_str(), expected, "setup: {setup}"),
        v => panic!("expected String({expected:?}), got {v:?} for setup: {setup}"),
    }
}

fn assert_int(setup: &str, observe: &str, expected: i32) {
    match settle_and_read(setup, observe).data() {
        ValueData::Integer(n) => assert_eq!(*n, expected, "setup: {setup}"),
        v => panic!("expected Integer({expected}), got {v:?} for setup: {setup}"),
    }
}

#[test]
fn async_generator_uses_distinct_intrinsic_prototype_chain() {
    assert_str(
        r#"
        async function* source() { yield 1; }
        var functionPrototype = Object.getPrototypeOf(source);
        var instancePrototype = source.prototype;
        var intrinsicPrototype = Object.getPrototypeOf(instancePrototype);
        var asyncIteratorPrototype = Object.getPrototypeOf(intrinsicPrototype);
        var dynamic = functionPrototype.constructor("yield 2");
        dynamic().next().then(result => {
          globalThis.__o = [
            functionPrototype === source.constructor.prototype,
            intrinsicPrototype === functionPrototype.prototype,
            Object.getPrototypeOf(asyncIteratorPrototype) === Object.prototype,
            asyncIteratorPrototype[Symbol.asyncIterator]() === asyncIteratorPrototype,
            result.value,
            result.done
          ].join(":");
        });
        "#,
        "globalThis.__o",
        "true:true:true:true:2:false",
    );
}

/// The Round 6B.1 reproducer: a pending `yield` value must not run the body
/// until the promise settles, and the settled value completes the active
/// request while the NEXT request carries the resume argument.
#[test]
fn pending_yield_does_not_resume_body_until_settle() {
    assert_int(
        r#"
        var resolve;
        var p = new Promise(r => resolve = r);
        var body = 0;
        async function* g() {
          var x = yield p;
          body = 1;
        }
        var it = g();
        it.next();
        it.next(42);
        var before = body;
        resolve(7);
        globalThis.__sync = before * 10 + body;
        r1 = undefined;
        "#,
        "globalThis.__sync",
        0,
    );
}

/// After the promise settles, the active request completes with the settled
/// value, and the queued `next(42)` resumes the body (x === 42).
#[test]
fn pending_yield_completes_request_then_next_resumes_body() {
    assert_str(
        r#"
        var resolve;
        var p = new Promise(r => resolve = r);
        var x = "unset";
        async function* g() {
          x = yield p;
          return x;
        }
        var it = g();
        var r1 = it.next();
        var r2 = it.next(42);
        resolve(7);
        globalThis.canon = function(o){ return JSON.stringify([o.value, o.done]); };
        r1.then(v => globalThis.__r1 = globalThis.canon(v));
        r2.then(v => { globalThis.__r2 = globalThis.canon(v); globalThis.__x = x; });
        "#,
        "globalThis.__r1 + '|' + globalThis.__r2 + '|x=' + globalThis.__x",
        "[7,false]|[42,true]|x=42",
    );
}

/// A rejected `yield` value rejects the consumer's `.next()` promise when the
/// rejection escapes the body (no try/catch).
#[test]
fn rejected_yield_rejects_next_promise() {
    assert_str(
        r#"
        var e = new Error("boom");
        async function* g() { yield Promise.reject(e); yield "unreachable"; }
        var it = g();
        it.next().then(v => globalThis.__o = "resolved", x => globalThis.__o = "rejected:" + (x === e));
        "#,
        "globalThis.__o",
        "rejected:true",
    );
}

/// A rejected `yield` value is injected as a Throw at the `yield` expression
/// and CAN be caught by `try/catch`; the body continues afterwards.
#[test]
fn rejected_yield_is_catchable() {
    assert_str(
        r#"
        async function* g() {
          try { yield Promise.reject(new Error("boom")); }
          catch (e) { yield "caught:" + e.message; }
          yield "after";
        }
        var it = g();
        globalThis.canon = function(o){ return JSON.stringify([o.value, o.done]); };
        it.next().then(v => {
          globalThis.__r1 = globalThis.canon(v);
          it.next().then(v2 => globalThis.__r2 = globalThis.canon(v2));
        });
        "#,
        "globalThis.__r1 + '|' + globalThis.__r2",
        r#"["caught:boom",false]|["after",false]"#,
    );
}

/// A fulfilled `yield v` (non-promise) still resolves the request; the next
/// request carries the resume argument.
#[test]
fn fulfilled_yield_completes_request_and_resume_arg() {
    assert_str(
        r#"
        async function* g() { var x = yield Promise.resolve(5); return x; }
        var it = g();
        var r1 = it.next();
        globalThis.canon = function(o){ return JSON.stringify([o.value, o.done]); };
        r1.then(v => {
          globalThis.__r1 = globalThis.canon(v);
          it.next(99).then(v2 => globalThis.__r2 = globalThis.canon(v2));
        });
        "#,
        "globalThis.__r1 + '|' + globalThis.__r2",
        "[5,false]|[99,true]",
    );
}

/// Requests are serialized: a second `.next()` while the first is pending is
/// queued and only starts after the first settles.
#[test]
fn requests_are_serialized() {
    assert_str(
        r#"
        var order = [];
        async function* g() {
          order.push("start1");
          yield new Promise(r => resolve = r);
          order.push("resume1");
          yield "second";
          order.push("resume2");
        }
        var resolve;
        var it = g();
        it.next();
        it.next();              // queued behind the pending yield
        var before = order.join("|");
        resolve(1);
        it.next().then(v => {   // queued behind the second yield
          globalThis.__o = "before=" + before + "|final=" + order.join(",");
        });
        "#,
        "globalThis.__o",
        "before=start1|final=start1,resume1,resume2",
    );
}

/// `yield*` forwards the inner result's value VERBATIM (a Promise stays a
/// Promise) — `yield-star-promise-not-unwrapped`.
#[test]
fn yield_star_forwards_promise_verbatim() {
    assert_str(
        r#"
        var innerPromise = Promise.resolve("unwrapped value");
        var asyncIter = {
          [Symbol.asyncIterator]() { return this; },
          next() { return { done: false, value: innerPromise }; },
          get return() { throw new Error(".return should not be accessed"); },
          get throw() { throw new Error(".throw should not be accessed"); },
        };
        async function* f() { yield* asyncIter; }
        var it = f();
        it.next().then(v => globalThis.__o = JSON.stringify(v.value === innerPromise) + ":" + JSON.stringify(v.done));
        "#,
        "globalThis.__o",
        "true:false",
    );
}

/// A `yield*` delegate's `next()` result is awaited via a Promise job and its
/// `then` accessor fires with the right receiver (thenable handling).
#[test]
fn yield_star_awaits_delegate_result_thenable() {
    assert_str(
        r#"
        var log = [];
        var obj = {
          get [Symbol.asyncIterator]() { log.push("getAsyncIter"); return function() {
            return {
              get next() { log.push("getNext"); return function() {
                log.push("callNext");
                return { get then() { log.push("getThen"); return function(resolve) {
                  log.push("callThen");
                  resolve({ get value() { log.push("getValue"); return "v1"; },
                            get done() { log.push("getDone"); return false; } });
                }; } };
              }; },
            };
          }; }
        };
        async function* gen() { var v = yield* obj; return v; }
        var it = gen();
        globalThis.canon = function(o){ return JSON.stringify([o.value, o.done]); };
        it.next().then(v => globalThis.__o = globalThis.canon(v) + "|" + log.join(","));
        "#,
        "globalThis.__o",
        r#"["v1",false]|getAsyncIter,getNext,callNext,getThen,callThen,getDone,getValue"#,
    );
}

/// A deferred promise that never settles (no host event loop) leaves the
/// generator suspended without spinning or resuming the body prematurely.
#[test]
fn never_settling_promise_leaves_generator_suspended() {
    assert_int(
        r#"
        var resolve;
        var p = new Promise(r => resolve = r);
        var body = 0;
        async function* g() { yield p; body = 1; }
        var it = g();
        it.next();
        it.next();
        globalThis.__body = body;
        "#,
        "globalThis.__body",
        0,
    );
}

// == Round 6B.2: no synchronous await inside the async-generator state machine ==
//
// All async awaits go through a Promise job. An already-fulfilled/rejected
// promise's `done`/`value` accessors fire in a microtask, NEVER synchronously
// in the current call stack.

/// The 6B.2 reproducer: `yield*` over a manual async iterator whose `next()`
/// returns `Promise.resolve(result)` where `result.done`/`result.value` are
/// getters. The getters must NOT fire synchronously — only `after` is in the
/// sync snapshot.
#[test]
fn fulfilled_delegate_promise_not_read_synchronously() {
    assert_str(
        r#"
        var log = [];
        var result = {
          get done() { log.push("done"); return false; },
          get value() { log.push("value"); return 1; }
        };
        var ai = {
          [Symbol.asyncIterator]() { return this; },
          next() { return Promise.resolve(result); }
        };
        async function* g() { yield* ai; }
        g().next();
        log.push("after");
        globalThis.__sync = log.join(",");
        "#,
        "globalThis.__sync",
        "after",
    );
}

/// The done/value getters DO fire in a later microtask (once the reaction
/// resumes the yield* state machine).
#[test]
fn fulfilled_delegate_promise_reads_in_microtask() {
    assert_str(
        r#"
        var log = [];
        var result = {
          get done() { log.push("done"); return false; },
          get value() { log.push("value"); return 1; }
        };
        var ai = {
          [Symbol.asyncIterator]() { return this; },
          next() { return Promise.resolve(result); }
        };
        async function* g() { yield* ai; }
        var it = g();
        globalThis.canon = function(o){ return JSON.stringify([o.value, o.done]); };
        it.next().then(v => globalThis.__o = globalThis.canon(v) + "|" + log.join(","));
        "#,
        "globalThis.__o",
        r#"[1,false]|done,value"#,
    );
}

/// A fulfilled `.return()` result still resumes asynchronously (through a job),
/// so the consumer's `.return()` promise resolves only after the value getter
/// fires in a microtask.
#[test]
fn fulfilled_return_result_resumes_asynchronously() {
    assert_str(
        r#"
        var log = [];
        var ai = {
          [Symbol.asyncIterator]() { return this; },
          next() { return { done: false, value: "n1" }; },
          return() { return { done: true, value: "r1" }; }
        };
        async function* g() { yield* ai; }
        var it = g();
        globalThis.canon = function(o){ return JSON.stringify([o.value, o.done]); };
        it.next().then(() => {
          it.return("x").then(v => globalThis.__o = globalThis.canon(v) + "|" + log.join(","));
        });
        "#,
        "globalThis.__o",
        r#"["r1",true]|"#,
    );
}

/// The Async-from-Sync `.value` is awaited through a job even when it is a
/// plain value — the `yield*` does not run the body synchronously.
#[test]
fn async_from_sync_value_goes_through_job() {
    assert_str(
        r#"
        var log = [];
        var obj = {
          [Symbol.iterator]() { return { next() { return { value: "v1", done: false }; } }; }
        };
        async function* g() {
          log.push("start");
          yield* obj;
          log.push("after");
        }
        var it = g();
        globalThis.canon = function(o){ return JSON.stringify([o.value, o.done]); };
        // The first `next()` yields v1; the body is suspended at the yield, so
        // "after" has NOT run yet — that proves the value went through a job
        // (the sync snapshot has neither "after" nor the getters).
        it.next().then(v => globalThis.__o = globalThis.canon(v) + "|" + log.join(","));
        "#,
        "globalThis.__o",
        r#"["v1",false]|start"#,
    );
}

/// A settled REJECTION enters a `try/catch`/`finally` through the job queue, not
/// synchronously in the caller's stack.
#[test]
fn settled_rejection_enters_catch_in_job() {
    assert_str(
        r#"
        var log = [];
        var e = new Error("boom");
        async function* g() {
          try { yield* { [Symbol.asyncIterator]() { return this; }, next() { return Promise.reject(e); } }; }
          catch (err) { log.push("caught:" + (err === e)); }
          log.push("after");
        }
        var it = g();
        var bodyRan = "before";
        it.next();
        log.push("sync");
        it.next().then(v => globalThis.__o = v.done + "|" + log.join(","));
        "#,
        "globalThis.__o",
        "true|sync,caught:true,after",
    );
}

/// A request queued behind a pending one must NOT start in the current call
/// stack — it starts only after the active request settles.
#[test]
fn queued_request_not_started_in_current_stack() {
    assert_str(
        r#"
        var log = [];
        var resolve;
        var p = new Promise(r => resolve = r);
        async function* g() {
          log.push("body-start");
          var x = yield p;
          log.push("body-resume:" + x);
          return x;
        }
        var it = g();
        it.next();
        it.next(42);               // queued behind the pending yield
        log.push("sync");
        globalThis.__sync = log.join(",");
        resolve(7);
        it.next().then(v => globalThis.__final = log.join(","));
        "#,
        "globalThis.__sync + '|' + globalThis.__final",
        "body-start,sync|body-start,sync,body-resume:42",
    );
}

#[test]
fn return_resumption_awaits_value_before_reentering_body() {
    assert_str(
        r#"
        var log = ["start-script"];
        async function* g() {
          log.push("start");
          yield 123;
          log.push("unreachable");
        }
        Promise.resolve(0)
          .then(() => log.push("tick 1"))
          .then(() => log.push("tick 2"))
          .then(() => globalThis.__o = log.join("|"));
        var it = g();
        it.next();
        it.return({ get then() { log.push("get then"); } });
        "#,
        "globalThis.__o",
        "start-script|start|tick 1|get then|tick 2",
    );
}

#[test]
fn yield_star_return_resumption_awaits_before_delegate_return_lookup() {
    assert_str(
        r#"
        var log = [];
        var delegate = {
          [Symbol.asyncIterator]() { return this; },
          next() { return { done: false }; },
          get return() { log.push("get return"); }
        };
        async function* g() {
          log.push("start");
          yield* delegate;
          log.push("unreachable");
        }
        Promise.resolve(0)
          .then(() => log.push("tick 1"))
          .then(() => log.push("tick 2"))
          .then(() => log.push("tick 3"))
          .then(() => globalThis.__o = log.join("|"));
        var it = g();
        it.next();
        it.return({ get then() { log.push("get then"); } });
        "#,
        "globalThis.__o",
        "start|tick 1|get then|tick 2|get return|get then|tick 3",
    );
}
