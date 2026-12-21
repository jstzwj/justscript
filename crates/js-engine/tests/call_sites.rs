//! Fixed-arity call-site feedback, identity guards and native transfer.
#![cfg(feature = "jit")]

use js_engine::{Engine, EngineConfig, EngineError, ExecutionMode, JitStats};
use js_runtime::value::ValueData;

fn jit(threshold: u64) -> Engine {
    Engine::new(EngineConfig {
        mode: ExecutionMode::Jit,
        jit_threshold: threshold,
        ..EngineConfig::default()
    })
}

fn stats(engine: &Engine, name: &str) -> JitStats {
    engine
        .jit_stats()
        .into_iter()
        .find(|s| s.name == name)
        .unwrap()
}

fn check(engine: &mut Engine, script: &str) {
    let result = engine.run(script).unwrap().value;
    assert!(
        matches!(result.data(), ValueData::Boolean(true)),
        "{script}: {result:?}"
    );
}

#[test]
fn cold_target_warms_once_and_each_pc_has_its_own_feedback() {
    let mut engine = jit(3);
    check(
        &mut engine,
        r#"
        function inc(x){return x+1}
        let n=0;
        for(let i=0;i<10;i++)n=inc(n);
        for(let i=0;i<10;i++)n=inc(n);
        n===20
    "#,
    );
    let inc = stats(&engine, "inc");
    assert_eq!(
        (
            inc.calls,
            inc.heat,
            inc.native_entries + inc.optimizations.inlined_calls,
            inc.interpreted_calls
        ),
        (20, 20, 18, 2)
    );
    assert_eq!(inc.compilation_attempts, 1);
    assert!(inc.optimizations.inlined_calls > 0);
    let ic = stats(&engine, "<main>").call_ic;
    assert_eq!(ic.fills, 2);
    assert!(ic.hits >= 14 && ic.misses >= 5, "{ic:?}");
}

#[test]
fn cache_shares_only_code_between_closures_and_reads_current_method() {
    let mut engine = jit(1);
    check(
        &mut engine,
        r#"
        function make(n){return function add(x){return this.n+n+x}}
        let a={n:10,fn:make(1)},b={n:20,fn:make(2)};
        function read(obj){return obj.fn(1)}
        let ok=true;
        for(let i=0;i<50;i++)ok=ok&&read(i&1?a:b)===(i&1?12:23);
        b.fn=function other(x){return this.n*x};
        ok&&read(b)===20&&read(b)===20&&read(b)===20&&read(a)===12
    "#,
    );
    let ic = stats(&engine, "read").call_ic;
    assert_eq!(ic.fills, 2);
    assert!(ic.hits > 40);
    assert_eq!(stats(&engine, "add").native_entries, 51);
}

#[test]
fn fifth_target_uses_generic_dispatch_without_evicting_the_first_four() {
    let mut engine = jit(1);
    check(
        &mut engine,
        r#"
        let fs=[x=>x,x=>x+1,x=>x+2,x=>x+3,x=>x+4];
        function run(g,x){return g(x)}
        let ok=true;
        for(let i=0;i<100;i++)ok=ok&&run(fs[i%5],i)===i+i%5;
        ok&&run(fs[0],42)===42
    "#,
    );
    let ic = stats(&engine, "run").call_ic;
    assert_eq!(ic.fills, 4);
    assert!(ic.misses >= 20 && ic.hits >= 60, "{ic:?}");
}

#[test]
fn wrappers_revocation_and_constructors_never_reuse_a_cached_body() {
    let mut engine = jit(1);
    check(
        &mut engine,
        r#"
        function plain(x){return (this.n||0)+x}
        function run(g){return g(2)}
        for(let i=0;i<8;i++)run(plain);
        let bound=plain.bind({n:40});
        let p=Proxy.revocable(plain,{apply(){return 42}});
        let ok=run(bound)===42&&run(p.proxy)===42;
        p.revoke();
        class C{}
        let errors=0;
        for(let x of [C,p.proxy,null])try{run(x)}catch(e){if(e instanceof TypeError)errors++}
        ok&&errors===3&&run(plain)===2
    "#,
    );
    assert_eq!(stats(&engine, "run").call_ic.fills, 1);
}

