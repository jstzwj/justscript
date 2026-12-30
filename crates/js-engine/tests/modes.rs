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
fn primitive_register_results_and_coercion_order() {
    for mode in execution_modes() {
        for script in [
            "Object.is(-1 * 0, -0) && Object.is(0 * -1, -0) && Object.is(0 * 1, 0)",
            "Object.is(-0 + -0, -0) && 1 / (+(-0)) === -Infinity && !(0/0 >= 0)",
            "let i=2147483647; ++i === 2147483648 && --i === 2147483647",
            "(-1 >>> 32) === 4294967295 && (1 << -1) === -2147483648 && (~0) === -1",
            "let s=''; let x={valueOf(){s+='x';return 3}}, y={valueOf(){s+='y';return 5}}; (x^y)===6 && s==='xy'",
            "let n=0; try { 1n >>> 0n } catch(e) { if(e instanceof TypeError) n++ } n===1",
        ] {
            let value = engine(mode).run(script).unwrap().value;
            assert!(matches!(value.data(), js_runtime::value::ValueData::Boolean(true)), "{mode:?}: {script}");
        }
    }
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
            for name in ["dep.js", "main.js", "app.js"] {
                assert!(
                    stats.iter().any(|f| f.source.as_deref() == Some(name)
                        && f.native_entries > 0
                        && f.interpreted_calls == 0),
                    "{stats:?}"
                );
            }
        }
    }
}

