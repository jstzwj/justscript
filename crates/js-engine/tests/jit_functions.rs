//! Speculation is observable only through counters. Check the result and
//! require an actual optimized execution before invalidating each assumption.
#![cfg(feature = "jit")]
use js_engine::{Engine, EngineConfig, ExecutionMode, JitStats};
use js_runtime::value::ValueData;

fn run(src: &str, name: &str) -> JitStats {
    let mut engine = Engine::new(EngineConfig {
        mode: ExecutionMode::Jit,
        jit_threshold: 1,
        ..Default::default()
    });
    let v = engine.run(src).unwrap().value;
    assert!(matches!(v.data(), ValueData::Boolean(true)), "{v:?}");
    let stats = engine.jit_stats();
    assert!(stats.iter().all(|s| s.function_compile_failures == 0));
    let s = stats.into_iter().find(|s| s.name == name).unwrap();
    assert_eq!(s.function_compilations, 1, "{s:?}");
    assert!(s.function_entries > 100 && s.frame_elisions > 0, "{s:?}");
    s
}

#[test]
fn two_methods_keep_distinct_receivers_and_merge_early_returns() {
    let s = run(
        r#"
        function route(o,p,x){let a=o.add(x);return a+p.add(-x)}
        function add(x){if(x<0)return this.n-x;return this.n+x}
        let o={n:1,add},p={add,n:2},sum=0;
        for(let i=0;i<500;i++)sum+=route(o,p,i);
        sum===251000 && route(p,o,-2)===7
    "#,
        "route",
    );
    assert_eq!(s.function_inlines, 2 * s.function_entries);
    assert!(s.shape_hits > 100);
}

#[test]
fn same_code_uses_current_closure_and_replaced_method_bails_out() {
    let s = run(
        r#"
        function make(n){return function add(x){return this.v+x+n}}
        function route(o,x){return o.add(x)*2}
        let proto={add:make(3)},o=Object.create(proto);o.v=4;
        for(let i=0;i<500;i++)if(route(o,1)!==16)throw i;
        proto.add=make(8);
        let a=route(o,1),calls=0;
        proto.add=function(x){calls++;return x-1};
        a===26 && route(o,4)===6 && calls===1
    "#,
        "route",
    );
    assert!(s.function_inlines > 100 && s.function_bailouts > 0);
}

#[test]
fn two_layouts_dictionary_accessor_and_proxy() {
    let s = run(
        r#"
        function read(o){return o.n+1}
        let a={n:1},b={x:0,n:2},t=0;
        for(let i=0;i<500;i++)t+=read(i&1?a:b);
        b.n=4;
        let r=read(b),hits=0;
        Object.defineProperty(a,'n',{get(){hits++;throw 42}});
        try{read(a)}catch(e){t+=e}
        let proxy=new Proxy(b,{get(){hits++;return 9}});
        t===1292 && r===5 && read(proxy)===10 && hits===2
    "#,
        "read",
    );
    assert!(s.shape_hits > 100 && s.function_bailouts >= 2);
}

#[test]
fn late_guard_failure_does_not_duplicate_an_earlier_write() {
    let s = run(
        r#"
        function bump(o,x){o.x=o.x+1;return o.x+x*2}
        let a={x:0},seen=0;
        for(let i=0;i<500;i++)if(bump(a,2)!==i+5)throw i;
        try{bump(a,{valueOf(){seen=a.x;throw 1}})}catch(e){}
        seen===501 && a.x===501
    "#,
        "bump",
    );
    assert!(s.function_bailouts > 0);
}

#[test]
fn constructor_transition_validates_all_fields_before_commit() {
    let s = run(
        r#"
        function Point(x,y){this.x=x;this.y=y}
        for(let i=0;i<500;i++){let p=new Point(i,3);if(p.x!==i||p.y!==3)throw i}
        let seen=0;
        Object.defineProperty(Point.prototype,'y',{set(v){seen+=this.x+v}});
        let p=new Point(40,2);
        seen===42 && p.x===40 && !Object.hasOwn(p,'y') && p instanceof Point
    "#,
        "Point",
    );
    assert!(s.function_bailouts > 0);
}

