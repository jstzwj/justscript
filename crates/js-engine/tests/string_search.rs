use js_engine::{Engine, ExecutionOutcome};

fn pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn string_search_clamps_infinite_and_out_of_range_positions() {
    assert!(pass(
        r#"
assert.sameValue('word'.indexOf('w', 99), -1);
assert.sameValue('word'.includes('', Infinity), true);
assert.sameValue('word'.includes('d', Infinity), false);
assert.sameValue('word'.startsWith('', Infinity), true);
assert.sameValue('word'.startsWith('w', -Infinity), true);
assert.sameValue('word'.endsWith('', -Infinity), true);
"#,
    ));
}

#[test]
fn string_search_uses_utf16_indices_and_observable_conversion() {
    assert!(pass(
        r#"
assert.sameValue('a😀b'.indexOf('b'), 3);
assert.sameValue('a😀b'.startsWith('😀', 1), true);
assert.sameValue('a😀b'.endsWith('😀', 3), true);
let calls = 0;
const position = { valueOf() { calls++; return 1.9; } };
assert.sameValue('abc'.indexOf('b', position), 1);
assert.sameValue(calls, 1);
"#,
    ));
}