#[test]
fn surviving_caller_rebinds_compacted_target_slots_and_ignores_foreign_code() {
    let mut engine = jit(1);
    engine
        .run("function old(x){return x-1} old(0); old=null")
        .unwrap();
    check(
        &mut engine,
        r#"
        function add(x){return x+1}
        function run(g){return g(41)}
        for(let i=0;i<10;i++)run(add);
        run(add)===42
    "#,
    );
    let before = stats(&engine, "run").call_ic;
    assert!(before.hits > 0);
    assert!(engine.collect_garbage().retired_modules > 0);
    check(
        &mut engine,
        "function other(x){return x-1} run(other)===40 && run(add)===42 && run(add)===42",
    );
    let after = stats(&engine, "run").call_ic;
    assert!(
        after.fills > before.fills && after.hits > before.hits,
        "{before:?} {after:?}"
    );
    assert_eq!(stats(&engine, "add").compilation_attempts, 1);
}

#[test]
fn recursive_transfers_preserve_depth_limit_throw_trace_and_gc_roots() {
    let mut engine = jit(1);
    engine.install_test262_harness();
    check(
        &mut engine,
        r#"
        function down(n,o) {
            if(!n){$262.gc();return o.x}
            return down(n-1,o)+1
        }
        down(800,{x:42})===842
    "#,
    );
    assert!(stats(&engine, "down").call_ic.hits > 700);
    let error = engine.run("down(3000,{})").unwrap_err();
    assert!(matches!(error, EngineError::Fault(_)), "{error:?}");
    check(&mut engine, "down(2,{x:40})===42");
    let err = engine
        .run("function fail(n){if(n)return fail(n-1);throw 42} fail(8)")
        .unwrap_err();
    let EngineError::Exception(e) = err else {
        panic!("{err:?}")
    };
    assert_eq!(e.stack.iter().filter(|f| f.function == "fail").count(), 9);
}

#[test]
fn tier_threshold_does_not_change_budget_or_result() {
    for budget in 1..=100 {
        let run = |threshold| {
            let mut engine = Engine::new(EngineConfig {
                mode: ExecutionMode::Jit,
                jit_threshold: threshold,
                max_steps: budget,
                ..Default::default()
            });
            match engine.run("function f(x){return x+1}let n=0;for(let i=0;i<3;i++)n=f(n);n") {
                Ok(r) => format!("{:?}", r.value),
                Err(EngineError::Fault(_)) => "fault".to_owned(),
                Err(e) => panic!("{e:?}"),
            }
        };
        let hot = run(1);
        assert_eq!(hot, run(100), "budget {budget}");
        if budget == 1 {
            assert_eq!(hot, "fault");
        }
        if budget == 100 {
            assert_eq!(hot, "Integer(3)");
        }
    }
}

#[test]
fn numeric_frame_guards_values_arity_and_coercion() {
    let mut engine = jit(1);
    check(
        &mut engine,
        r#"
        function plus(a,b) {return a+b}
        function invoke(a,b){return plus(a,b)}
        let ok=true, hits=0;
        for(let i=0;i<20;i++)ok=ok&&invoke(i,1)===i+1;
        let obj={valueOf(){hits++;return invoke(38,2)}};
        let result=ok && invoke(obj,2)===42 && hits===1 && invoke("4",2)==="42"
            && invoke(40n,2n)===42n && Object.is(invoke(-0,-0),-0)
            && Number.isNaN(invoke(0/0,1)) && invoke(2147483647,1)===2147483648;
        result && Number.isNaN(plus(42)) && plus(40,2,3)===42
    "#,
    );
    let ic = stats(&engine, "invoke").call_ic;
    assert!(
        ic.leaf_calls >= 18 && ic.leaf_calls + 2 <= ic.hits + ic.fills,
        "{ic:?}"
    );
    assert_eq!(stats(&engine, "plus").numeric_slow_paths, 4);
    assert_eq!(stats(&engine, "<main>").call_ic.leaf_calls, 0);
}
