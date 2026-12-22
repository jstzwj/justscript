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
