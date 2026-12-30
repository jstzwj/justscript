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
fn nested_compact_methods_reload_receivers_and_abandon_both_frames_on_miss() {
    let mut engine = jit(1);
    check(&mut engine, r#"
        function read(i) { return this.items[i].value; }
        function forward(i) { return this.inner.read(i); }
        let item = {value: 2};
        let outer = {forward, inner: {read, items: [item]}};
        let n = 0, hits = 0;
        for (let i = 0; i < 800; ++i) n += outer.forward(0);
        Object.defineProperty(item, 'value', {get() { hits++; return 8; }});
        n += outer.forward(0);
        outer.inner.read = function () { return 10; };
        n += outer.forward(0);
        let caught = false;
        Object.defineProperty(outer.inner, 'read', {get() { ++hits; throw 42; }});
        try { outer.forward(0); } catch (e) { caught = e === 42; }
        caught && hits === 2 && n === 1618
    "#);
    assert!(stats(&engine, "<main>").call_ic.compact_methods > 0);
    assert_eq!(stats(&engine, "read").calls, 801);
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

#[test]
fn conditional_numeric_targets_share_one_guard_and_read_the_live_callee() {
    let mut engine = jit(1);
    check(
        &mut engine,
        r#"
        function up(x){return x+1}
        function down(x){return x-2}
        function swapped(x){return x*2}
        function mix(n){
            let x=0;
            for(let i=0;i<n;i++){
                let f=i&1?up:down;
                x=f(x);
            }
            return x;
        }
        if(mix(2000)!==-1000)throw 1;
        let saved=up;
        up=swapped;
        if(mix(4)!==-12)throw 2;
        up=saved.bind(null,42);
        if(mix(4)!==43)throw 3;
        let calls=0;
        up=new Proxy(saved,{apply(){calls++;return 8}});
        mix(6)===8 && calls===3
        "#,
    );
    for name in ["up", "down"] {
        assert!(stats(&engine, name).optimizations.inlined_calls > 800);
    }
    assert!(stats(&engine, "mix").optimizations.integer_branches >= 4000);
}

#[test]
fn bit_tests_preserve_operand_effects_and_fresh_loop_bindings() {
    let mut engine = jit(1);
    check(
        &mut engine,
        r#"
        function test(a){
            let out=[], count=0;
            for(let i=0;i<20;i++){
                let x=i===10?a:i;
                if(x&1)count++;
                if(x^1)count+=2;
                if(x|0)count+=4;
                out.push(()=>x);
            }
            return count===10+1+38+76 && out[0]()===0 && out[10]()===a && out[19]()===19;
        }
        let calls=0;
        test({valueOf(){calls++;return 3}}) && calls===3
    "#,
    );
}

#[test]
fn apply_forwarding_rechecks_method_and_intrinsic_before_allocating_arguments() {
    let mut engine = jit(1);
    check(
        &mut engine,
        r#"
        function pass(){return this.compute.apply(this,arguments)}
        function make(k){return function compute(x,y){return this.n+x*y+k}}
        let o={pass,compute:make(2),n:7};
        for(let i=0;i<1500;i++)if(o.pass(i,2)!==9+i*2)throw i;
        o.compute=make(10);
        if(o.pass(4,3)!==29)throw 1;
        let hits=0;
        Object.defineProperty(o.compute,'apply',{configurable:true,get(){
            hits++;return function(receiver,args){return receiver.n+args.length}
        }});
        if(o.pass(3,5,7)!==10||hits!==1)throw 2;
        delete o.compute.apply;
        let saved=Function.prototype.apply;
        Function.prototype.apply=function(){return 55};
        let changed=o.pass(9,5);
        Function.prototype.apply=saved;
        if(changed!==55||o.pass(2,3)!==23)throw 3;
        Object.defineProperty(o,'compute',{get(){hits++;throw 41}});
        try{o.pass(1,2);throw 4}catch(e){if(e!==41)throw e}
        hits===2
    "#,
    );
    let pass = stats(&engine, "pass");
    assert!(
        pass.forwarded_calls > 500 && pass.resident_calls > 500,
        "{pass:?}"
    );
}

#[test]
fn constructed_wrapper_preserves_return_rule_and_inherited_setters() {
    let mut engine = jit(1);
    check(
        &mut engine,
        r#"
        function Point(){this.write.apply(this,arguments)}
        function Other(){return this.write.apply(this,arguments)}
        function write(x,y,r){this.x=x;this.y=y;return r}
        let replacement={}, saved;
        Point.prototype.write=Other.prototype.write=write;
        for(let i=0;i<1700;i++){
            let p=new Point(i,7,replacement);
            if(p.x!==i || p.y!==7 || p===replacement)throw i;
            if(new Other(i,3,replacement)!==replacement)throw i;
        }
        Point.prototype={write,set x(v){saved=v}};
        let p=new Point(19,8,null);
        if(saved!==19 || p.x!==undefined || p.y!==8)throw 1;
        Point.prototype={get write(){throw 42}};
        try{new Point(1,2);throw 2}catch(e){if(e!==42)throw e}
        true
    "#,
    );
    for name in ["Point", "Other"] {
        let info = stats(&engine, name);
        assert!(
            info.forwarded_calls > 500 && info.resident_calls > 500,
            "{info:?}"
        );
    }
}

#[test]
fn fused_method_reloads_arguments_after_getters_and_resumes_at_the_call() {
    let mut engine = jit(1);
    check(
        &mut engine,
        r#"
        function add(n){return this.k+n}
        let proto={add}, obj={k:4}, holder={obj};
        Object.setPrototypeOf(obj,proto);
        function exercise(h) {
            let n=2, hits=0;
            for(let i=0;i<1000;i++)if(h.obj.add(n)!==6)throw i;
            Object.defineProperty(proto,'add',{configurable:true,get(){
                hits++;n=9;return add
            }});
            if(h.obj.add(n)!==13||hits!==1)throw 1;
            Object.defineProperty(proto,'add',{get(){hits++;throw 42}});
            try{h.obj.add(n);throw 2}catch(e){if(e!==42)throw e}
            try{h.obj.add(z);let z=4;throw 3}catch(e){if(e!==42)throw e}
            try{({add}).add(z);let z=7;throw 4}catch(e){if(!(e instanceof ReferenceError))throw e}
            return hits===3;
        }
        exercise(holder)
    "#,
    );
    let s = stats(&engine, "exercise");
    assert!(
        s.method_calls > 400 && s.property_ic.prototype_hits > 800,
        "{s:?}"
    );
}

#[test]
fn named_lookup_rejects_shadowing_and_dictionary_accessors() {
    let mut engine = jit(1);
    check(
        &mut engine,
        r#"
        function read(o){return o.method()}
        function A(){}
        A.prototype.method=function(){return this.x}
        let o=new A();o.x=42;
        for(let i=0;i<100;i++)if(read(o)!==42)throw i;
        A.prototype.method=function(){return 8};
        if(read(o)!==8)throw 1;
        let k=0;
        Object.defineProperty(A.prototype,'method',{get(){k++;return function(){return 9}},configurable:true});
        if(read(o)!==9 || k!==1)throw 2;
        o={x:42};Object.setPrototypeOf(o,{method(){return this.x+1}});
        if(read(o)!==43)throw 3;
        o.method=function(){return 7};
        if(read(o)!==7)throw 4;
        delete o.method;
        read(o)===43 && k===1
    "#,
    );
    assert!(stats(&engine, "read").property_ic.prototype_hits > 80);
}

#[test]
fn null_comparisons_do_not_coerce_or_confuse_strict_equality() {
    let mut engine = jit(1);
    check(
        &mut engine,
        r#"
        function f(x){return (x==null?1:0)+(x===null?2:0)+(null!=x?4:0)}
        let o={valueOf(){throw 1}};
        f(undefined)===1 && f(null)===3 && f(0)===4 && f(o)===4 && f(0n)===4
    "#,
    );
    assert_eq!(stats(&engine, "f").numeric_slow_paths, 0);
}

#[test]
fn constructor_inline_rechecks_the_entire_prototype_path() {
    let mut engine = jit(1);
    check(
        &mut engine,
        r#"
        function Point(x,y){this.x=x;this.y=y}
        let a=[], hits=0, received;
        for(let i=0;i<640;i++) a.push(new Point(i,{i}));
        if(a[0].x!==0 || a[88].y.i!==88 || a[1]===a[2]) throw 'alias';
        let middle={};
        Object.setPrototypeOf(Point.prototype, middle);
        Object.defineProperty(middle,'y',{set(v){hits++;received=this.x+v}});
        let b=new Point(4,5);
        if(hits!==1||received!==9||Object.hasOwn(b,'y')) throw 'setter';
        Point.prototype={get x(){return 42}};
        let c=new Point(3,4);
        c.x===42 && !Object.hasOwn(c,'x') && c.y===4
    "#,
    );
    let point = stats(&engine, "Point");
    assert!(point.optimizations.inlined_calls >= 90, "{point:?}");
    assert_eq!(point.calls, 642);
    assert_eq!(point.calls, point.native_entries + point.optimizations.inlined_calls);
}

#[test]
fn forwarded_constructor_rechecks_the_method_and_its_apply() {
    let mut engine = jit(1);
    check(
        &mut engine,
        r#"
        function Wrapper(){this.init.apply(this,arguments)}
        function init(a,b){if(!a)a=3;this.a=a;this.b=b?b:5}
        Wrapper.prototype.init=init;
        let list=[];
        for(let i=0;i<640;i++)list.push(new Wrapper(i,i&1));
        if(list[0].a!==3||list[2].b!==5||list[3].b!==1)throw 'default';
        let calls=0;
        init.apply=function(obj,args){calls++;obj.k=args[1]};
        let a=new Wrapper(7,8);
        delete init.apply;
        Object.defineProperty(Wrapper.prototype,'init',{get(){calls++;return init}});
        let b=new Wrapper(1,2);
        a.k===8&&calls===2&&b.a===1&&b.b===2
    "#,
    );
    for name in ["Wrapper", "init"] {
        let function = stats(&engine, name);
        assert!(function.optimizations.inlined_calls >= 90, "{function:?}");
    }
}

#[test]
fn literal_equality_handles_boolean_aliases_and_alternate_entries() {
    let mut engine = jit(1);
    check(
        &mut engine,
        r#"
        function bits(x){return (x===false?1:0)+(x!==true?2:0)+(false===x?4:0)+(!x?8:0)}
        function join(flag,x){return x===(flag?false:true)}
        function effect(x){if(x==false)return 7;return 0}
        let calls=0;
        const object = { valueOf(){ ++calls; return 0 } };
        let ok = bits(false)===15 && bits(true)===0 && bits(undefined)===10
            && bits(0)===10 && bits(0n)===10 && bits("")===10 && bits(object)===2
            && !join(false,false) && join(false,true) && join(true,false);
        ok && calls===0 && effect(object)===7 && calls===1
    "#,
    );
    assert_eq!(stats(&engine, "bits").numeric_slow_paths, 0);
}