#[test]
fn strict_write_fails_on_frozen_receiver() {
    let s = run(
        r#"
        function put(o,v){'use strict';o.x=v;return o.x}
        let a={x:1},ok=false;
        for(let i=0;i<500;i++)put(a,i);
        Object.freeze(a);
        try{put(a,0)}catch(e){ok=e instanceof TypeError}
        ok && a.x===499
    "#,
        "put",
    );
    assert!(s.function_bailouts > 0);
}

#[test]
fn staged_capture_tracks_each_invocation_and_wraps_u32() {
    run(
        r#"
        function make(x){return function advance(n){x=(x+n)>>>0;x=x^1;return x}}
        let a=make(4294967295),b=make(9),s=-1,t=9;
        for(let i=0;i<500;i++){
            s=((s+i)>>>0)^1;t=((t-i)>>>0)^1;
            if(a(i)!==s||b(-i)!==t) throw i
        }
        true
    "#,
        "advance",
    );
}

#[test]
fn string_intrinsic_checks_live_method_and_utf16_index() {
    let s = run(
        r#"
        function code(s,i){return s.charCodeAt(i)}
        for(let i=0;i<500;i++)if(code('a😀',1)!==55357)throw i;
        let b=code('a😀',2),bad=code('',0),n=0;
        Object.defineProperty(String.prototype,'charCodeAt',{get(){n++;return function(){return 7}}});
        b===56832 && Number.isNaN(bad) && code('abc',0)===7 && n===1
    "#,
        "code",
    );
    assert!(s.function_bailouts > 0);
}

#[test]
fn dense_holes_and_negative_zero() {
    let s = run(
        r#"
        function read(a,i){return a[i]*-1}
        let a=[0,2];
        for(let i=0;i<500;i++)if(read(a,1)!==-2)throw i;
        let n=read(a,0);delete a[1];Object.setPrototypeOf(a,{1:7});
        1/n===-Infinity && read(a,1)===-7
    "#,
        "read",
    );
    assert!(s.function_bailouts > 0);
}

#[test]
fn repeated_misses_retire_code_without_recompiling() {
    let s = run(
        r#"
        function read(o){return o.a+2}
        let o={a:1},n=0;
        for(let i=0;i<500;i++)read(o);
        let p={get a(){n++;return 7}};
        for(let i=0;i<100;i++)if(read(p)!==9)throw i;
        n===100 && read(o)===3
    "#,
        "read",
    );
    assert_eq!(s.function_bailouts, 8);
}

#[test]
fn loop_arguments_replay_a_throwing_element_once_before_call() {
    let mut engine = Engine::new(EngineConfig {
        mode: ExecutionMode::Jit,
        jit_threshold: 1,
        ..Default::default()
    });
    let answer = engine
        .run(
            r#"
        let calls=0,gets=0,a=new Array(600).fill(3);
        let o={accept(x){calls+=x}};
        function feed(o,a){for(let i=0;i<600;i++)o.accept(a[i])}
        feed(o,a);
        Object.defineProperty(a,500,{get(){gets++;throw 11}});
        try{feed(o,a)}catch(e){calls+=e}
        gets===1 && calls===3311
    "#,
        )
        .unwrap();
    assert!(matches!(answer.value.data(), ValueData::Boolean(true)));
    let s = engine
        .jit_stats()
        .into_iter()
        .find(|s| s.name == "feed")
        .unwrap();
    assert!(s.argument_entries > 100 && s.argument_bailouts > 0, "{s:?}");
    assert_eq!(s.function_compile_failures, 0);
}

#[test]
fn captured_write_does_not_bypass_an_immutable_binding() {
    let s = run(
        r#"
        function make(){const x=1;return function choose(v){if(v)x=v;return x}}
        let f=make(),ok=false;
        for(let i=0;i<500;i++)if(f(0)!==1)throw i;
        try{f(42)}catch(e){ok=e instanceof TypeError}
        ok && f(0)===1
    "#,
        "choose",
    );
    assert!(s.function_bailouts > 0);
}

