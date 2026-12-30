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
fn readonly_aliases_share_a_borrow_but_holes_and_proxies_deopt() {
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
    // Both reads may refer to the same array. The alias call adds 40 trips.
    assert_eq!(s.trace_iterations, 101);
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
    check_budgets(src);
}

#[test]
fn countdown_stores_preserve_exact_budget_positions() {
    check_budgets("function step(a,b,n){while(--n>=0){a[n]+=1;b[n]=n}return n+a[0]+b[19]}step(new Array(20).fill(1),new Array(20).fill(0),20)");
}

fn check_budgets(src: &str) {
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

#[test]
fn prefix_conditions_restore_the_final_update_and_word_conversions() {
    let s = run(
        r#"
        function copy(src,dst,n){
            var j=0;
            while(--n>=0){var x=src[n];dst[j++]=(x|0)+(x>>>31)}
            return n
        }
        let src=new Array(80).fill(-2.75), dst=new Array(80).fill(0);
        src[10]=4294967297;src[21]=2147483648;src[47]=-0;
        copy(src,dst,80)===-1 && dst[0]===-1 && dst[79]===-1 &&
        dst[69]===1 && dst[58]===-2147483647 && Object.is(dst[32],0) &&
        copy(src,dst,0)===-1
    "#,
        "copy",
    );
    assert_eq!(
        (s.trace_deopts, s.trace_iterations, s.trace_stores),
        (0, 79, 79)
    );
}

#[test]
fn second_store_miss_discards_both_writes_and_replays_at_the_condition() {
    let s = run(
        r#"
        let hits=0, seen=0, a=new Array(80).fill(1), b=new Array(80).fill(0);
        let p=Object.create(Array.prototype);
        Object.defineProperty(p,22,{set(v){hits++;seen=a[22]+v;throw 7}});
        delete b[22];Object.setPrototypeOf(b,p);
        function pair(a,b,n){
            try { while(--n>=0){a[n]+=1; b[n]=n} }
            catch(e){return n+e}
        }
        pair(a,b,80)===29 && hits===1 && seen===24 && a[21]===1 && a[22]===2 &&
        a[79]===2 && b[21]===0 && b[23]===23
    "#,
        "pair",
    );
    assert_eq!(
        (s.trace_deopts, s.trace_iterations, s.trace_stores),
        (1, 56, 112)
    );
}

#[test]
fn compound_updates_read_shared_inputs_but_reject_output_aliases() {
    let s = run(
        r#"
        function add(a,b,c,n){for(let i=0;i<n;i++){a[i]+=b[i]*c[i]}}
        let a=new Array(64).fill(1),b=new Array(64).fill(2);
        add(a,b,b,64);add(a,a,b,64);add(b,a,b,64);
        a.every(x=>x===15)&&b.every(x=>x===32)
    "#,
        "add",
    );
    assert_eq!((s.trace_deopts, s.trace_stores), (2, 63));
}

#[test]
fn two_compound_stores_preserve_independent_keys_and_postfix_order() {
    let s = run(
        r#"
        function scale(a,b,n){
            let j=0,k=0,i=-1;
            while(++i<n){a[j++]+=i; b[k++]*=i}
            return i+j+k
        }
        let a=new Array(80).fill(1), b=new Array(80).fill(2);
        scale(a,b,80)===240 && a[79]===80 && b[0]===0 && b[79]===158 &&
        a[5]===6 && b[5]===10
    "#,
        "scale",
    );
    assert_eq!((s.trace_deopts, s.trace_stores), (0, 158));
}

#[test]
fn a_read_after_a_staged_write_uses_the_updated_element() {
    let s = run(
        r#"
        function copy(a,b,n){for(let i=0;i<n;i++){a[i]=i;b[i]=a[i]+1}}
        let a=new Array(64).fill(-1),b=new Array(64).fill(-1);
        copy(a,b,64);b.every((x,i)=>x===i+1)
    "#,
        "copy",
    );
    assert_eq!(s.trace_stores, 0);
}

#[test]
fn failed_word_guard_replays_the_first_uncommitted_iteration() {
    let s = run(
        r#"
        function f(a,b,n){for(let i=0;i<n;i++){a[i]+=1;b[i]=b[i]|0}}
        let a=new Array(64).fill(1),b=new Array(64).fill(1.75);
        b[24]=Infinity;b[28]=NaN;b[30]=1e28;
        f(a,b,64);a.every(x=>x===2)&&b[23]===1&&b[24]===0&&b[28]===0&&b[30]===(1e28|0)
    "#,
        "f",
    );
    assert_eq!((s.trace_deopts, s.trace_stores), (1, 46));
}
