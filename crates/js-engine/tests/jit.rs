//! End-to-end checks distinguish entering generated code, taking an operation
//! slow path and interpreting an entire function.
#![cfg(feature = "jit")]

use js_bytecode::Opcode;
use js_engine::{
    Engine, EngineConfig, EngineError, ExecutionMode, JitFallback, JitStats, MemoryModuleLoader,
};
use js_runtime::value::ValueData;
use js_syntax::ProgramKind;

fn jit(threshold: u64) -> Engine {
    Engine::new(EngineConfig {
        mode: ExecutionMode::Jit,
        jit_threshold: threshold,
        ..EngineConfig::default()
    })
}

fn stat(engine: &Engine, name: &str) -> JitStats {
    let mut matching = engine.jit_stats().into_iter().filter(|s| s.name == name);
    let stat = matching.next().unwrap_or_else(|| panic!("missing {name}"));
    assert!(matching.next().is_none(), "ambiguous function {name}");
    stat
}

fn number(engine: &mut Engine, script: &str) -> f64 {
    let result = engine.run(script).unwrap();
    assert_eq!(result.mode, ExecutionMode::Jit);
    match result.value.data() {
        ValueData::Integer(i) => f64::from(*i),
        ValueData::Number(n) => *n,
        other => panic!("expected JS Number, got {other:?}"),
    }
}

#[test]
fn compiled_script_entry_and_interpreter_mode_are_distinct() {
    let mut engine = jit(16);
    assert_eq!(number(&mut engine, "40+2"), 42.0);
    let main = stat(&engine, "<main>");
    assert_eq!((main.native_entries, main.interpreted_calls), (1, 0));
    assert!(main.fallbacks.is_empty());
    let mut interpreter = Engine::default_interpreter();
    interpreter.run("40+2").unwrap();
    assert!(interpreter.jit_stats().is_empty());
}

#[test]
fn forced_jit_reuses_add_and_only_coerces_non_numbers() {
    let mut engine = jit(1);
    let script = "function add(a,b){return a+b} for(let i=0;i<20;i++)add(40,2); add(40,2)";
    assert_eq!(number(&mut engine, script), 42.0);
    let add = stat(&engine, "add");
    assert_eq!(add.calls, 21);
    assert_eq!(add.native_entries, 21);
    assert_eq!(add.numeric_slow_paths, 0);
    assert_eq!(add.compilation_attempts, 1);
    let main = stat(&engine, "<main>");
    assert_eq!(main.interpreted_calls, 1);
    assert_eq!(main.native_entries, 0);
    assert!(matches!(
        main.fallbacks[..],
        [(
            JitFallback::Unsupported {
                opcode: Opcode::Call,
                ..
            },
            1
        )]
    ));

    let value = engine.run("add('4',2)").unwrap().value;
    assert!(matches!(value.data(), ValueData::String(s) if s.as_str() == "42"));
    assert_eq!(number(&mut engine, "add(40,2)"), 42.0);
    let add = stat(&engine, "add");
    assert_eq!((add.native_entries, add.interpreted_calls), (23, 0));
    assert_eq!((add.compilation_attempts, add.numeric_slow_paths), (1, 1));
}

#[test]
fn cold_calls_warm_up_across_runs_and_compile_at_the_threshold() {
    let mut engine = jit(3);
    engine
        .run("function inc(x){return x+1} inc(0); inc(1)")
        .unwrap();
    let cold = stat(&engine, "inc");
    assert_eq!((cold.native_entries, cold.compilation_attempts), (0, 0));
    assert_eq!(cold.fallbacks, [(JitFallback::Cold, 2)]);
    assert_eq!(number(&mut engine, "inc(41)"), 42.0);
    assert_eq!(number(&mut engine, "inc(10)"), 11.0);
    let hot = stat(&engine, "inc");
    assert_eq!(hot.code_id, cold.code_id);
    assert_eq!(
        (hot.native_entries, hot.interpreted_calls, hot.calls),
        (2, 2, 4)
    );
    assert_eq!(hot.compilation_attempts, 1);
}

#[test]
fn code_id_isolates_identical_names_and_function_indices() {
    let mut engine = jit(1);
    for (file, source) in [
        ("first.js", "function f(x){return x+1} var old=f; f(1)"),
        ("second.js", "function f(x){return x*10} f(1)"),
    ] {
        engine.run_named(file, source, ProgramKind::Script).unwrap();
    }
    assert_eq!(number(&mut engine, "old(1)+f(4)"), 42.0);
    let rows: Vec<_> = engine
        .jit_stats()
        .into_iter()
        .filter(|s| s.name == "f")
        .collect();
    assert_eq!(rows.len(), 2);
    assert_ne!(rows[0].code_id, rows[1].code_id);
    assert_eq!(rows[0].function_index, rows[1].function_index);
    assert_eq!(rows[0].source.as_deref(), Some("first.js"));
    assert_eq!(rows[1].source.as_deref(), Some("second.js"));
    for row in rows {
        assert_eq!((row.compilation_attempts, row.native_entries), (1, 2));
    }
}

