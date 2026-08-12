use js_engine::{Engine, ExecutionOutcome};

fn async_pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn pending_inputs_fulfill_in_original_index_order() {
    assert!(async_pass(
        r#"
let resolveFirst, resolveSecond;
let first = new Promise(resolve => resolveFirst = resolve);
let second = new Promise(resolve => resolveSecond = resolve);
Promise.all([first, second]).then(values => {
  assert.compareArray(values, [1, 2]);
}).then($DONE, $DONE);
resolveSecond(2);
resolveFirst(1);
"#,
    ));
}

#[test]
fn first_rejection_rejects_the_aggregate() {
    assert!(async_pass(
        r#"
let reason = {};
Promise.all([Promise.resolve(1), Promise.reject(reason)]).then(
  () => $DONE(new Test262Error('Promise.all fulfilled')),
  error => {
    assert.sameValue(error, reason);
    $DONE();
  }
);
"#,
    ));
}

#[test]
fn thenables_are_assimilated_before_aggregate_fulfillment() {
    assert!(async_pass(
        r#"
let calls = 0;
let thenable = { then(resolve) { calls++; resolve(42); } };
Promise.all([thenable]).then(values => {
  assert.sameValue(calls, 1);
  assert.compareArray(values, [42]);
}).then($DONE, $DONE);
"#,
    ));
}

#[test]
fn generic_iterables_are_consumed_through_iterator_protocol() {
    assert!(async_pass(
        r#"
let pulls = 0;
let iterable = {
  *[Symbol.iterator]() {
    pulls++;
    yield Promise.resolve('a');
    pulls++;
    yield 'b';
  }
};
Promise.all(iterable).then(values => {
  assert.sameValue(pulls, 2);
  assert.compareArray(values, ['a', 'b']);
}).then($DONE, $DONE);
"#,
    ));
}

#[test]
fn empty_iterable_fulfills_but_handlers_run_asynchronously() {
    assert!(async_pass(
        r#"
let synchronous = true;
Promise.all([]).then(values => {
  assert.sameValue(synchronous, false);
  assert.compareArray(values, []);
}).then($DONE, $DONE);
synchronous = false;
"#,
    ));
}

#[test]
fn abrupt_iterator_value_rejects_and_closes_iterator() {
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
Promise.all(iterable).then(
  () => $DONE(new Test262Error('Promise.all fulfilled')),
  error => {
    assert.sameValue(error, reason);
    assert.sameValue(closed, 1);
    $DONE();
  }
);
"#,
    ));
}

#[test]
fn custom_constructor_protocol_closes_on_resolve_and_then_abrupts() {
    assert!(async_pass(
        r#"
let closed = 0;
const iterable = {
  [Symbol.iterator]() {
    return {
      next() { return { value: 1, done: false }; },
      return() { closed++; return {}; }
    };
  }
};
function Custom(executor) { executor(() => {}, () => {}); }
Custom.resolve = () => { throw {}; };
Promise.all.call(Custom, iterable);
assert.sameValue(closed, 1);

closed = 0;
Custom.resolve = () => ({ get then() { throw {}; } });
Promise.all.call(Custom, iterable);
assert.sameValue(closed, 1);
"#,
    ));
}

#[test]
fn completed_iterator_is_not_closed_when_capability_resolve_throws() {
    assert!(async_pass(
        r#"
let closed = 0;
const iterable = {
  [Symbol.iterator]() {
    return {
      next() { return { done: true }; },
      return() { closed++; return {}; }
    };
  }
};
function Custom(executor) {
  executor(() => { throw {}; }, () => {});
  return Promise.resolve();
}
Custom.resolve = Promise.resolve;
Promise.all.call(Custom, iterable);
assert.sameValue(closed, 0);
"#,
    ));
}

#[test]
fn resolve_element_is_callable_but_not_constructable() {
    assert!(async_pass(
        r#"
let captured;
const thenable = { then(resolve) { captured = resolve; } };
function Custom(executor) { executor(() => {}, () => {}); }
Custom.resolve = value => value;
Promise.all.call(Custom, [thenable]);
assert.sameValue(Object.prototype.hasOwnProperty.call(captured, 'prototype'), false);
assert.throws(TypeError, () => new captured());
"#,
    ));
}