#[test]
fn word_abi_preserves_numbers_tags_and_aliases_across_inline_returns() {
    let s = run(
        r#"
        function pick(x,b){if(b)return x;return this.v}
        function select(o,x,b){let y=o.pick(x,b);return y==null?x:y}
        let o={pick,v:11}, other={}, sym=Symbol('s');
        let data=[undefined,null,true,false,0,-0,1/0,-1/0,NaN,5e-324,4294967295,'text',other,sym,42n,pick];
        for(let i=0;i<800;i++){
            let x=data[i&15];
            if(!Object.is(select(o,x,true),x)||select(o,x,false)!==11)throw i;
        }
        true
    "#,
        "select",
    );
    assert!(s.resident_calls > 500 && s.function_inlines > 500, "{s:?}");
    assert!(s.resident_calls <= s.frame_elisions);
}

#[test]
fn negative_nan_payloads_cannot_forge_spill_indices() {
    let s = run(
        r#"
        function negate(x,b){if(b)return -x;return x}
        let doubles=new Float64Array(1), words=new Uint32Array(doubles.buffer);
        doubles[0]=1;let hi=words[0]===0?1:0;
        for(let i=0;i<600;i++)if(negate(i,true)!==-i)throw i;
        words[hi]=0x7ff90000;words[1-hi]=5;
        let a=negate(doubles[0],true);
        words[hi]=0xfff90000;
        let b=negate(doubles[0],false);
        Number.isNaN(a)&&Number.isNaN(b)&&Object.is(negate(0,true),-0)
    "#,
        "negate",
    );
    assert!(s.resident_calls > 100);
}

#[test]
fn direct_constructor_reloads_prototype_and_honors_object_return() {
    let s = run(
        r#"
        function Pair(x,y,z){this.x=x;this.y=y;return z}
        let old=Pair.prototype, fresh={n:42}, other={};
        for(let i=0;i<900;i++){
            if(i===550)Pair.prototype=fresh;
            let r=new Pair(i,2,i===700?other:0);
            if(i===700){if(r!==other)throw 1;continue}
            if(Object.getPrototypeOf(r)!==(i<550?old:fresh)||r.x!==i||r.y!==2)throw i;
        }
        true
    "#,
        "Pair",
    );
    assert!(s.resident_calls > 100, "{s:?}");
}

#[test]
fn hot_caller_keeps_real_closures_through_gc_and_compaction() {
    let mut e = Engine::new(EngineConfig {
        mode: ExecutionMode::Jit,
        jit_threshold: 1,
        ..Default::default()
    });
    e.run("function discard(){return 1}discard();discard=null")
        .unwrap();
    e.run(
        r#"
        function make(n){return function lookup(o){return n+o.x}}
        function loop(get,o){let s=0;for(let i=0;i<900;i++)s+=get(o);return s}
        let a=make(2),b=make(3);
        if(loop(a,{x:1})!==2700)throw 1
    "#,
    )
    .unwrap();
    let count = |e: &Engine| {
        e.jit_stats()
            .into_iter()
            .find(|s| s.name == "lookup")
            .unwrap()
            .resident_calls
    };
    let before = count(&e);
    assert!(before > 100);
    assert!(e.collect_garbage().retired_modules > 0);
    let v = e
        .run("loop(b,{v:1,x:4})===6300 && loop(a,{x:1})===2700")
        .unwrap()
        .value;
    assert!(matches!(v.data(), ValueData::Boolean(true)));
    assert!(count(&e) > before + 100);
}

#[test]
fn slot_guard_failure_replays_coercion_once_at_the_original_call() {
    let s = run(
        r#"
        function f(o,x){o.x=o.x+1;return x*2}
        let n=0,a={x:0},v={valueOf(){n++;throw 42}};
        for(let i=0;i<800;i++){
            try{f(a,i===600?v:i)}catch(e){if(e!==42||a.x!==601)throw i}
        }
        n===1 && a.x===800
    "#,
        "f",
    );
    assert!(s.resident_calls > 100);
    assert_eq!(s.function_bailouts, 1);
}

#[test]
fn compact_numeric_leaf_does_not_get_a_second_body() {
    let mut e = Engine::new(EngineConfig {
        mode: ExecutionMode::Jit,
        jit_threshold: 1,
        ..Default::default()
    });
    e.run("function add(a,b){return a+b}for(let i=0;i<600;i++)add.call(null,i,1)")
        .unwrap();
    let add = e.jit_stats().into_iter().find(|s| s.name == "add").unwrap();
    assert!(add.native_entries > 320);
    assert_eq!(add.function_compilations, 0);
}

