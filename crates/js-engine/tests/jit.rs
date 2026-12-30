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
    assert_eq!(add.native_entries + add.optimizations.inlined_calls, 21);
    assert!(add.optimizations.inlined_calls > 0);
    assert_eq!(add.numeric_slow_paths, 0);
    assert_eq!(add.compilation_attempts, 1);
    let main = stat(&engine, "<main>");
    assert_eq!((main.interpreted_calls, main.native_entries), (0, 1));
    assert!(main.fallbacks.is_empty());

    let value = engine.run("add('4',2)").unwrap().value;
    assert!(matches!(value.data(), ValueData::String(s) if s.as_str() == "42"));
    assert_eq!(number(&mut engine, "add(40,2)"), 42.0);
    let add = stat(&engine, "add");
    assert_eq!(
        (
            add.native_entries + add.optimizations.inlined_calls,
            add.interpreted_calls
        ),
        (23, 0)
    );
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
fn regexp_literal_in_native_code_does_not_replay_coercion() {
    let mut engine = jit(1);
    let text = r#"
        let hits = 0;
        let o = { valueOf(){ hits++; return 40 }, y: 2 };
        function read(x){ let prefix=x+0; return prefix+x.y+/x/.test("x") }
        read(o); read(o); hits
    "#;
    assert_eq!(number(&mut engine, text), 2.0);
    let read = stat(&engine, "read");
    assert_eq!((read.native_entries, read.interpreted_calls), (2, 0));
    assert_eq!(read.compilation_attempts, 1);
    assert!(read.fallbacks.is_empty());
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
    assert_eq!(stat(&engine, "valueOf").native_entries, 1);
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
    assert!(f.fallbacks.is_empty());
    assert_eq!((f.calls, f.heat), (2, 2));
    assert_eq!((f.native_entries, f.compilation_attempts), (2, 1));
    for name in ["a", "g"] {
        assert_eq!(stat(&engine, name).native_entries, 1);
    }
}

#[test]
fn module_catch_pattern_awaits_and_closes_the_iterator() {
    let mut loader = MemoryModuleLoader::new();
    loader.insert(
        "m.js",
        "try {throw []} catch ([x = await 42]) {globalThis.answer=x}",
    );
    let mut engine = jit(1);
    engine.run_module("m.js", &loader).unwrap();
    assert_eq!(number(&mut engine, "answer"), 42.0);
}

