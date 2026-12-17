//! Cross-backend checks. The linked case runs through scripts/test-modes.py.
use js_engine::{
    Engine, EngineConfig, EngineError, ExecutionMode, ExecutionOutcome, MemoryModuleLoader,
};
use js_syntax::ProgramKind;

fn engine(mode: ExecutionMode) -> Engine {
    Engine::new(EngineConfig {
        mode,
        jit_threshold: 1,
        max_steps: 10_000,
        ..Default::default()
    })
}

fn execution_modes() -> impl Iterator<Item = ExecutionMode> {
    [ExecutionMode::Interpret, ExecutionMode::Jit]
        .into_iter()
        .filter(|mode| *mode != ExecutionMode::Jit || cfg!(feature = "jit"))
}

#[test]
fn run_and_execute_keep_the_same_error_categories() {
    for mode in execution_modes() {
        for (src, expected) in [
            ("let = ;", "compile"),
            ("1n + 2", "exception"),
            ("while(true) {}", "fault"),
        ] {
            let run = engine(mode).run(src).unwrap_err();
            let ExecutionOutcome::Failed(execute) = engine(mode).execute(src) else {
                panic!("unexpected success in {mode:?}: {src}")
            };
            for error in [&run, &execute] {
                let category = match error {
                    EngineError::Compile(_) => "compile",
                    EngineError::Exception(e) => {
                        assert_eq!(e.value.error_name().as_deref(), Some("TypeError"));
                        "exception"
                    }
                    EngineError::Fault(e) if e.message.contains("budget exceeded") => "fault",
                    _ => panic!("{error}"),
                };
                assert_eq!(category, expected, "{mode:?} {src}");
            }
            assert_eq!(run.to_string(), execute.to_string());
        }
        // The classic Script APIs have no module resolver. Exercise the fourth
        // error category at the host loader boundary.
        assert!(matches!(
            engine(mode).run_module("missing.js", &MemoryModuleLoader::new()),
            Err(EngineError::Module(_))
        ));
    }

    let mut aot = engine(ExecutionMode::Aot);
    assert!(matches!(aot.run("42"), Err(EngineError::Fault(_))));
    assert!(matches!(
        aot.execute("42"),
        ExecutionOutcome::Failed(EngineError::Fault(_))
    ));
    let loader = MemoryModuleLoader::new();
    assert!(matches!(
        aot.run_module("main.js", &loader),
        Err(EngineError::Module(_))
    ));
    let error = aot
        .run_script_with_loader("app.js", "import('./dep.js')", &loader)
        .unwrap_err();
    let ExecutionOutcome::Failed(other) =
        aot.execute_script_with_loader("app.js", "import('./dep.js')", &loader)
    else {
        panic!("AOT cannot execute dynamic imports")
    };
    assert!(matches!(error, EngineError::Module(_)));
    assert!(matches!(other, EngineError::Module(_)));
    assert_eq!(error.to_string(), other.to_string());
}

#[test]
fn cross_file_stack_retains_the_throw_site_and_caller() {
    let mut traces = Vec::new();
    for mode in execution_modes() {
        let mut engine = engine(mode);
        engine
            .run_named(
                "math.js",
                "function plus(a,b){\n return a+b;\n}",
                ProgramKind::Script,
            )
            .unwrap();
        let ExecutionOutcome::Failed(EngineError::Exception(e)) =
            engine.execute_named("caller.js", "\nplus(1n, 2)", ProgramKind::Script)
        else {
            panic!("expected TypeError for {mode:?}")
        };
        assert_eq!(e.value.error_name().as_deref(), Some("TypeError"));
        let trace: Vec<_> = e
            .stack
            .iter()
            .map(|frame| {
                let source = frame.source.as_ref().unwrap();
                let loc = source.loc(frame.span.start);
                (
                    frame.function.as_str(),
                    source.name.as_str(),
                    loc.line,
                    loc.column,
                )
            })
            .collect();
        assert_eq!(
            trace,
            [("plus", "math.js", 2, 9), ("<main>", "caller.js", 2, 1)]
        );
        traces.push(e.to_string());
        #[cfg(feature = "jit")]
        if mode == ExecutionMode::Jit {
            assert!(engine
                .jit_stats()
                .iter()
                .any(|f| f.name == "plus" && f.native_entries == 1));
        }
    }
    assert!(traces.iter().all(|t| t == &traces[0]));
}

#[test]
fn static_and_dynamic_imports_share_host_semantics() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert("dep.js", "export const answer=42;");
    loader.insert("main.js", "import {answer} from './dep.js'; answer");
    for mode in execution_modes() {
        let mut engine = engine(mode);
        let result = engine.run_module("main.js", &loader).unwrap();
        assert_eq!(format!("{:?}", result.value), "Integer(42)");
        let source = "var seen=0; import('./dep.js').then(ns=>{seen=ns.answer})";
        let result = engine.execute_script_with_loader("app.js", source, &loader);
        assert!(
            matches!(result, ExecutionOutcome::Completed(_)),
            "{result:?}"
        );
        assert_eq!(
            format!("{:?}", engine.run("seen").unwrap().value),
            "Integer(42)"
        );
        #[cfg(feature = "jit")]
        if mode == ExecutionMode::Jit {
            let stats = engine.jit_stats();
            assert!(stats.iter().any(|f| f
                .fallbacks
                .iter()
                .any(|(r, _)| matches!(r, js_engine::JitFallback::Module))));
            assert!(stats
                .iter()
                .any(|f| f.source.as_deref() == Some("app.js") && f.interpreted_calls > 0));
        }
    }
    #[cfg(feature = "aot")]
    assert!(matches!(
        engine(ExecutionMode::Aot).compile_aot("app.js", "import('./dep.js')"),
        Err(EngineError::Fault(e)) if e.message.contains("DynamicImport")
    ));
}

