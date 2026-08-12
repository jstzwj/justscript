use js_engine::{Engine, ExecutionOutcome};

fn pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn reverse_large_array_like_reaches_upper_getter_without_allocating() {
    assert!(pass(
        r#"
const marker = {};
const value = {
  length: 2 ** 53 + 2,
  get "9007199254740990"() { throw marker; }
};
let thrown;
try { Array.prototype.reverse.call(value); } catch (error) { thrown = error; }
assert.sameValue(thrown, marker);
"#,
    ));
}

#[test]
fn reverse_preserves_sparse_holes_and_observable_accessors() {
    assert!(pass(
        r#"
const sparse = [, 1, , 2];
assert.sameValue(sparse.reverse(), sparse);
assert.sameValue(sparse[0], 2);
assert.sameValue(1 in sparse, false);
assert.sameValue(sparse[2], 1);
assert.sameValue(3 in sparse, false);

const log = [];
const object = {
  length: 2,
  get 0() { log.push('get-0'); return 'a'; },
  get 1() { log.push('get-1'); return 'b'; },
  set 0(value) { log.push('set-0-' + value); },
  set 1(value) { log.push('set-1-' + value); }
};
Array.prototype.reverse.call(object);
assert.compareArray(log, ['get-0', 'get-1', 'set-0-b', 'set-1-a']);
"#,
    ));
}
