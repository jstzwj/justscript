use js_engine::{Engine, ExecutionOutcome};

fn pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn array_from_maps_during_iteration_and_closes_on_abrupt() {
    assert!(pass(
        r#"
const marker = {};
let nextCount = 0;
let closeCount = 0;
const iterable = {
  [Symbol.iterator]() {
    return {
      next() { nextCount++; return { value: 1, done: false }; },
      return() { closeCount++; return {}; }
    };
  }
};
let thrown;
try { Array.from(iterable, () => { throw marker; }); } catch (error) { thrown = error; }
assert.sameValue(thrown, marker);
assert.sameValue(nextCount, 1);
assert.sameValue(closeCount, 1);
"#,
    ));
}
