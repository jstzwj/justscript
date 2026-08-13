use js_engine::{Engine, ExecutionOutcome};

fn async_pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

// ---- Promise.allSettled ----------------------------------------------------

#[test]
fn all_settled_waits_for_every_element_fulfilled_and_rejected() {
    assert!(async_pass(
        r#"
let resolveSecond;
let first = Promise.reject('bad');
let second = new Promise(resolve => resolveSecond = resolve);
Promise.allSettled([first, second]).then(results => {
  assert.compareArray(results.map(r => r.status), ['rejected', 'fulfilled']);
  assert.sameValue(results[0].reason, 'bad');
  assert.sameValue(results[1].value, 42);
}).then($DONE, $DONE);
resolveSecond(42);
"#,
    ));
}

#[test]
fn all_settled_does_not_reject_when_an_element_rejects() {
    assert!(async_pass(
        r#"
Promise.allSettled([Promise.reject(1), Promise.resolve(2)]).then(
  results => {
    assert.sameValue(results.length, 2);
    $DONE();
  },
  () => $DONE(new Test262Error('allSettled must not reject on element rejection'))
);
"#,
    ));
}

#[test]
fn all_settled_abrupt_iterator_rejects_and_closes_iterator() {
    assert!(async_pass(
        r#"
let reason = {};
let closed = 0;
let iterator = {
  next() {
    return { get value() { throw reason; }, done: false };
  },
  return() {
    closed++;
    return {};
  }
};
let iterable = { [Symbol.iterator]() { return iterator; } };
Promise.allSettled(iterable).then(
  () => $DONE(new Test262Error('allSettled fulfilled')),
  error => {
    assert.sameValue(error, reason);
    assert.sameValue(closed, 1);
    $DONE();
  }
);
"#,
    ));
}

// ---- Promise.race -----------------------------------------------------------

#[test]
fn race_first_rejection_wins_even_if_other_fulfills_first() {
    assert!(async_pass(
        r#"
let resolveFirst;
let first = new Promise(resolve => resolveFirst = resolve);
Promise.race([first, Promise.resolve(1)]).then(
  value => $DONE(new Test262Error('race fulfilled: ' + value)),
  reason => {
    assert.sameValue(reason, 'a');
    $DONE();
  }
);
resolveFirst(Promise.reject('a'));
"#,
    ));
}

#[test]
fn race_first_fulfillment_wins() {
    assert!(async_pass(
        r#"
let rejectFirst;
let first = new Promise((resolve, reject) => rejectFirst = reject);
Promise.race([first, Promise.reject(1)]).then(
  value => {
    assert.sameValue(value, 'x');
    $DONE();
  },
  reason => $DONE(new Test262Error('race rejected: ' + reason))
);
rejectFirst();
"#,
    ));
}

// ---- Promise.any ------------------------------------------------------------

#[test]
fn any_fulfills_with_first_fulfillment() {
    assert!(async_pass(
        r#"
Promise.any([Promise.reject('bad'), Promise.resolve('win')]).then(
  value => {
    assert.sameValue(value, 'win');
    $DONE();
  },
  () => $DONE(new Test262Error('any rejected'))
);
"#,
    ));
}

#[test]
fn any_empty_iterator_rejects_with_aggregate_error() {
    assert!(async_pass(
        r#"
Promise.any([]).then(
  value => $DONE(new Test262Error('any fulfilled')),
  error => {
    assert(error instanceof AggregateError);
    assert.compareArray(error.errors, []);
    $DONE();
  }
);
"#,
    ));
}

#[test]
fn any_all_rejected_rejects_with_aggregate_error_of_all_reasons() {
    assert!(async_pass(
        r#"
Promise.any([Promise.reject(1), Promise.reject(2)]).then(
  value => $DONE(new Test262Error('any fulfilled')),
  error => {
    assert(error instanceof AggregateError);
    assert.compareArray(error.errors, [1, 2]);
    $DONE();
  }
);
"#,
    ));
}

#[test]
fn any_resolve_element_first_fulfillment_wins_under_already_called_guard() {
    assert!(async_pass(
        r#"
const thenable = {
  then(resolve) {
    resolve('a');
    resolve('b');
  }
};
Promise.any([thenable]).then(
  value => {
    assert.sameValue(value, 'a');
    $DONE();
  },
  () => $DONE(new Test262Error('any rejected'))
);
"#,
    ));
}

// ---- Promise.try -------------------------------------------------------------

#[test]
fn try_fulfills_when_callback_returns() {
    assert!(async_pass(
        r#"
Promise.try(() => 42).then(
  value => {
    assert.sameValue(value, 42);
    $DONE();
  },
  () => $DONE(new Test262Error('try rejected'))
);
"#,
    ));
}

#[test]
fn try_rejects_when_callback_throws() {
    assert!(async_pass(
        r#"
let reason = {};
Promise.try(() => { throw reason; }).then(
  () => $DONE(new Test262Error('try fulfilled')),
  error => {
    assert.sameValue(error, reason);
    $DONE();
  }
);
"#,
    ));
}

#[test]
fn try_forwards_extra_arguments() {
    assert!(async_pass(
        r#"
let seen;
Promise.try((a, b) => seen = [a, b], 1, 2).then(() => {
  assert.compareArray(seen, [1, 2]);
  $DONE();
}, $DONE);
"#,
    ));
}

#[test]
fn try_uses_constructor_from_this() {
    assert!(async_pass(
        r#"
let constructed = 0;
function Custom(executor) {
  constructed++;
  return new Promise(executor);
}
Promise.try.call(Custom, () => 1).then(
  value => {
    assert.sameValue(constructed, 1);
    assert.sameValue(value, 1);
    $DONE();
  },
  () => $DONE(new Test262Error('try rejected'))
);
"#,
    ));
}

// ---- PromiseResolve honors `this` --------------------------------------------

#[test]
fn promise_resolve_returns_thenable_when_constructor_matches() {
    assert!(async_pass(
        r#"
let p = Promise.resolve(1);
let out = Promise.resolve.call(Promise, p);
assert.sameValue(out, p);
$DONE();
"#,
    ));
}

#[test]
fn promise_resolve_constructs_from_this_when_constructor_differs() {
    assert!(async_pass(
        r#"
let constructed = 0;
function P(executor) {
  constructed++;
  executor(() => {}, () => {});
}
P.resolve = Promise.resolve;
let p = Promise.resolve(1);
let out = Promise.resolve.call(P, p);
assert(out !== p);
assert.sameValue(constructed, 1);
$DONE();
"#,
    ));
}

// ---- harness ----------------------------------------------------------------

#[test]
fn test262_error_has_thrower() {
    assert!(async_pass(
        r#"
assert.sameValue(typeof Test262Error.thrower, 'function');
assert.throws(Test262Error, Test262Error.thrower);
$DONE();
"#,
    ));
}

#[test]
fn capability_executor_may_be_called_with_undefined_args() {
    assert!(async_pass(
        r#"
let resolve, reject;
new Promise((execResolve, execReject) => {
  execResolve(undefined, undefined);
  execReject(undefined, undefined);
});
$DONE();
"#,
    ));
}