#[test]
fn module_resumption_preserves_live_imports_and_import_meta() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert("dep.js", "export let n=40; export function inc(){n++}");
    loader.insert(
        "main.js",
        r#"
        import {inc,n} from './dep.js';
        const meta=import.meta;
        inc();
        const ns=await import('./dep.js');
        ns.inc();
        if (meta !== import.meta || n !== ns.n) throw 0;
        n"#,
    );
    for mode in execution_modes() {
        let mut e = engine(mode);
        let value = e.run_module("main.js", &loader).unwrap().value;
        assert_eq!(format!("{value:?}"), "Integer(42)");
        #[cfg(feature = "jit")]
        if mode == ExecutionMode::Jit {
            let stats = e.jit_stats();
            assert!(stats
                .iter()
                .any(|f| f.name == "inc" && f.native_entries == 2));
            assert_eq!(
                stats
                    .iter()
                    .filter(|f| f.function_index == 0)
                    .map(|f| f.native_entries)
                    .sum::<u64>(),
                2
            );
        }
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
    let case = std::env::var("CASE_NAME").unwrap();
    let hits = std::env::var("EXPECTED_HITS").unwrap();
    let counts: Vec<u64> =
        serde_json::from_str(&std::env::var("EXPECTED_ENTRIES").unwrap()).unwrap();
    let expected_ic: Option<[u64; 5]> =
        serde_json::from_str(&std::env::var("EXPECTED_IC").unwrap()).unwrap();
    let check_site = |ic: js_engine::CallIcStats| {
        if case.starts_with("site-") {
            assert!(ic.hits > 0 && ic.fills > 0, "{case}: {ic:?}");
            if matches!(case.as_str(), "site-compact" | "site-nested-compact" | "site-numeric-builtin") {
                assert!(ic.compact_methods > 0, "{case}: {ic:?}");
            }
            assert_eq!(
                ic.leaf_calls > 0,
                matches!(case.as_str(), "site-fixed" | "site-poly" | "site-coercion"),
                "{case}: {ic:?}"
            );
        }
    };
    let check_optimized = |opt: &[js_engine::OptimizationStats]| {
        let total = |f: fn(&js_engine::OptimizationStats) -> u64| opt.iter().map(f).sum::<u64>();
        match case.as_str() {
            "opt-new" | "opt-new-apply" => {
                for stats in &opt[1..] {
                    assert!(stats.initializer_inlines > 0 && stats.initializer_inlines <= stats.inlined_calls, "{case}: {opt:?}");
                }
            }
            "site-fixed" | "site-coercion" | "opt-rebind" | "opt-inline" => {
                assert!(total(|o| o.inlined_calls) > 0, "{case}: {opt:?}");
            }
            "site-poly" => {
                assert!(
                    opt[1].inlined_calls > 0 && opt[2].inlined_calls > 0,
                    "{opt:?}"
                );
            }
            "opt-sum" | "opt-countdown" => {
                assert_eq!(total(|o| o.loop_iterations), 9, "{case}: {opt:?}");
                assert_eq!(total(|o| o.integer_branches), 2);
            }
            "perf-mask" | "perf-down" => {
                let trips = if case == "perf-mask" { 8 } else { 4 };
                assert_eq!(total(|o| o.element_adds), trips - 1);
                assert_eq!(total(|o| o.integer_branches), trips + 1);
            }
            "tier-product" => assert_eq!(total(|o| o.loop_iterations), 5),
            "tier-ssa" => assert!(total(|o| o.inlined_calls) > 0),
            "tier-fields" => assert_eq!(total(|o| o.field_adds), 10),
            "tier-projection" => assert_eq!(total(|o| o.elided_allocations), 2),
            "tier-escape" => assert_eq!(total(|o| o.elided_allocations), 0),
            "opt-elements" => assert_eq!(total(|o| o.element_adds), 3),
            "opt-hole" => assert_eq!(total(|o| o.element_adds), 2),
            "opt-fields" => assert_eq!(total(|o| o.field_updates), 9),
            "opt-captured" | "opt-widen" => assert_eq!(total(|o| o.loop_iterations), 0),
            _ => {}
        }
    };
    // The two constructor cases both perform exactly two property
    // operations per activation (two stores, or method and apply loads).
    // Tiered calls and initializer inlines complete them without IC probes.
    // Count each operation once, regardless of how early a backend inlines.
    let constructors = matches!(case.as_str(), "opt-new" | "opt-new-apply");
    let check_constructor = |i: usize, ic: js_engine::PropertyIcStats, optimized: u64| {
        let wrapper = case == "opt-new-apply" && i == 1;
        assert!(ic.prototype_hits <= ic.load_hits && ic.fills <= ic.misses, "{ic:?}");
        assert_eq!(ic.dense_hits, 0);
        assert_eq!(if wrapper { ic.store_hits } else { ic.load_hits }, 0);
        assert_eq!(
            ic.store_hits + ic.load_hits + ic.misses + 2 * optimized,
            2 * counts[i],
            "{case} function {i}, {ic:?}, optimized {optimized}"
        );
    };
    let mut jit_ic = vec![js_engine::PropertyIcStats::default(); counts.len()];
    let mut traces = Vec::new();
    for mode in [
        ExecutionMode::Interpret,
        ExecutionMode::Jit,
        ExecutionMode::Aot,
    ] {
        // The AOT host also needs the interpreter for the post-run probe.
        let mut engine = Engine::new(EngineConfig {
            mode: if mode == ExecutionMode::Aot {
                ExecutionMode::Interpret
            } else {
                mode
            },
            jit_threshold: 1,
            max_steps: 100_000_000,
            ..Default::default()
        });
        if case == "host-null-checks" {
            engine.install_test262_harness();
        }
        if case == "bridge" {
            // Function 1 of a different script must not pick up entry 1 of
            // the linked table. The JIT uses the defining script's own entry.
            engine
                .run_named(
                    "bridge.js",
                    "function bridge(f,x){/x/;try{return f([x][0])}catch(e){throw e}}",
                    ProgramKind::Script,
                )
                .unwrap();
        }
        let result = if mode == ExecutionMode::Aot {
            // SAFETY: the test driver links a fresh object generated by the
            // same workspace for the host, kept alive throughout the call.
            let (result, stats) = unsafe { engine.run_linked_profiled(justscript_entry) };
            check_optimized(&stats.optimizations);
            let activations: Vec<_> = stats
                .entries
                .iter()
                .zip(&stats.optimizations)
                .map(|(entries, opt)| entries + opt.inlined_calls)
                .collect();
            assert_eq!(activations, counts, "AOT: {src}");
            check_site(stats.call_ic[0]);
            if constructors {
                assert_eq!(stats.property_ic.len(), jit_ic.len());
                assert_eq!(stats.property_ic[0], jit_ic[0], "{case} caller probes");
                for (i, ic) in stats.property_ic.iter().copied().enumerate().skip(1) {
                    check_constructor(i, ic, stats.optimizations[i].initializer_inlines);
                }
            } else {
                assert_eq!(stats.property_ic, jit_ic, "AOT and JIT probes: {src}");
            }
            if let Some(expected) = expected_ic {
                let mut totals = [0; 5];
                for ic in &jit_ic {
                    totals[0] += ic.load_hits;
                    totals[1] += ic.store_hits;
                    totals[2] += ic.dense_hits;
                    totals[3] += ic.misses;
                    totals[4] += ic.fills;
                }
                assert_eq!(totals, expected, "cache counters: {src}");
            }
            result
        } else {
            engine
                .run_named("case.js", &src, ProgramKind::Script)
                .map(|r| r.value)
        };
        if mode == ExecutionMode::Jit {
            let mut entries = vec![0; counts.len()];
            let mut optimizations = vec![js_engine::OptimizationStats::default(); counts.len()];
            let stats = engine.jit_stats();
            if case == "bridge" {
                assert!(stats
                    .iter()
                    .any(|f| f.name == "bridge" && f.native_entries == 1));
            }
            for f in stats
                .iter()
                .filter(|f| f.source.as_deref() == Some("case.js"))
            {
                assert_eq!(
                    (f.compilation_attempts, f.interpreted_calls),
                    (1, 0),
                    "{f:?}"
                );
                optimizations[f.function_index] = f.optimizations;
                entries[f.function_index] = f.native_entries + f.optimizations.inlined_calls;
                if f.function_index == 0 {
                    check_site(f.call_ic);
                }
                if constructors && f.function_index != 0 {
                    check_constructor(
                        f.function_index,
                        f.property_ic,
                        f.optimizations.initializer_inlines + f.function_entries + f.forwarded_calls,
                    );
                }
                jit_ic[f.function_index] = f.property_ic;
            }
            check_optimized(&optimizations);
            assert_eq!(entries, counts, "JIT: {src}");
        }
        let observed = match result {
            Ok(v) => primitive(&v),
            Err(EngineError::Exception(e)) => {
                assert_eq!(e.stack.last().unwrap().function, "<main>");
                if case == "nested-throw" {
                    assert_eq!(
                        e.stack
                            .iter()
                            .map(|s| s.function.as_str())
                            .collect::<Vec<_>>(),
                        ["inner", "middle", "<main>"]
                    );
                }
                let frame = &e.stack[0];
                let source = frame.source.as_ref().unwrap();
                assert_eq!(source.name, "case.js");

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
        if case == "bridge" {
            // The JS function stays callable after the linked invocation ends.
            assert_eq!(
                primitive(&engine.run("add(41)").unwrap().value),
                "number:43"
            );
        }
        if case == "escaped-instance" {
            // A private method still closes over its factory after unlink and GC.
            engine.install_test262_harness();
            assert_eq!(
                primitive(&engine.run("$262.gc(); saved.read()").unwrap().value),
                "number:42"
            );
        }
        if case == "escaped-await" {
            engine.install_test262_harness();
            engine.run("$262.gc(); release(2)").unwrap();
        }
        if case == "escaped-generator" {
            // The linked table is gone. The suspended frame must still own
            // its cells, registers and handler stack across a collection.
            engine.install_test262_harness();
            assert_eq!(
                primitive(&engine.run("$262.gc(); it.next(2).value").unwrap().value),
                "number:42"
            );
        }
        if case == "escaped-closure" {
            // No linked entry pointer is live here. The retained bytecode,
            // lexical cells and source must still be usable in this engine.
            engine.install_test262_harness();
            assert_eq!(
                primitive(&engine.run("$262.gc(); next(1)").unwrap().value),
                "number:43"
            );
        }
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

#[test]
fn finally_restores_the_original_throw_site_or_replaces_the_whole_trace() {
    for mode in execution_modes() {
        let mut engine = engine(mode);
        let source = "function cause(){\n  throw 1}\nfunction wrap(replace){\n  try{cause()}finally{\n    try{throw 2}catch(e){}\n    if(replace) throw 3\n  }\n}";
        engine
            .run_named("fn.js", source, ProgramKind::Script)
            .unwrap();
        for (call, expected, frames) in [
            (
                "wrap(false)",
                "Integer(1)",
                vec![("cause", 2), ("wrap", 4), ("<main>", 1)],
            ),
            ("wrap(true)", "Integer(3)", vec![("wrap", 6), ("<main>", 1)]),
        ] {
            let Err(EngineError::Exception(e)) =
                engine.run_named("call.js", call, ProgramKind::Script)
            else {
                panic!("{mode:?} expected throw")
            };
            assert_eq!(format!("{:?}", e.value), expected);
            let actual: Vec<_> = e
                .stack
                .iter()
                .map(|f| {
                    let source = f.source.as_ref().unwrap();
                    assert_eq!(
                        source.name,
                        if f.function == "<main>" {
                            "call.js"
                        } else {
                            "fn.js"
                        }
                    );
                    (f.function.as_str(), source.loc(f.span.start).line)
                })
                .collect();
            assert_eq!(actual, frames, "{mode:?}");
        }
    }
}

#[test]
fn nested_finalizers_preserve_completions_across_generator_suspension() {
    for mode in execution_modes() {
        let mut engine = engine(mode);
        engine.install_test262_harness();
        let src = r#"
            function* g(){
                try {return {x:42}}
                finally {try {throw 3} catch(e){yield e} finally {yield 4}}
            }
            let it=g();it.next();$262.gc();it.next();$262.gc();it.next().value.x
        "#;
        assert_eq!(
            format!("{:?}", engine.run(src).unwrap().value),
            "Integer(42)"
        );
    }
}

#[test]
fn independent_await_reactions_survive_gc_and_later_scripts() {
    for mode in execution_modes() {
        let mut e = engine(mode);
        e.install_test262_harness();
        e.run(
            r#"
            var hits=0, release, reject;
            async function f(p){
                let o={x:20};
                try {const n=await p;hits+=n} catch(e) {hits+=e}
                finally {await 0;hits+=o.x}
            }
            f(new Promise(r=>release=r))
        "#,
        )
        .unwrap();
        e.run("f(new Promise((_,r)=>reject=r));$262.gc()").unwrap();
        e.run("reject(1)").unwrap();
        assert_eq!(format!("{:?}", e.run("hits").unwrap().value), "Integer(21)");
        e.run("$262.gc();release(1);release(99)").unwrap();
        assert_eq!(format!("{:?}", e.run("hits").unwrap().value), "Integer(42)");
        #[cfg(feature = "jit")]
        if mode == ExecutionMode::Jit {
            let f = e.jit_stats().into_iter().find(|s| s.name == "f").unwrap();
            assert_eq!(
                (
                    f.native_entries,
                    f.compilation_attempts,
                    f.property_ic.load_hits
                ),
                (2, 1, 1)
            );
        }
    }
}

#[test]
fn async_generator_queue_can_outlive_the_creating_script() {
    for mode in execution_modes() {
        let mut e = engine(mode);
        e.install_test262_harness();
        e.run(
            r#"
            var hits=0, release;
            async function* g(){yield new Promise(r=>release=r);return 2}
            var it=g();
            it.next().then(r=>hits=r.value);
            it.next().then(r=>hits+=r.value);
        "#,
        )
        .unwrap();
        e.run("$262.gc();release(40)").unwrap();
        assert_eq!(format!("{:?}", e.run("hits").unwrap().value), "Integer(42)");
    }
}

#[test]
fn deep_super_calls_and_recursive_field_initializers_use_vm_frames() {
    for mode in execution_modes() {
        let mut engine = Engine::new(EngineConfig {
            mode,
            jit_threshold: 1,
            ..Default::default()
        });
        let src = r#"
            let C=class { constructor(x) { this.x=x } };
            for(let i=0; i<600; i++) C=class extends C {};
            let n=400;
            class Chain { x=n-- ? new Chain().x+1 : 0 }
            new C(20).x + new Chain().x"#;
        assert_eq!(
            format!("{:?}", engine.run(src).unwrap().value),
            "Integer(420)",
            "{mode:?}"
        );
    }
}
