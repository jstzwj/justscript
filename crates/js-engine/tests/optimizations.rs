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

#[test]
fn indexed_add_preserves_keys_holes_and_overflow() {
    let stats = run(r#"
        function mask(a,n){let s=0;for(let i=0;i<n;i++)s+=a[i&3];return s}
        function toggle(a,n){let s=0;for(let i=n-1;i>=0;i--)s+=a[i^1];return s}
        function odd(a,n){let s=0;for(let i=0;i<n;i++)s+=a[i|1];return s}
        let hits=0, hole=[1,,3,4];
        let proto=Object.create(Array.prototype);
        Object.defineProperty(proto,1,{get(){hits++;return 2}});
        Object.setPrototypeOf(hole,proto);
        mask([1,2,3,4],8)===20 && toggle([1,2,3,4],4)===10 &&
        odd([1,2,3,4],4)===12 && mask(hole,8)===20 && hits===2 &&
        mask([2147483647,1],2)===2147483648 && mask([1,'x'],2)==='1x'
    "#);
    for name in ["mask", "toggle", "odd"] {
        let f = named(&stats, name);
        assert!(f.optimizations.element_adds >= 3);
        assert!(f.optimizations.integer_branches >= 5);
    }
}

#[test]
fn loop_step_respects_live_bounds_cells_and_widening() {
    run(r#"
        function changing(n){let s=0;for(let i=0;i<n;i++){s+=i;if(i===1)n=3}return s}
        function shared(){let i=0, f=()=>i, s=0;for(;i<5;i++)s+=f();return s}
        function up(){let n=0,i=2147483646;for(;i<=2147483647;i++)n+=i&1;return i+n}
        function down(){let n=0,i=-2147483647;for(;i>=-2147483648;i--)n+=i&1;return i+n}
        let count=0,bound={valueOf(){count++;return 3}};
        function coerce(n){let s=0;for(let i=0;i<n;i++)s+=i&1;return s}
        changing(100)===3 && shared()===10 && up()===2147483649 &&
        down()===-2147483648 && coerce(bound)===1 && count===4
    "#);
}

#[test]
fn property_and_global_reads_recheck_bindings() {
    run(r#"
        let effects=0;
        class C{m(){return this.x}}
        function read(o){return o.m()}
        let o=new C();o.x=6;
        let a=read(o);C.prototype.m=function(){return this.x+1};
        let b=read(o);o.m=()=>8;let c=read(o);delete o.m;
        Object.defineProperty(C.prototype,'m',{get(){effects++;return ()=>9}});
        let d=read(o);
        globalThis.probe=1;
        function globalRead(){return probe}
        let e=globalRead();
        Object.defineProperty(globalThis,'probe',{get(){effects++;return 2}});
        let f=globalRead();
        function dynamic(){eval('var probe=3');return probe}
        a===6 && b===7 && c===8 && d===9 && e===1 && f===2 &&
        effects===2 && dynamic()===3
    "#);
}

#[test]
fn regexp_boolean_test_preserves_observable_exec() {
    run(r#"
        let r=/(a)b/g, original=RegExp.prototype.exec;
        let ok=r.test('xab') && r.lastIndex===3 && RegExp.$1==='a' &&
            !r.test('xab') && r.lastIndex===0;
        let order='';
        Object.defineProperty(r,'exec',{configurable:true,get(){order+='g';return original}});
        let m=r.test({toString(){order+='s';return 'ab'}});
        delete r.exec;
        r.exec=function(s){order+='c';return null};
        let missed=!r.test('ab');
        r.exec=original.bind(/z/);
        let bound=r.test('z');
        r.exec=()=>1;
        let threw=false;try{r.test('x')}catch(e){threw=e instanceof TypeError}
        ok && m && missed && bound && threw && order==='sgc'
    "#);
}

#[test]
fn timed_scripts_keep_cache_and_identity() {
    let mut e = jit(1, 1000000);
    let src = "function plus(x){return x+1}plus(41)";
    let (first, _) = e.run_script_timed("demo.js", src).unwrap();
    let (second, front) = e.run_script_timed("demo.js", src).unwrap();
    assert_eq!(format!("{:?}", first.value), "Integer(42)");
    assert_eq!(format!("{:?}", second.value), "Integer(42)");
    assert!(front.is_zero());
    let stats = e.jit_stats();
    let hits: Vec<_> = stats.iter().filter(|f| f.shared_code_hits != 0).collect();
    assert_eq!(hits.len(), 2);
    assert!(hits.iter().all(|f| f.compilation_time.is_zero()));
}

#[test]
fn jit_regions_preserve_numeric_order_bounds_and_widening() {
    let stats = run(r#"
        function weighted(n,a,b){let s=0,i=0;for(;i<n;i++)s+=i*a+b;return [i,s]}
        function reverse(n,a){let s=0;for(let i=n;i>=1;i--)s+=i*a;return s}
        function twice(n){let s=1;for(let i=0;i<n;i++)s=s+s;return s}
        function alias(n){let s=0;for(let i=0;i<n;i++)n=n-1;return n}
        function shared(n){let s=1;let read=()=>s;for(let i=0;i<n;i++)s=s+s;return read()}
        let t=weighted(100,0.1,0.3),expected=0;
        for(let i=0;i<100;i++)expected+=i*0.1+0.3;
        t[0]===100 && t[1]===expected && weighted(0,2,3)[1]===0 &&
        reverse(100,2)===10100 && twice(40)===1099511627776 &&
        alias(100)===50 && shared(20)===1048576
    "#);
    for (name, n) in [
        ("weighted", 99),
        ("reverse", 99),
        ("twice", 39),
        ("alias", 0),
        ("shared", 0),
    ] {
        assert_eq!(named(&stats, name).region_iterations, n, "{name}");
    }
}

#[test]
fn jit_regions_snapshot_dense_numbers_but_reject_holes_and_coercion() {
    let stats = run(r#"
        function sum(a,n){let s=0;for(let i=0;i<n;i++)s+=a[i&3];return s}
        let a=[0,1,2,3], hits=0;
        let ok=sum(a,100)===150;
        a[1]=0.5;
        ok=ok&&sum(a,100)===137.5;
        let proto=Object.create(Array.prototype);
        Object.defineProperty(proto,1,{get(){hits++;return 1}});
        let hole=[0,,2,3];Object.setPrototypeOf(hole,proto);
        a[0]={valueOf(){hits++;a[1]=1;return 0}};
        ok&&sum(hole,100)===150&&sum(a,100)===150&&hits===50&&
        Number.isNaN(sum([0,1],100))
    "#);
    let sum = named(&stats, "sum");
    assert_eq!((sum.region_entries, sum.region_iterations), (2, 198));
}

#[test]
fn jit_regions_revalidate_method_identity_and_receiver_each_time() {
    let stats = run(r#"
        class C{x=2;get(){return this.x}}
        function read(o,n){let s=0;for(let i=0;i<n;i++)s+=o.get();return s}
        let o=new C(), p=new C(), hits=0, saved=C.prototype.get;
        let ok=read(o,200)===400;
        o.x=3;
        ok=ok&&read(o,200)===600;
        o.get=saved.bind(p);
        ok=ok&&read(o,40)===80;
        delete o.get;
        C.prototype.get=new Proxy(saved,{apply(){hits++;return 4}});
        ok=ok&&read(o,40)===160 && hits===40;
        C.prototype.get=saved;
        Object.defineProperty(o,"x",{get(){hits++;return 5}});
        ok=ok&&read(o,40)===200&&hits===80;
        Object.defineProperty(p,"get",{get(){hits++;return saved}});
        ok && read(p,40)===80 && hits===120
    "#);
    let read = named(&stats, "read");
    assert!(
        read.region_entries > 2 && read.region_iterations > 320 && read.region_iterations < 400,
        "{read:?}"
    );
    let get = named(&stats, "get");
    assert_eq!(get.calls, 520);
    assert_eq!(get.optimizations.inlined_calls, read.region_iterations);
    assert_eq!(
        get.calls,
        get.native_entries + get.optimizations.inlined_calls
    );
}

#[test]
fn jit_regions_guard_global_leaf_calls_and_replay_effects_once() {
    let stats = run(r#"
        function add(a,b){return a+b}
        function fold(n){let s=0;for(let i=0;i<n;i++)s=add(s,i);return s}
        let ok=fold(200)===19900,hits=0,saved=add;
        add=function(a,b){hits++;if(b===17)add=saved;return a-b};
        ok=ok&&fold(40)===474&&hits===18;
        add=saved.bind(null,1);
        ok=ok&&fold(40)===40;
        add=new Proxy(saved,{apply(f,t,args){hits++;return args[0]+2}});
        ok&&fold(40)===80&&hits===58
    "#);
    let fold = named(&stats, "fold");
    assert!(
        fold.region_entries > 1 && fold.region_iterations > 160,
        "{fold:?}"
    );
}

#[test]
fn jit_regions_only_commit_writable_own_fields() {
    let stats = run(r#"
        function bump(o,n){for(let i=0;i<n;i++)o.x=o.x+1;return o.x}
        function read(o,n){let sum=0;for(let i=0;i<n;i++)sum+=o.x;return sum}
        let o={x:2147483640}, a={x:0.5}, hits=0, writes=0;
        let b={get x(){hits++;return 3},set x(v){writes+=v}};
        let p=new Proxy(a,{get(t,k){hits++;return t[k]}});
        bump(o,80)===2147483720 && o.x===2147483720 && read(a,100)===50 &&
        bump(b,40)===3 && hits===41 && writes===160 &&
        bump(Object.freeze({x:7}),60)===7 && read(p,40)===20 && hits===81
    "#);
    assert_eq!(named(&stats, "read").region_iterations, 99);
    assert_eq!(named(&stats, "bump").region_iterations, 79);
}

#[test]
fn jit_region_inputs_have_disjoint_snapshot_slots() {
    let stats = run(r#"
        function scaled(a,x,n){let s=0;for(let i=0;i<n;i++)s+=x*a[i&3];return s}
        function pair(a,b,n){let s=0;for(let i=0;i<n;i++)s+=a[i&3]+b[i&1];return s}
        function full(a,b,n){let s=0;for(let i=0;i<n;i++)s+=a[i&7]+b[i&7];return s}
        function large(a,b,n){let s=0;for(let i=0;i<n;i++)s+=a[i&15]+b[i&1];return s}
        let a=[1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16], b=[8,7,6,5,4,3,2,1];
        scaled(a,2,100)===500 && pair(a,b,100)===1000 &&
        full(a,b,80)===720 && large(a,b,80)===1280
    "#);
    for name in ["scaled", "pair", "full"] {
        assert_eq!(named(&stats, name).region_entries, 1, "{name}");
    }
    assert_eq!(named(&stats, "large").region_iterations, 0);
}

#[test]
fn native_named_reads_preserve_reentry_and_lexical_errors() {
    let stats = run(r#"
        function read(o){return o.x}
        function capture(o){return ()=>o.x}
        function early(){try{return obj.x}catch(e){return e instanceof ReferenceError}let obj}
        function constant(){'use strict';const a=1;try{a=2}catch(e){return e instanceof TypeError}}
        let hits=0, obj={get x(){if(++hits===2)throw 17;return read({x:hits})}};
        let f=capture(obj), ok=read(obj)===1;
        try{f();ok=false}catch(e){ok=ok&&e===17}
        ok&&f()===3&&hits===3&&early()&&constant()
    "#);
    assert_eq!(named(&stats, "read").native_entries, 3);
}
