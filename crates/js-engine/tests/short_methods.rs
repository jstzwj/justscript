//! Check the read-only method path against observable changes to its inputs.
use js_engine::{Engine, EngineConfig, ExecutionMode};
use js_runtime::value::ValueData;

fn check(source: &str) {
    for mode in [ExecutionMode::Interpret, ExecutionMode::Jit] {
        if mode == ExecutionMode::Jit && !cfg!(feature = "jit") {
            continue;
        }
        let mut engine = Engine::new(EngineConfig {
            mode,
            jit_threshold: 1,
            ..Default::default()
        });
        let result = engine.run(source).unwrap();
        assert!(
            matches!(result.value.data(), ValueData::Boolean(true)),
            "{mode:?} returned {:?}",
            result.value
        );
    }
}

#[test]
fn late_read_failure_does_not_replay_a_getter_or_an_index_conversion() {
    check(
        r#"
        let hits=0, p={get(i){return this.list[i].n}}, o=Object.create(p);
        o.list=[{n:7}];
        for(let i=0;i<240;i++)if(o.get(0)!==7)throw i;
        let key={toString(){hits++;return "0"}};
        if(o.get(key)!==7||hits!==1)throw "key";
        Object.defineProperty(o.list[0],"n",{get(){hits++;throw 42}});
        try{o.get(0);throw 1}catch(e){if(e!==42) throw e}
        o.list=new Proxy(o.list,{get(t,k){hits++;return {n:+k+1}}});
        o.get(3)===4&&hits===3
    "#,
    );
}

#[test]
fn nested_methods_read_live_closures_and_recheck_prototype_slots() {
    check(
        r#"
        function make(x){return function plus(a){return this.n+x+a}}
        let first=make(10), other=make(20), p={f:first}, child=Object.create(p);
        let holder={child,calc(x){return this.child.f(x)}};
        child.n=3;
        for(let i=0;i<201;i++)if(holder.calc(i)!==i+13)throw i;
        p.f=other;
        if(holder.calc(1)!==24)throw "closure";
        p.f=first.bind({n:4});
        if(holder.calc(1)!==15)throw "bound";
        let hits=0;
        p.f=new Proxy(other,{apply(t,r,x){hits++;return Reflect.apply(t,r,x)+1}});
        if(holder.calc(1)!==25||hits!==1)throw "proxy";
        Object.defineProperty(child,"f",{get(){hits++;return other}});
        holder.calc(2)===25&&hits===2
    "#,
    );
}

#[test]
fn staged_calls_preserve_binding_arguments_control_flow_and_numeric_edges() {
    check(
        r#"
        function capture(a,b){return ()=>[a,b,this]}
        function rest(a,...r){return r[1]}
        function DEFAULT(a=1){return a}
        function alias(a){arguments[0]=4;return a}
        function wrap(a){try{return obj.fail(a)}catch(e){return e}}
        let obj={capture,rest,alias,DEFAULT,fail(x){throw x},mul(a){return this.x*a},x:-1};
        let f=obj.capture(8);obj.capture(9,10);
        for(let i=0;i<120;i++)if(obj.mul(i)!==-i)throw i;
        let saved=f();
        saved[0]===8&&saved[1]===undefined&&saved[2]===obj
        &&obj.rest(2,3,4)===4&&obj.alias(1)===4&&obj.DEFAULT()===1
        &&wrap(42)===42&&Object.is(obj.mul(0),-0)&&obj.mul("2")===-2
    "#,
    );
}

#[test]
fn eval_and_with_can_change_name_resolution_between_calls() {
    check(
        r#"
        var k=11;
        function factory(){var o={f(){return k}};return [o,()=>eval("k")]}
        const [obj, read]=factory();
        for(let i=0;i<134;i++)if(obj.f()!==11)throw i;
        let n=0;Object.defineProperty(globalThis,"dynamicName",{configurable:true,get(){return ++n}});
        obj.f=function(){return dynamicName};
        if(obj.f()!==1||n!==1)throw "getter";
        with({k:42}){obj.f=function(){return k}}
        obj.f()===42&&read()===11
    "#,
    );
}

#[test]
fn apply_forwarding_observes_both_lookups_and_exposes_real_arguments_on_miss() {
    check(
        r#"
        function pass(x){return this.fn.apply(this,arguments)}
        function fn(a,b){return this.k + a + b}
        let o={pass,fn,k:5};
        for(let i=0;i<120;i++)if(o.pass(2,i)!==i+7)throw "apply";
        let order="", seen;
        Object.defineProperty(o,"fn",{get(){order+="f";return fn}});
        Object.defineProperty(fn,"apply",{get(){order+="a";return function(receiver,args){
            order+="c";seen=args;return this===fn&&receiver===o;
        }}});
        if(!o.pass(3,4)||order!=="fac")throw order;
        seen.callee===pass && seen[0]===3 && seen[1]===4 && seen.length===2
            && Object.prototype.toString.call(seen)==="[object Arguments]"
    "#,
    );
}

#[test]
fn apply_forwarding_checks_strict_callee_and_preserves_constructor_returns() {
    check(
        r#"
        function Wrap(){this.set.apply(this,arguments)}
        function Other(){return this.set.apply(this,arguments)}
        function set(x){if(x<0)throw x;this.n=x;return {value:x}}
        Wrap.prototype.set=Other.prototype.set=set;
        let ok=new Wrap(42).n===42 && new Other(7).value===7;
        try{new Wrap(-2);throw 1}catch(e){if(e!==-2)throw "bad throw"}
        function strict(){"use strict";return this.fn.apply(this,arguments)}
        const holder={fn:{apply(r,a){try{a.callee}catch(e){return e instanceof TypeError}}},strict};
        ok && holder.strict("v")
    "#,
    );
}

#[test]
fn optimized_comparisons_distinguish_nan_and_handle_spilled_inputs() {
    check(
        r#"
        function f(x,y){return !(x===y)}
        function g(x,y){return !(x==y)}
        let ok=true;
        for(let i=0;i<960;i++){if(f(i,i)||!g(i,i+1))ok=false}
        let x={},y={},n=0;
        ok && !f(-0,+0) && f(NaN,NaN) && !f(x,x) && f(x,y)
           && !g(null,void 0) && !g({valueOf(){n++;return 1}},1) && n===1
    "#,
    );
}
