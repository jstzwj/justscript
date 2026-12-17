#![cfg(feature = "aot")]

use js_engine::{Engine, EngineConfig, EngineError, ExecutionMode};
use js_runtime::value::ValueData;
use js_syntax::ProgramKind;

#[test]
fn compiling_an_object_does_not_install_globals_or_execute_effects() {
    let mut engine = Engine::default_interpreter();
    engine.run("var hits=0").unwrap();
    let data = engine
        .compile_aot("side.js", "var marker=42; var hits=hits+1;")
        .unwrap();
    assert!(!data.is_empty());
    let check = engine
        .run("hits===0 && typeof marker==='undefined'")
        .unwrap();
    assert!(matches!(check.value.data(), ValueData::Boolean(true)));
    // A JS throw during execution must not prevent object emission.
    assert!(engine.compile_aot("throw.js", "1n+2").is_ok());
}

#[test]
fn emits_the_same_object_from_an_existing_compilation() {
    let engine = Engine::new(EngineConfig {
        mode: ExecutionMode::Aot,
        ..EngineConfig::default()
    });
    let script = engine
        .compile_named("answer.js", "40+2", ProgramKind::Script)
        .unwrap();
    let bytes = engine.emit_object(&script).unwrap();
    assert_eq!(bytes, engine.compile_aot("answer.js", "40+2").unwrap());
    let module = engine
        .compile_named("answer.mjs", "40+2", ProgramKind::Module)
        .unwrap();
    assert!(matches!(
        engine.emit_object(&module),
        Err(EngineError::Fault(_))
    ));
    assert!(matches!(
        engine.compile_aot("bad.js", "let = ;"),
        Err(EngineError::Compile(_))
    ));
}