#[test]
fn unsupported_body_falls_back_before_effects_and_is_not_recompiled() {
    let mut engine = jit(1);
    let text = r#"
        let hits = 0;
        let o = { valueOf(){ hits++; return 40 }, y: 2 };
        function read(x){ let prefix=x+0; return prefix+x.y }
        read(o); read(o); hits
    "#;
    assert_eq!(number(&mut engine, text), 2.0);
    let read = stat(&engine, "read");
    assert_eq!((read.native_entries, read.interpreted_calls), (0, 2));
    assert_eq!(read.compilation_attempts, 1);
    assert!(
        matches!(read.fallbacks[..], [(JitFallback::Unsupported { opcode: Opcode::GetNamedProp, pc }, 2)] if pc > 0)
    );
}

#[test]
fn reentrant_conversion_keeps_the_outer_code_alive_and_does_not_replay() {
    let mut engine = jit(1);
    let text = r#"
        let hits=0;
        function plus(x){return x+1}
        let result=plus({valueOf(){hits++;return plus(39)}});
        result + hits
    "#;
    assert_eq!(number(&mut engine, text), 42.0);
    let plus = stat(&engine, "plus");
    assert_eq!((plus.native_entries, plus.numeric_slow_paths), (2, 1));
    assert_eq!(plus.compilation_attempts, 1);
    assert_eq!(stat(&engine, "valueOf").interpreted_calls, 1);
}

#[test]
fn throwing_conversion_returns_to_the_callers_catch_once() {
    let mut engine = jit(1);
    let text = r#"
        let hits=0;
        function plus(x){return x+1}
        try { plus({valueOf(){hits++;throw 41}}) } catch (e) { hits+e }
    "#;
    assert_eq!(number(&mut engine, text), 42.0);
    assert_eq!(stat(&engine, "plus").native_entries, 1);
    assert_eq!(number(&mut engine, "hits"), 1.0);
    assert_eq!(number(&mut engine, "plus(41)"), 42.0);
}

#[test]
fn native_exception_retains_definition_and_caller_across_scripts() {
    let mut engine = jit(1);
    engine
        .run_named(
            "def.js",
            "function add(a,b){\n return a+b;\n}",
            ProgramKind::Script,
        )
        .unwrap();
    let err = engine
        .run_named("call.js", "add(1n, 2)", ProgramKind::Script)
        .unwrap_err();
    let EngineError::Exception(e) = err else {
        panic!("{err}")
    };
    assert_eq!(e.stack[0].function, "add");
    assert_eq!(e.stack[0].source.as_ref().unwrap().name, "def.js");
    assert_eq!(e.stack[1].source.as_ref().unwrap().name, "call.js");
    assert!(e.to_string().contains("def.js:2:9"), "{e}");
    assert_eq!(stat(&engine, "add").native_entries, 1);
}

#[test]
fn native_loop_obeys_the_shared_step_budget() {
    let mut engine = Engine::new(EngineConfig {
        mode: ExecutionMode::Jit,
        jit_threshold: 1,
        max_steps: 100,
        ..EngineConfig::default()
    });
    let err = engine
        .run("function spin(){while(true){}} spin()")
        .unwrap_err();
    let EngineError::Fault(e) = err else {
        panic!("{err}")
    };
    assert!(e.message.contains("step budget exceeded"));
    assert_eq!(e.stack[0].function, "spin");
    assert_eq!(stat(&engine, "spin").native_entries, 1);
    assert_eq!(number(&mut engine, "21*2"), 42.0);
}

#[test]
fn mixed_execution_charges_each_bytecode_once() {
    let text = "function add(a,b){return a+b} add(40,2)";
    let module = jit(1).compile(text).unwrap().bytecode;
    let steps = module.main.code.len() as u64 + 4; // two loads, Add, Return
    for threshold in [1, 100] {
        let mut config = EngineConfig {
            mode: ExecutionMode::Jit,
            jit_threshold: threshold,
            max_steps: steps,
            ..EngineConfig::default()
        };
        assert_eq!(number(&mut Engine::new(config.clone()), text), 42.0);
        config.max_steps -= 1;
        assert!(
            matches!(Engine::new(config).run(text), Err(EngineError::Fault(e)) if e.message.contains("budget"))
        );
    }
}