#[test]
fn optimized_branch_checks_immediate_and_spilled_truthiness() {
    let s = run(
        r#"
        function test(x){if(x)return 7;return 9}
        let a=[0,-0,NaN,false,undefined,null,"",0n,
               1,-1,Infinity,true,{},5e-324,"a",1n];
        for(let i=0;i<1024;i++){
            if(test(a[i&15])!==((i&8)?7:9))throw i;
        }
        true
    "#,
        "test",
    );
    assert!(s.resident_calls > 500);
}

#[test]
fn forwarding_a_double_preserves_its_host_representation() {
    let mut e = Engine::new(EngineConfig {
        mode: ExecutionMode::Jit,
        jit_threshold: 1,
        ..Default::default()
    });
    let result = e
        .run(
            r#"
        function pick(x,b){if(b)return x;return x+2}
        let d=new Float64Array([1,-1,0,-2147483648,2147483647]), v;
        for(let i=0;i<1000;i++){
            let x=d[i%5];
            if(pick(x,false)!==x+2)throw i;
            v=pick(x,true);
        }
        v
    "#,
        )
        .unwrap();
    assert!(matches!(result.value.data(), ValueData::Number(n) if *n==2147483647.0));
    let stats = e
        .jit_stats()
        .into_iter()
        .find(|s| s.name == "pick")
        .unwrap();
    assert!(stats.resident_calls > 500);
    assert_eq!(stats.function_bailouts, 0);
}

#[test]
fn two_target_methods_follow_live_prototypes_and_captures() {
    let s = run(
        r#"
        function make(k){return function first(x){return this.n+x+k}}
        function second(x){if(x<0)return this.n;return this.n-x}
        function route(o,x){return o.evalAt(x)+1}
        let a={evalAt:make(3)}, b={evalAt:second};
        let middle={tag:0}, q={tag:1};
        Object.setPrototypeOf(middle,a); Object.setPrototypeOf(q,b);
        let u={n:7},v={n:9};
        Object.setPrototypeOf(u,middle); Object.setPrototypeOf(v,q);
        for(let i=0;i<1200;i++)if(route(i&1?u:v,2)!==(i&1?13:8))throw i;
        a.evalAt=make(7);
        if(route(u,2)!==17||route(v,-1)!==10)throw 1;
        Object.setPrototypeOf(middle,b);
        if(route(u,3)!==5)throw 2;
        middle.evalAt=make(1);
        if(route(u,2)!==11)throw 3;
        delete middle.evalAt;
        let calls=0;
        Object.defineProperty(middle,'evalAt',{get(){calls++;return second},configurable:true});
        if(route(u,2)!==6||calls!==1)throw 4;
        delete middle.evalAt;
        Object.setPrototypeOf(middle,new Proxy(b,{get(t,k){calls++;return t[k]}}));
        if(route(u,2)!==6||calls!==2)throw 5;
        v.evalAt=function(x){calls++; return x*10};
        route(v,4)===41 && calls===3
    "#,
        "route",
    );
    assert!(
        s.polymorphic_inlines > 500 && s.function_bailouts >= 3,
        "{s:?}"
    );
    assert_eq!(s.polymorphic_inlines, s.function_inlines);
}

#[test]
fn two_target_calls_merge_different_returns_and_real_closure_slots() {
    let s = run(
        r#"
        function choose(f,x){return f(x)+1}
        function plus(v){return function add(n){return v+n}}
        function sub(n){if(n<0)return 7;return 8-n}
        let a=plus(3),b=plus(9);
        for(let i=0;i<1000;i++)if(choose(i&1?a:sub,i)!==(i&1?4+i:9-i))throw i;
        if(choose(b,2)!==12 || choose(sub,-1)!==8)throw 1;
        let called=0;
        let p=new Proxy(a,{apply(){called++;return 99}});
        choose(p,1)===100&&called===1&&choose(sub.bind(null,4),99)===5
    "#,
        "choose",
    );
    assert!(
        s.polymorphic_inlines > 500 && s.function_bailouts >= 2,
        "{s:?}"
    );
}
