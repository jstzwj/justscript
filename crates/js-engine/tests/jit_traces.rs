//! Adaptive numeric CFGs must reconstruct exactly the last committed trip.
#![cfg(feature = "jit")]
use js_engine::{Engine, EngineConfig, ExecutionMode, JitStats};
use js_runtime::value::ValueData;

fn engine(jit_threshold: u64, limit: u64) -> Engine {
    Engine::new(EngineConfig {
        mode: ExecutionMode::Jit,
        jit_threshold,
        max_steps: limit,
        ..Default::default()
    })
}

fn run(src: &str, name: &str) -> JitStats {
    let mut engine = engine(1, 5_000_000);
    let v = engine.run(src).unwrap().value;
    assert!(matches!(v.data(), ValueData::Boolean(true)), "{v:?}");
    let stats = engine
        .jit_stats()
        .into_iter()
        .find(|s| s.name == name)
        .unwrap();
    assert_eq!(stats.trace_compile_failures, 0, "{stats:?}");
    stats
}

#[test]
fn joins_carry_multiple_locals_and_conditional_temporaries() {
    let stats = run(
        r#"
        function fold(n,x){
            let s=0,t=1;
            for(let i=0;i<n;i++){
                if(i&1){s+=i*x;t+=s}else{s-=3;t-=s}
                t+=i<10 ? s : x
            }
            return [s,t]
        }
        let a=fold(100,2),b=fold(100,2);
        let s=0,t=1;
        for(let i=0;i<100;i++){
            if(i&1){s+=i*2;t+=s}else{s-=3;t-=s}
            t+=i<10?s:2
        }
        s===4850&&a[0]===s&&a[1]===t&&b[1]===t
    "#,
        "fold",
    );
    assert_eq!(stats.trace_compilations, 1);
    assert_eq!((stats.trace_entries, stats.trace_iterations), (2, 199));
    assert_eq!(stats.type_samples, 3);
}

#[test]
fn integer_guard_widens_once_and_keeps_signed_zero() {
    let s = run(
        r#"
        function f(x){let s=x;for(let i=0;i<40;i++){s+=i;s-=1}return s}
        f(1)===741 && f(2147483640)===2147484380 && f(0.5)===740.5 && f(1)===741
    "#,
        "f",
    );
    assert_eq!(
        (s.trace_deopts, s.trace_widenings, s.trace_compilations),
        (1, 1, 2)
    );
    assert!(s.trace_iterations > 119);
    let s = run(
        r#"
        function zero(x){let s=x;for(let j=40;j>0;j--){s*=1;s*=0}return s}
        zero(1)===0 && Object.is(zero(-1),-0) && Object.is(zero(-1),-0)
    "#,
        "zero",
    );
    assert_eq!(
        (s.trace_deopts, s.trace_widenings, s.trace_compilations),
        (1, 1, 2)
    );
}

#[test]
fn dense_miss_reconstructs_locals_and_replays_coercion_once() {
    let s = run(
        r#"
        let hits=0;
        function transform(a,b,n){
            let s=0;
            for(let i=0;i<n;i++){s+=i;a[i]=a[i]+b[i]+s}
            return s
        }
        let a=new Array(80).fill(1), b=new Array(80).fill(2);
        b[37]={valueOf(){hits++;b[38]=5;return 7}};
        let v=transform(a,b,80);
        v===3160&&hits===1&&a[0]===3&&a[36]===669&&a[37]===711&&a[38]===747&&a[79]===3163
    "#,
        "transform",
    );
    assert_eq!((s.trace_deopts, s.trace_iterations), (1, 36));
}

#[test]
fn staged_store_is_discarded_when_later_arithmetic_widens() {
    let s = run(
        r#"
        function inc(a,n){let t=2147483640;for(let i=0;i<n;i++){a[i]=a[i]+1;t+=1}return t}
        let a=new Array(50).fill(1);
        inc(a,50)===2147483690&&a.every(x=>x===2)&&inc(a,50)===2147483690&&a.every(x=>x===3)
    "#,
        "inc",
    );
    assert_eq!((s.trace_deopts, s.trace_iterations), (1, 56));
}

#[test]
fn aliases_holes_and_proxies_deopt_then_stop_speculating() {
    let s = run(
        r#"
        function diff(a,b,n){let s=0;for(let i=0;i<n;i++)s+=a[i]-b[i];return s}
        let a=new Array(40).fill(2),b=new Array(40).fill(1),hits=0;
        let ok=diff(a,b,40)===40&&diff(a,a,40)===0;
        let p=Object.create(Array.prototype);
        Object.defineProperty(p,22,{get(){hits++;return 10}});
        delete b[22];Object.setPrototypeOf(b,p);
        let proxy=new Proxy(a,{get(t,k){hits++;return t[k]}});
        ok&&diff(a,b,40)===31&&diff(proxy,b,40)===31&&hits===42
    "#,
        "diff",
    );
    assert_eq!((s.trace_deopts, s.trace_compilations), (2, 1));
    assert_eq!(s.trace_iterations, 61);
}

#[test]
fn catch_and_finally_see_the_throwing_trip_exactly_once() {
    let s = run(
        r#"
        let hits=0, cleaned=0;
        function f(a,n){
            let s=0,i=0;
            try { for(;i<n;i++){s+=i;s+=a[i]} }
            catch(e){return [s,i,e]}finally{cleaned++}
        }
        let a=new Array(80).fill(2);
        a[23]={valueOf(){hits++;throw 42}};
        let v=f(a,80);
        v[0]===322&&v[1]===23&&v[2]===42&&hits===1&&cleaned===1
    "#,
        "f",
    );
    assert_eq!((s.trace_deopts, s.trace_iterations), (1, 22));
}

#[test]
fn transition_stores_recheck_inherited_constraints() {
    let s = run(
        r#"
        function Pair(x){this.x=x;this.y=x}
        let a=new Pair(1), b=new Pair(2),hits=0;
        Object.defineProperty(Pair.prototype,"x",{set(v){hits+=v}});
        Object.defineProperty(Pair.prototype,"y",{value:17,writable:false});
        let c=new Pair(3);
        a.x===1&&b.y===2&&hits===3&&c.x===undefined&&c.y===17&&Object.keys(c).length===0
    "#,
        "Pair",
    );
    assert!(s.property_ic.store_hits >= 2);
}

#[test]
fn branching_traces_preserve_exact_budget_positions() {
    let src = "function f(n){let s=0;for(let i=0;i<n;i++){if(i&1)s+=i;else s-=2}return s}f(40)";
    for limit in [
        100, 101, 107, 153, 169, 177, 201, 310, 511, 605, 640, 680, 701, 738, 757, 777, 800, 900,
    ] {
        // Both configurations charge every instruction. The higher threshold
        // keeps f in the interpreter with no OSR.
        let exec = |threshold| {
            engine(threshold, limit)
                .run(src)
                .map(|x| format!("{:?}", x.value))
                .map_err(|e| e.to_string())
        };
        assert_eq!(exec(1), exec(u64::MAX), "limit {limit}");
    }
}
