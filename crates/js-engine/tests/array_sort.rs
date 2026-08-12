use js_engine::{Engine, ExecutionOutcome};

fn pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn comparator_sort_is_stable_and_subquadratic() {
    assert!(pass(
        r#"
const values = [];
for (let i = 0; i < 2048; i++) values.push({ key: i % 4, index: i });
let comparisons = 0;
values.sort((a, b) => { comparisons++; return a.key - b.key; });
assert(comparisons < 30000);
for (let i = 1; i < values.length; i++) {
  assert(values[i - 1].key <= values[i].key);
  if (values[i - 1].key === values[i].key) {
    assert(values[i - 1].index < values[i].index);
  }
}
"#,
    ));
}

#[test]
fn comparator_result_uses_observable_to_number() {
    assert!(pass(
        r#"
let calls = 0;
const values = [3, 1, 2];
values.sort((a, b) => ({ valueOf() { calls++; return a - b; } }));
assert.compareArray(values, [1, 2, 3]);
assert(calls > 0);
const marker = {};
let thrown;
try { [2, 1].sort(() => ({ valueOf() { throw marker; } })); } catch (error) { thrown = error; }
assert.sameValue(thrown, marker);
"#,
    ));
}
