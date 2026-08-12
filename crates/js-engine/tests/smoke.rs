//! Workspace-level smoke test (lives in `js-engine` so it has a package):
//! exercises the full pipeline through the top-level engine API and links the
//! individual front-end crates.

use js_engine::{Engine, EngineConfig, ExecutionMode};
use std::rc::Rc;

#[test]
fn empty_script_runs_through_engine() {
    let mut engine = Engine::new(EngineConfig {
        mode: ExecutionMode::Interpret,
        ..EngineConfig::default()
    });
    let result = engine.run("").expect("empty script runs");
    assert!(result.value.is_undefined());
}

#[test]
fn lexer_and_parser_link() {
    let _toks: Vec<_> = js_lexer::tokenize("var x = 1").collect();
    let _ = js_parser::parse("");
}

#[test]
fn bytecode_and_vm_link() {
    let prog = js_parser::parse("").expect("parse");
    let module = js_bytecode::compile_program(&prog).expect("compile");
    let v = js_vm::Interpreter::fresh()
        .run_module(Rc::new(module))
        .expect("run");
    assert!(v.is_undefined());
}

#[test]
fn host_can_raise_the_instruction_budget_without_disabling_it() {
    let source = "var n = 0; for (var i = 0; i < 100; i++) n++; n";
    let mut constrained = Engine::new(EngineConfig {
        max_steps: 50,
        ..EngineConfig::default()
    });
    let error = constrained
        .run(source)
        .expect_err("small budget must stop the loop");
    assert!(error.to_string().contains("step budget exceeded"));

    let mut allowed = Engine::new(EngineConfig {
        max_steps: 10_000,
        ..EngineConfig::default()
    });
    let result = allowed
        .run(source)
        .expect("raised budget must permit the loop");
    assert!(matches!(
        result.value.data(),
        js_runtime::value::ValueData::Integer(100)
    ));
}