#[cfg(all(feature = "jit", feature = "aot"))]
#[test]
fn unsupported_bodies_are_interpreted_by_jit_and_rejected_by_aot() {
    use js_bytecode::Opcode;
    for (src, opcode) in [
        ("var o={x:42}; o.x", Opcode::NewObject),
        ("function f(x){return x+2} f(40)", Opcode::Call),
        ("try {throw 42} catch (e) {e}", Opcode::TryBegin),
    ] {
        let expected = engine(ExecutionMode::Interpret).run(src).unwrap().value;
        let mut jit = engine(ExecutionMode::Jit);
        let got = jit.run(src).unwrap().value;
        assert_eq!(format!("{got:?}"), format!("{expected:?}"));
        let stats = jit.jit_stats();
        assert_eq!(stats[0].interpreted_calls, 1);
        assert_eq!(stats[0].native_entries, 0);
        assert!(
            matches!(stats[0].fallbacks.as_slice(), [(js_engine::JitFallback::Unsupported { opcode: op, .. }, 1)] if *op == opcode),
            "{stats:?}"
        );
        let error = engine(ExecutionMode::Aot)
            .compile_aot("case.js", src)
            .unwrap_err();
        assert!(
            matches!(&error, EngineError::Fault(e) if e.message.contains(&format!("{opcode:?}"))),
            "{error}"
        );
    }
}

// scripts/test-modes.py links this test once per object. Every invocation has
// the same source identity, including the code already compiled into the object.
#[cfg(justscript_linked)]
#[test]
fn linked_script_matches_both_vm_modes() {
    use js_runtime::value::{Value, ValueData};

    unsafe extern "C" {
        fn justscript_entry(ctx: *mut std::ffi::c_void) -> u32;
    }

    // Normalize only the VM's integer optimization. Preserve signed zero, NaN,
    // exact string code units and the distinction between Number and BigInt.
    fn primitive(value: &Value) -> String {
        match value.data() {
            ValueData::Integer(i) => format!("number:{i}"),
            ValueData::Number(n) => format!("number:{n}"),
            ValueData::String(s) => format!("string:{:?}", s.code_units()),
            ValueData::BigInt(n) => format!("bigint:{}", n.borrow().0),
            ValueData::Undefined | ValueData::Null | ValueData::Boolean(_) => format!("{value:?}"),
            _ => panic!("unexpected completion {value:?}"),
        }
    }

    let src = std::fs::read_to_string("case.js").unwrap();
    let expected = std::env::var("EXPECTED_RESULT").unwrap();
    let hits = std::env::var("EXPECTED_HITS").unwrap();
    let mut traces = Vec::new();
    for mode in [
        ExecutionMode::Interpret,
        ExecutionMode::Jit,
        ExecutionMode::Aot,
    ] {
        // The AOT host also needs the interpreter for the post-run probe.
        let mut engine = if mode == ExecutionMode::Aot {
            Engine::default_interpreter()
        } else {
            engine(mode)
        };
        let result = if mode == ExecutionMode::Aot {
            // SAFETY: the test driver links a fresh object generated by the
            // same workspace for the host, kept alive throughout the call.
            unsafe { engine.run_linked(justscript_entry) }
        } else {
            engine
                .run_named("case.js", &src, ProgramKind::Script)
                .map(|r| r.value)
        };
        if mode == ExecutionMode::Jit {
            let stats = engine.jit_stats();
            assert_eq!(stats.len(), 1);
            assert_eq!(
                (stats[0].native_entries, stats[0].interpreted_calls),
                (1, 0)
            );
        }
        let observed = match result {
            Ok(v) => primitive(&v),
            Err(EngineError::Exception(e)) => {
                assert_eq!(e.stack.len(), 1);
                let frame = &e.stack[0];
                let source = frame.source.as_ref().unwrap();
                assert_eq!(source.name, "case.js");
                assert_eq!(frame.function, "<main>");
                let loc = source.loc(frame.span.start);
                traces.push(e.to_string());
                format!(
                    "{}:{}:{}",
                    e.value.error_name().unwrap(),
                    loc.line,
                    loc.column
                )
            }
            Err(e) => panic!("{mode:?}: {e}"),
        };
        assert_eq!(observed, expected, "{mode:?}: {src}");
        // Observe effects in the same realm, including after abrupt completion.
        let probe = engine.run("typeof hits==='undefined' ? -1 : hits").unwrap();
        assert_eq!(
            primitive(&probe.value),
            format!("number:{hits}"),
            "{mode:?}: {src}"
        );
    }
    assert!(traces.iter().all(|t| t == &traces[0]), "{traces:?}");
}