#[test]
fn escaped_module_functions_keep_their_own_native_entries() {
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
    assert_eq!(stat(&engine, "get").native_entries, 1);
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

#[test]
fn native_callers_resume_after_interpreted_and_builtin_calls() {
    let mut engine = jit(2);
    engine.install_test262_harness();
    let source = r#"
        var hits=0;
        function native(x){return x+1}
        function interpreted(x){/x/;hits++; $262.gc(); try{return native(x.value)}catch(e){throw e}}
        function caller(x){if(!x)return 0;return Number(interpreted(x))+hits}
        native(1); caller(null); hits=0; caller({value:40})"#;
    assert_eq!(number(&mut engine, source), 42.0);
    for name in ["caller", "native"] {
        let f = stat(&engine, name);
        assert_eq!((f.native_entries, f.interpreted_calls), (1, 1), "{f:?}");
    }
    assert_eq!(stat(&engine, "interpreted").interpreted_calls, 1);
    assert_eq!(number(&mut engine, "hits"), 1.0);
}

#[test]
fn native_call_targets_are_resolved_at_each_invocation() {
    let mut engine = jit(1);
    let source = r#"
        function add(x){return x+1}
        function twice(x){return x*2}
        function apply(f,x){return f(x)}
        apply(add,1)+apply(twice,20)"#;
    assert_eq!(number(&mut engine, source), 42.0);
    assert_eq!(stat(&engine, "apply").native_entries, 2);
    assert!(
        matches!(engine.run("apply(null,1)"), Err(EngineError::Exception(e))
        if e.value.error_name().as_deref() == Some("TypeError") && e.stack[0].function == "apply")
    );
    assert_eq!(number(&mut engine, "apply(add,41)"), 42.0);
}

#[test]
fn recursion_uses_vm_frames_and_obeys_the_depth_limit() {
    let mut engine = jit(1);
    let source = "function recur(n){if(n===0)return 0;return 1+recur(n-1)} recur(800)";
    assert_eq!(number(&mut engine, source), 800.0);
    let f = stat(&engine, "recur");
    assert_eq!((f.native_entries, f.compilation_attempts), (801, 1));
    let err = engine.run("recur(3000)").unwrap_err();
    assert!(matches!(err, EngineError::Fault(e) if e.message.contains("call depth")));
    assert_eq!(number(&mut engine, "recur(42)"), 42.0);
}

#[test]
fn nested_native_throw_reaches_handler_after_regexp_literal_once() {
    let mut engine = jit(1);
    let script = r#"
        var hits=0;
        function inner(){return 1n+1}
        function outer(){return inner()+100}
        /x/; try {hits++; outer(); hits+=100} catch(e) { hits+=41 }
        hits"#;
    assert_eq!(number(&mut engine, script), 42.0);
    assert_eq!(stat(&engine, "outer").native_entries, 1);
    assert_eq!(stat(&engine, "inner").native_entries, 1);
    assert_eq!(stat(&engine, "<main>").native_entries, 1);
}

#[test]
fn property_caches_recheck_shapes_and_ignore_inherited_values() {
    let mut engine = jit(1);
    // A second layout in the same function, followed by demotion to
    // dictionary storage and a change on the prototype.
    let src = r#"
        function read(o){return o.x}
        var p={x:5},o={__proto__:p,x:1};
        read(o); read(o);
        o.z=4; read(o); read(o);
        delete o.x; read(o); p.x=42; read(o)
    "#;
    assert_eq!(number(&mut engine, src), 42.0);
    let f = stat(&engine, "read");
    assert_eq!(f.native_entries, 6);
    let ic = f.property_ic;
    assert_eq!((ic.load_hits, ic.misses, ic.fills), (2, 4, 2));
    assert_eq!(number(&mut engine, "read({x:21}) + read({x:21,z:0})"), 42.0);
    assert_eq!(stat(&engine, "read").property_ic.load_hits, 4);
}

#[test]
fn own_data_guards_reject_accessors_proxies_and_frozen_writes() {
    let mut engine = jit(1);
    let src = r#"
        function read(o){return o.x}
        var a={x:2}; read(a); read(a);
        var calls=0;
        var p=new Proxy(a,{get(o,k){calls++;return o[k]+18}});
        read(p)+read(p)+calls
    "#;
    assert_eq!(number(&mut engine, src), 42.0);
    let ic = stat(&engine, "read").property_ic;
    assert_eq!((ic.load_hits, ic.misses, ic.fills), (1, 3, 1));
    assert_eq!(
        number(
            &mut engine,
            r#"
        Object.defineProperty(a,"x",{get(){calls++;return 39}});
        read(a)+calls
    "#
        ),
        42.0
    );
    assert_eq!(stat(&engine, "read").property_ic.load_hits, 1);
    let err = engine
        .run(
            r#"
        function write(o,v){"use strict";o.x=v}
        var o={x:0}; write(o,1); write(o,2);
        Object.freeze(o); write(o,3)
    "#,
        )
        .unwrap_err();
    assert!(
        matches!(err, EngineError::Exception(e) if e.stack[0].function=="write"
        && e.value.error_name().as_deref()==Some("TypeError"))
    );
    assert_eq!(number(&mut engine, "o.x"), 2.0);
    let ic = stat(&engine, "write").property_ic;
    assert_eq!((ic.store_hits, ic.misses, ic.fills), (1, 2, 1));
}

#[test]
fn computed_keys_are_guarded_and_coercion_happens_once() {
    let mut engine = jit(1);
    assert_eq!(
        number(
            &mut engine,
            r#"
        function put(o,k,v){o[k]=v; return o[k]}
        var o={x:0,y:0};
        put(o,"x",2); put(o,"y",3); put(o,"y",40); o.x+o.y
    "#
        ),
        42.0
    );
    let ic = stat(&engine, "put").property_ic;
    assert_eq!((ic.load_hits, ic.store_hits, ic.fills), (1, 1, 4));
    assert_eq!(
        number(
            &mut engine,
            r#"
        function add(o,k){o[k]+=2;return o.x}
        var calls=0,key={toString(){calls++;return 'x'}};
        var obj={x:36}; add(obj,key);add(obj,key)+calls
    "#
        ),
        42.0
    );
    let ic = stat(&engine, "add").property_ic;
    assert_eq!((ic.load_hits, ic.store_hits), (2, 1));
    assert!(matches!(
        engine.run("add(null,key)"),
        Err(EngineError::Exception(_))
    ));
    assert_eq!(number(&mut engine, "calls"), 2.0);
}

#[test]
fn array_guards_check_live_slots_after_length_holes_and_redefinition() {
    let mut engine = jit(1);
    assert_eq!(
        number(
            &mut engine,
            r#"
        function at(a,i){return a[i]}
        function put(a,i,v){a[i]=v}
        var a=[0,0]; put(a,0,2); put(a,1,40);
        var total=at(a,0)+at(a,"1");
        delete a[1]; put(a,1,3); a.length=1;
        if(at(a,1)!==undefined) total=0;
        Object.defineProperty(a,"0",{get(){return 1}});
        total+at(a,0)-1
    "#
        ),
        42.0
    );
    let load = stat(&engine, "at").property_ic;
    let write = stat(&engine, "put").property_ic;
    assert_eq!((load.dense_hits, load.load_hits, load.misses), (1, 1, 3));
    assert_eq!(
        (write.dense_hits, write.store_hits, write.misses),
        (1, 1, 2)
    );
}

#[test]
fn property_cache_is_bounded_and_scoped_to_the_defining_script() {
    let mut engine = jit(1);
    assert_eq!(
        number(
            &mut engine,
            r#"
        function read(o){return o.x}
        var o={x:0};read(o);
        for(let i=0;i<6;i++){o["k"+i]=i;read(o)}
        read({x:42})
    "#
        ),
        42.0
    );
    let ic = stat(&engine, "read").property_ic;
    assert_eq!((ic.fills, ic.load_hits, ic.misses), (4, 1, 7));
    assert_eq!(
        number(&mut engine, "function read(o){return o.y} read({x:5,y:42})"),
        42.0
    );
    let stats = engine.jit_stats();
    let last = stats.iter().filter(|f| f.name == "read").last().unwrap();
    assert_eq!(last.property_ic.load_hits, 0);
    assert_eq!(last.property_ic.misses, 1);
}

#[test]
fn property_stores_keep_young_references_live_across_gc() {
    let mut engine = jit(1);
    engine.install_test262_harness();
    assert_eq!(
        number(
            &mut engine,
            r#"
        function save(o,a,v){o.x=v;a[0]=v}
        var a=[null],o={x:null};
        save(o,a,{}); $262.gc();
        save(o,a,{n:21}); $262.gc();
        o.x.n+a[0].n
    "#
        ),
        42.0
    );
    let ic = stat(&engine, "save").property_ic;
    assert_eq!((ic.store_hits, ic.dense_hits), (2, 1));
}

#[test]
fn warmed_property_ic_charges_the_same_budget_as_a_miss() {
    let src = "function f(o){o.x=20;return o.x} f({x:0})+f({x:0})+2";
    let module = jit(1).compile(src).unwrap().bytecode;
    let len = module.functions[0]
        .code
        .iter()
        .position(|i| i.op == Opcode::Return)
        .unwrap()
        + 1;
    let steps = (module.main.code.len() + 2 * len) as u64;
    for limit in [steps, steps - 1] {
        let mut engine = Engine::new(EngineConfig {
            mode: ExecutionMode::Jit,
            jit_threshold: 1,
            max_steps: limit,
            ..Default::default()
        });
        let result = engine.run(src);
        if limit == steps {
            assert_eq!(format!("{:?}", result.unwrap().value), "Integer(42)");
        } else {
            assert!(matches!(result, Err(EngineError::Fault(e)) if e.message.contains("budget")));
        }
        assert_eq!(stat(&engine, "f").property_ic.store_hits, 1);
    }
}

#[test]
fn accessor_reentry_can_use_the_same_cache_and_throw_with_a_stack() {
    let mut engine = jit(1);
    let result = number(
        &mut engine,
        r#"
        function read(o){return o.x}
        var a={x:40}, source={get x(){return read(a)+2}};
        read(a); read(source)
    "#,
    );
    assert_eq!(result, 42.0);
    let ic = stat(&engine, "read").property_ic;
    assert_eq!((ic.load_hits, ic.misses), (1, 2));
    let err = engine.run("read({get x(){return 1n+1}})").unwrap_err();
    let EngineError::Exception(e) = err else {
        panic!("{err}")
    };
    assert_eq!(e.value.error_name().as_deref(), Some("TypeError"));
    assert_eq!(
        e.stack
            .iter()
            .map(|f| f.function.as_str())
            .collect::<Vec<_>>(),
        ["get x", "read", "<main>"]
    );
    assert_eq!(number(&mut engine, "read(a)+2"), 42.0);
}

#[test]
fn inherited_method_uses_the_receiver_and_observes_replacement() {
    let mut engine = jit(1);
    assert_eq!(
        number(
            &mut engine,
            r#"
        function call(o){return o.f()}
        var p={f(){return this.x}}, o={__proto__:p,x:20};
        var first=call(o);
        p.f=function(){return this.x+2};
        first+call(o)
    "#
        ),
        42.0
    );
    let f = stat(&engine, "call");
    assert_eq!(f.native_entries, 2);
    // The prototype layout survives a value replacement. The cache
    // reloads the current method rather than reusing the first closure.
    assert_eq!((f.property_ic.load_hits, f.property_ic.misses), (1, 1));
    assert_eq!(f.property_ic.prototype_hits, 1);
}

#[test]
fn captured_contexts_outlive_their_frame_and_share_only_with_siblings() {
    let mut engine = jit(1);
    engine.install_test262_harness();
    let source = r#"
        function make(x) {
            function set(v) { x = v }
            function read() { return x.value }
            return {set, read}
        }
        var left = make({value:1}), right = make({value:2});
        left.read() + right.read()
    "#;
    assert_eq!(number(&mut engine, source), 3.0);
    assert_eq!(
        number(
            &mut engine,
            "$262.gc(); left.set({value:40}); $262.gc(); left.read()+right.read()"
        ),
        42.0
    );
    let f = stat(&engine, "read");
    assert_eq!(
        (
            f.compilation_attempts,
            f.native_entries,
            f.interpreted_calls
        ),
        (1, 4, 0)
    );
    assert_eq!(stat(&engine, "set").native_entries, 1);
    assert_eq!(stat(&engine, "make").native_entries, 2);
}

#[test]
fn captured_arguments_and_mutually_recursive_closures_keep_live_bindings() {
    let mut engine = jit(1);
    engine.install_test262_harness();
    let source = r#"
        function make(n) {
            function a(i){if(i<1)return n; return b(i-1)}
            function b(i){if(i<1)return n; return a(i-1)}
            arguments[0]=42;
            return a
        }
        var run=make(0); $262.gc();run(20)
    "#;
    assert_eq!(number(&mut engine, source), 42.0);
    for (name, count) in [("a", 11), ("b", 10), ("make", 1)] {
        assert_eq!(stat(&engine, name).native_entries, count);
    }
}

#[test]
fn saved_returns_and_throws_are_roots_across_gc_and_reentry() {
    let mut engine = jit(1);
    engine.install_test262_harness();
    let src = r#"
        function f(flag){
            try { if(flag) return {x:20}; throw {x:22} }
            finally {
                try { throw {x:1} } catch(inner) { $262.gc() }
                try { $262.gc() } finally { $262.gc() }
            }
        }
        var hits=0;
        try {hits+=f(true).x; f(false)}
        catch(e) {hits+=e.x}
        hits
    "#;
    assert_eq!(number(&mut engine, src), 42.0);
    assert_eq!(stat(&engine, "f").native_entries, 2);
    assert_eq!(stat(&engine, "<main>").native_entries, 1);
}

#[test]
fn interpreted_callee_unwinds_into_native_handler_without_replay() {
    let mut engine = jit(2);
    let src = r#"
        var hits=0;
        function slow(){ /x/;hits++;throw 40 }
        function caller(run){ if(!run)return; try{slow()} catch(e){return e} finally {hits++} }
        caller(false); caller(true)+hits
    "#;
    assert_eq!(number(&mut engine, src), 42.0);
    assert_eq!(stat(&engine, "slow").interpreted_calls, 1);
    assert_eq!(stat(&engine, "caller").native_entries, 1);
}

#[test]
fn budget_exhaustion_is_not_a_catchable_throw() {
    let mut engine = Engine::new(EngineConfig {
        mode: ExecutionMode::Jit,
        jit_threshold: 1,
        max_steps: 500,
        ..Default::default()
    });
    let src = "var hits=0; function f(){try{while(true){}}catch(e){hits++}finally{hits++}} f()";
    assert!(matches!(engine.run(src),Err(EngineError::Fault(e)) if e.message.contains("budget")));
    assert_eq!(stat(&engine, "f").native_entries, 1);
    assert_eq!(number(&mut engine, "hits"), 0.0);
}

#[test]
fn closure_creation_polls_for_gc_and_resumes_in_machine_code() {
    let mut engine = jit(1);
    let src = r#"
        function make() {
            let last;
            for(let i=0;i<4000;i++){last=()=>i}
            return last
        }
        let fn=make(); fn()
    "#;
    assert_eq!(number(&mut engine, src), 3999.0);
    assert_eq!(stat(&engine, "make").native_entries, 1);
    assert!(engine.jit_stats().iter().all(|f| f.interpreted_calls == 0));
}

#[test]
fn generator_tier_is_selected_once_on_first_next() {
    let mut engine = jit(2);
    let src = r#"
        function* g(o){ for(let i=0;i<3;i++) yield o.x }
        var cold=g({x:20}), hot=g({x:21}), unused=g({x:0});
        cold.next(); hot.next(); cold.next(); hot.next(); 42
    "#;
    assert_eq!(number(&mut engine, src), 42.0);
    let g = stat(&engine, "g");
    assert_eq!((g.calls, g.heat, g.native_entries), (2, 2, 1));
    assert_eq!(g.fallbacks, [(JitFallback::Cold, 1)]);
    assert_eq!((g.property_ic.misses, g.property_ic.load_hits), (1, 1));
    engine.install_test262_harness();
    assert_eq!(
        number(
            &mut engine,
            "$262.gc(); cold.next().value+hot.next().value+1"
        ),
        42.0
    );
    let g = stat(&engine, "g");
    assert_eq!(
        (
            g.compilation_attempts,
            g.native_entries,
            g.property_ic.load_hits
        ),
        (1, 1, 2)
    );
}

#[test]
fn construction_and_yield_each_cost_one_step_at_the_call_site() {
    for (src, extra_steps) in [
        ("function C(x){this.x=x}new C(42).x", 0),
        // Exhausting the iterator repeats IterStep and JumpIfFalse.
        ("function C(x){this.x=x}new C(...[42]).x", 2),
        (
            "function* g(){return (yield 40)+2} var it=g();it.next();it.next(40).value",
            0,
        ),
    ] {
        let code = jit(1).compile(src).unwrap().bytecode;
        let len = code.functions[0]
            .code
            .iter()
            .position(|i| i.op == Opcode::Return)
            .unwrap()
            + 1;
        let steps = (code.main.code.len() + len + extra_steps) as u64;
        for threshold in [1, 100] {
            for limit in [steps, steps - 1] {
                let mut engine = Engine::new(EngineConfig {
                    mode: ExecutionMode::Jit,
                    jit_threshold: threshold,
                    max_steps: limit,
                    ..Default::default()
                });
                if limit == steps {
                    assert_eq!(number(&mut engine, src), 42.0);
                } else {
                    assert!(
                        matches!(engine.run(src), Err(EngineError::Fault(e)) if e.message.contains("budget"))
                    );
                }
            }
        }
    }
}

#[test]
fn resumed_bodies_execute_regexp_literals_without_reentry() {
    let mut engine = jit(1);
    let src = r#"
        var hits=0;
        async function a(){hits++;await 0;/x/;hits++}
        function* g(){hits++;yield 39;/x/;hits++}
        var it=g();a();var x=it.next().value;it.next();x+hits
    "#;
    assert_eq!(number(&mut engine, src), 42.0);
    assert_eq!(number(&mut engine, "hits"), 4.0);
    for name in ["g", "a"] {
        let f = stat(&engine, name);
        assert_eq!((f.calls, f.interpreted_calls, f.native_entries), (1, 0, 1));
        assert!(f.fallbacks.is_empty());
    }
}

#[test]
fn recursive_construction_uses_vm_frames_and_recovers_after_overflow() {
    let mut engine = jit(1);
    let src = "class Chain {constructor(n){this.n=n===0?0:new Chain(n-1).n+1}}new Chain(800).n";
    assert_eq!(number(&mut engine, src), 800.0);
    let f = stat(&engine, "Chain");
    assert_eq!((f.native_entries, f.compilation_attempts), (801, 1));
    let err = engine.run("new Chain(3000)").unwrap_err();
    assert!(matches!(err, EngineError::Fault(e) if e.message.contains("call depth")));
    assert_eq!(number(&mut engine, "new Chain(42).n"), 42.0);
}

#[test]
fn constructor_runs_regexp_literal_and_effects_once() {
    let mut engine = jit(1);
    let src = r#"
        var hits=0;
        class C {
            constructor(){ hits++; /x/; this.x=41 }
            read(){return this.x+hits}
        }
        new C().read()"#;
    assert_eq!(number(&mut engine, src), 42.0);
    let ctor = stat(&engine, "C");
    assert_eq!((ctor.native_entries, ctor.interpreted_calls), (1, 0));
    assert!(ctor.fallbacks.is_empty());
    assert_eq!(stat(&engine, "<main>").native_entries, 1);
    assert_eq!(stat(&engine, "read").native_entries, 1);
}

#[test]
fn class_instance_ic_respects_deletion_and_inherited_accessors() {
    let mut engine = jit(1);
    let src = r#"
        class C { x=14; read(){return this.x} }
        var c=new C();
        c.read()+c.read()+c.read()"#;
    assert_eq!(number(&mut engine, src), 42.0);
    assert_eq!(stat(&engine, "read").property_ic.load_hits, 2);
    let mutate = r#"
        delete c.x;
        Object.defineProperty(C.prototype,'x',{get(){return this.n},set(v){this.n=v+2}});
        c.x=40;
        c.read()"#;
    assert_eq!(number(&mut engine, mutate), 42.0);
    assert_eq!(stat(&engine, "read").property_ic.load_hits, 2);
}
