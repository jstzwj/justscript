//! Live guards, exact charging and observable exits from optimized code.
#![cfg(feature = "jit")]

use js_engine::{Engine, EngineConfig, EngineError, ExecutionMode, JitStats};
use js_runtime::value::ValueData;

fn jit(threshold: u64, budget: u64) -> Engine {
    Engine::new(EngineConfig {
        mode: ExecutionMode::Jit,
        jit_threshold: threshold,
        max_steps: budget,
        ..Default::default()
    })
}

fn run(src: &str) -> Vec<JitStats> {
    let mut engine = jit(1, 1000000);
    let result = engine.run(src).unwrap().value;
    assert!(
        matches!(result.data(), ValueData::Boolean(true)),
        "{result:?} in {src}"
    );
    engine.jit_stats()
}

fn named<'a>(all: &'a [JitStats], name: &str) -> &'a JitStats {
    all.iter().find(|s| s.name == name).unwrap()
}

#[test]
fn reductions_keep_order_counter_and_zero_sign() {
    let stats = run(r#"
        function acc(n,x){let s=0;for(let i=0;i<n;i++)s+=x;return s}
        function down(n){let s=100;for(let i=n;i>=1;i--)s-=i;return s}
        function div(n){let s=-1;for(let i=0;i<n;i++)s/=2;return s}
        function zero(n){let s=-1;for(let i=0;i<n;i++)s*=0;return s}
        function last(n){let s=0,i=1;for(;i<=n;i++)s+=i;return i*100+s}
        acc(10,0.1)===0.9999999999999999 && acc(0,1)===0 && acc(1,42)===42 &&
        down(10)===45 && last(4)===510 && div(4)===-0.0625 && Object.is(zero(4),-0)
    "#);
    for (name, trips) in [
        ("acc", 9),
        ("down", 9),
        ("div", 3),
        ("zero", 3),
        ("last", 3),
    ] {
        assert_eq!(
            named(&stats, name).optimizations.loop_iterations,
            trips,
            "{name}"
        );
    }
}

#[test]
fn non_numeric_inputs_mutable_limits_and_shared_cells_stay_observable() {
    let stats = run(r#"
        function shared(n){let s=0;let read=()=>s;for(let i=0;i<n;i++)s+=i;return read()}
        function bound(){let n=4;for(let i=0;i<n;i++)n-=1;return n}
        function add(x){let s=0;for(let i=0;i<4;i++)s+=x;return s}
        function widen(){let s=0;for(let i=2147483645;i<=2147483647;i++)s+=i;return s}
        function compare(x){let s=0;for(let i=0;i<x;i++)s+=i;return s}
        let a=0,b=0;
        shared(10)===45 && bound()===2 && add("x")==="0xxxx" &&
        add({valueOf(){a++;return 3}})===12 && a===4 && widen()===6442450938 &&
        compare({valueOf(){b++;return 4}})===6 && b===5 && compare(2.5)===3
    "#);
    assert!(
        stats.iter().all(|s| s.optimizations.loop_iterations == 0),
        "{stats:?}"
    );
}

#[test]
fn inline_guards_recheck_binding_wrappers_and_numeric_arguments() {
    let stats = run(r#"
        function add(a,b){return a+b}
        function other(a,b){return a-b}
        const saved=add;
        let effects=0, expected=0, ok=true;
        for(let i=0;i<60;i++) {
            if(i===12)add=other;
            if(i===18)add=saved.bind(null,42);
            if(i===24)add=new Proxy(saved,{apply(){effects++;return 123}});
            if(i===30)add=saved;
            let x=i===40?{valueOf(){effects++;return 40}}:i===41?"4":i;
            const value=add(x,2);
            expected=i<12?i+2:i<18?i-2:i<24?42+i:i<30?123:i===41?"42":i+2;
            ok=ok&&value===expected;
        }
        ok && effects===7
    "#);
    let add = named(&stats, "add");
    assert!(add.optimizations.inlined_calls >= 32, "{add:?}");
    assert_eq!(
        add.native_entries + add.optimizations.inlined_calls,
        add.calls
    );
    assert_eq!(add.numeric_slow_paths, 2);
    assert_eq!(named(&stats, "other").optimizations.inlined_calls, 0);
}

#[test]
fn inline_numeric_values_preserve_rounding_and_sign() {
    let stats = run(r#"
        function calc(a,b){return -(a*b)+b}
        let ok=true;
        let pairs=[[0,-0],[-1,0],[1,2],[3.5,4],[1,Infinity],[7,NaN],[2147483647,3]];
        for(let i=0;i<56;i++){
            let pair=pairs[i%7],x=pair[0],y=pair[1];
            let result=calc(x,y);
            ok=ok&&Object.is(result,-(x*y)+y)
        }
        ok
    "#);
    assert!(named(&stats, "calc").optimizations.inlined_calls > 40);
}

#[test]
fn writable_field_updates_guard_receivers_keys_descriptors_and_overflow() {
    let stats = run(r#"
        function bump(obj,n){for(let i=0;i<n;i++)obj.x=obj.x+1;return obj.x}
        function copy(a,b){for(let i=0;i<5;i++)a.x=b.x+1;return a.x}
        function otherKey(o,k){for(let i=0;i<5;i++)o[k]=o.x+1;return o[k]}
        let o={x:0}, hits=0, writes=0;
        let ok=bump(o,20)===20 && copy({x:1},{x:8})===9 && otherKey(o,"y")===21 && o.x===20;
        Object.defineProperty(o,"x",{get(){hits++;return 10},set(v){writes+=v}});
        ok && bump(o,3)===10 && hits===4 && writes===33 &&
        bump(Object.freeze({x:4}),4)===4 && bump({x:2147483645},6)===2147483651 &&
        bump({x:"X"},3)==="X111"
    "#);
    assert!(named(&stats, "bump").optimizations.field_updates >= 19);
    assert_eq!(named(&stats, "copy").optimizations.field_updates, 0);
    assert_eq!(named(&stats, "otherKey").optimizations.field_updates, 0);
}

#[test]
fn short_budgets_report_the_same_instruction_as_cold_functions() {
    let src = "function add(a,b){return a+b}
             function run(n){let s=0;for(let i=0;i<n;i++)s+=i;
             for(let j=0;j<n;j++)s=add(s,1);return s}run(4)";
    let mut finished = false;
    for budget in 1..=200 {
        let result = |threshold| match jit(threshold, budget).run(src) {
            Ok(r) => Ok(format!("{:?}", r.value)),
            Err(EngineError::Fault(f)) => Err(f.to_string()),
            Err(e) => panic!("{e:?}"),
        };
        let hot = result(1);
        assert_eq!(hot, result(100), "budget {budget}");
        if let Ok(r) = hot {
            assert_eq!(r, "Integer(10)");
            finished = true;
            break;
        }
    }
    assert!(finished);
}

#[test]
fn dense_load_guards_keys_overflow_and_reentry() {
    let stats = run(r#"
        let hits=0;
        function sum(a){let s=0;for(let i=0;i<4;i++)s+=a[i];return s}
        let a=[1,2,3,4];
        let ok=sum(a)===10;
        a[2]={valueOf(){hits++;a[3]=36;return 3}};
        ok && sum(a)===42 && hits===1 && sum([1,2,"3",4])==="334" &&
        sum([1,2,2147483647,1])===2147483651 &&
        Number.isNaN(sum([1,2,,4])) && sum([1,2,3,36])===42
    "#);
    let f = named(&stats, "sum");
    assert!(f.optimizations.element_adds >= 7, "{f:?}");
    assert!(f.property_ic.dense_hits >= f.optimizations.element_adds);
    assert_eq!(f.property_ic.load_hits + f.property_ic.misses, 24);
}

#[test]
fn argument_effects_run_once_on_a_live_binding_change() {
    let stats = run(r#"
        function f(x){return x+1}
        function g(x){return x-1}
        let hits=0,ok=true;
        for (let i=0;i<20;i++) {
            let x=f((hits++,i));
            if(i===12)f=g;
            ok=ok&&x===(i<=12?i+1:i-1)
        }
        hits===20&&ok
    "#);
    assert_eq!(named(&stats, "f").calls, 13);
    assert_eq!(named(&stats, "g").calls, 7);
}

#[test]
fn conditional_targets_recheck_both_arms_and_allow_other_callees() {
    let stats = run(r#"
        function inc(x){return x+1}
        function dec(x){return x-1}
        function triple(x){return x*3}
        function run(){
            let ok=true, up=inc, down=dec;
            for(let i=0;i<50;i++){
                if(i===21)inc=triple;
                if(i===22)dec=up.bind(null,41);
                if(i===23)inc=new Proxy(down,{apply(){return 9}});
                if(i===24){inc=up;dec=down}
                let g=i&1?inc:dec;
                let x=g(i);
                ok=ok&&x===(i===21?63:i===22?42:i===23?9:i&1?i+1:i-1);
            }
            return ok;
        }
        run()
    "#);
    for name in ["inc", "dec"] {
        let f = named(&stats, name);
        assert!(f.optimizations.inlined_calls >= 18, "{f:?}");
        assert_eq!(f.calls, f.native_entries + f.optimizations.inlined_calls);
    }
    assert_eq!(named(&stats, "triple").optimizations.inlined_calls, 0);
}
