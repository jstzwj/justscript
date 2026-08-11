use js_engine::{Engine, ExecutionOutcome};

fn sync_pass(source: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(source), ExecutionOutcome::Completed(_))
}

#[test]
fn tagged_template_normalizes_raw_line_terminators() {
    assert!(sync_pass(
        "function tag(strings) {\n\
           assert.sameValue(strings[0], 'a\\nb\\nc');\n\
           assert.sameValue(strings.raw[0], 'a\\nb\\nc');\n\
         }\n\
         tag`a\rb\r\nc`;"
    ));
}

#[test]
fn tagged_template_line_continuation_keeps_backslash_only_in_raw() {
    assert!(sync_pass(
        "function tag(strings) {\n\
           assert.sameValue(strings[0], '');\n\
           assert.sameValue(strings.raw[0], '\\u005C\\n\\u005C\\n\\u005C\\n');\n\
         }\n\
         tag`\\\r\\\r\n\\\n`;"
    ));
}