#[test]
fn constructors_and_suspended_functions_keep_vm_semantics() {
    let mut engine = jit(1);
    let text = r#"
        function f(){return 40}
        async function a(){return 1}
        function* g(){yield 2}
        new f(); a(); f()+g().next().value
    "#;
    assert_eq!(number(&mut engine, text), 42.0);
    let f = stat(&engine, "f");
    assert_eq!(f.fallbacks, [(JitFallback::Constructor, 1)]);
    assert_eq!((f.calls, f.heat), (2, 1));
    assert_eq!(f.native_entries, 1);
    assert_eq!(stat(&engine, "a").fallbacks, [(JitFallback::Async, 1)]);
    assert_eq!(stat(&engine, "g").fallbacks, [(JitFallback::Generator, 1)]);
}

#[test]
fn module_graph_stays_in_vm_and_script_calls_still_compile() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert(
        "m.js",
        "export function get(){return 40} globalThis.get=get;",
    );
    let mut engine = jit(1);
    engine.run_module("m.js", &loader).unwrap();
    assert_eq!(
        number(&mut engine, "function inc(x){return x+2} inc(get())"),
        42.0
    );
    assert_eq!(stat(&engine, "get").fallbacks, [(JitFallback::Module, 1)]);
    assert_eq!(stat(&engine, "inc").native_entries, 1);
}

#[test]
fn gc_request_in_a_conversion_preserves_live_values_and_the_return_register() {
    let mut engine = jit(1);
    engine.install_test262_harness();
    let text = r#"
        function keep(x, live){let n=x+2; return live}
        let obj=keep({valueOf(){ $262.gc(); return 40 }}, {answer:42});
        obj.answer
    "#;
    assert_eq!(number(&mut engine, text), 42.0);
    let keep = stat(&engine, "keep");
    assert_eq!((keep.native_entries, keep.numeric_slow_paths), (1, 1));
    assert_eq!(number(&mut engine, "obj.answer"), 42.0);
}

#[test]
fn nested_callbacks_charge_the_outer_budget_and_retain_the_faulting_frame() {
    let mut engine = Engine::new(EngineConfig {
        mode: ExecutionMode::Jit,
        jit_threshold: 1,
        max_steps: 80,
        ..EngineConfig::default()
    });
    let text = "function f(a){return a+1} f({valueOf(){while(true){}}})";
    let err = engine.run(text).unwrap_err();
    let EngineError::Fault(e) = err else {
        panic!("{err}")
    };
    assert!(e.message.contains("step budget exceeded"));
    assert_eq!(e.stack[0].function, "valueOf");
    assert_eq!(e.stack[1].function, "f");
    assert_eq!(stat(&engine, "f").numeric_slow_paths, 1);
    assert_eq!(stat(&engine, "valueOf").native_entries, 1);
}

#[test]
fn native_code_can_return_through_a_builtin_callback() {
    let mut engine = jit(1);
    assert_eq!(
        number(
            &mut engine,
            "[10,20,40].map(function plus(x){return x+2})[2]"
        ),
        42.0
    );
    let plus = stat(&engine, "plus");
    assert_eq!((plus.native_entries, plus.compilation_attempts), (3, 1));
}

#[test]
fn native_script_results_match_the_interpreter() {
    for text in [
        "let i=0; while(i<10)i++; i",
        "1 / -0",
        "0/0 === 0/0",
        "2147483647 + 1",
        "1n + 41n",
        "'4' + 2",
        "null ?? 42",
        "if (true) 42; else 0;",
    ] {
        let expected = Engine::default_interpreter().run(text).unwrap().value;
        let mut engine = jit(1);
        let got = engine.run(text).unwrap().value;
        assert_eq!(stat(&engine, "<main>").native_entries, 1, "{text}");
        match (expected.data(), got.data()) {
            (ValueData::Number(a), ValueData::Number(b)) => {
                assert_eq!(a.to_bits(), b.to_bits(), "{text}")
            }
            (ValueData::Number(a), ValueData::Integer(b)) => {
                assert_eq!(a.to_bits(), f64::from(*b).to_bits(), "{text}")
            }
            (ValueData::Integer(a), ValueData::Integer(b)) => assert_eq!(a, b, "{text}"),
            (ValueData::Integer(a), ValueData::Number(b)) => {
                assert_eq!(f64::from(*a).to_bits(), b.to_bits(), "{text}")
            }
            (ValueData::BigInt(a), ValueData::BigInt(b)) => {
                assert_eq!(*a.borrow(), *b.borrow(), "{text}")
            }
            (ValueData::String(a), ValueData::String(b)) => assert_eq!(a, b, "{text}"),
            (ValueData::Boolean(a), ValueData::Boolean(b)) => assert_eq!(a, b, "{text}"),
            _ => panic!("different values for {text}: {expected:?} vs {got:?}"),
        }
    }
}
