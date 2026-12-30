//! Hot dispatch must not skip observable operations or reuse a stale frame.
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
        let result = engine.run(source).unwrap().value;
        assert!(
            matches!(result.data(), ValueData::Boolean(true)),
            "{mode:?} returned {result:?}"
        );
    }
}

#[test]
fn instanceof_observes_live_prototypes_bound_targets_and_hooks() {
    check(
        r#"
        function C() {}
        function is(v, c) { return v instanceof c }
        let a=new C(), b=Object.create(a), n=0, log="";
        for(let i=0;i<500;i++) if(is(b,C)) n++;
        C.prototype={};
        let changed=!is(a,C) && !is(b,C) && is(new C(), C.bind(null));
        let p=new Proxy({}, { getPrototypeOf(){log+="P";return C.prototype} });
        let hit=is(p,C);
        Object.defineProperty(C,Symbol.hasInstance,{configurable:true,
            get(){log+="G";return function(x){log+="F";return this===C && x===123}}});
        let hook=is(123,C) && !is(p,C);
        delete C[Symbol.hasInstance];
        C.prototype=42;
        let primitive=!is(false,C), threw=false;
        try {is(a,C)} catch(e){threw=e instanceof TypeError}
        changed && hit && hook && primitive && threw && n===500 && log==="PGFGF"
        "#,
    );
}

#[test]
fn instanceof_inherited_getter_and_revoked_proxy_throw() {
    check(
        r#"
        function C() {}
        function check(x) {return x instanceof C}
        let x=new C(), count=0, thrown=0;
        for(let i=0;i<128;i++) if(check(x)) count++;
        let {proxy, revoke}=Proxy.revocable(x, {});
        revoke();
        try {check(proxy)} catch(e){if(e instanceof TypeError) thrown++}
        Object.setPrototypeOf(C, {get [Symbol.hasInstance](){throw 45}});
        try {check(null)} catch(e){if(e===45) thrown++}
        count===128 && thrown===2
        "#,
    );
}

#[test]
fn global_accessors_reenter_and_mutate_captured_bindings() {
    check(
        r#"
        function build(){
            let x=1;
            const c=3;
            function deep(i){return i ? i+deep(i-1) : ++x}
            Object.defineProperty(globalThis, 'remote', {get(){return deep(40)}});
            function read(){let before=x; return remote-before+x}
            let a=read(),b=read(),bad=false,tdz=false;
            function load(){return later}
            try{load()}catch(e){tdz=e instanceof ReferenceError}
            let later=4;
            function write(){'use strict';c=7}
            try{write()}catch(e){bad=e instanceof TypeError}
            return a===823 && b===824 && bad && tdz && x===3 && c===3 && load()===4
        }
        build()
        "#,
    );
}

#[test]
fn data_literals_preserve_descriptors_and_do_not_call_inherited_setters() {
    check(r#"
        let calls=0, keys=0;
        let proto={ set x(v){calls++} };
        let key={toString(){keys++;return 'x'}};
        function make(n){
            let v={__proto__:proto,x:n,y:2,x:n+1,[key]:n+2};
            return [v,[n,v,undefined],[],{}]
        }
        let ok=true;
        for(let i=0;i<80;i++){
            let a=make(i), b=make(i+1), o=a[0];
            let d=Object.getOwnPropertyDescriptor(o,"x");
            if(!d.configurable||!d.enumerable||!d.writable||d.value!==i+2) ok=false;
            if(Object.getPrototypeOf(o)!==proto||Object.keys(o).join('')!=='xy') ok=false;
            if(a===b || a[2]===b[2] || a[3]===b[3] || a[1].length!==3 ||
               a[1][1]!==o || !(2 in a[1]) || a[2].length!==0) ok=false;
        }
        ok && keys===160 && calls===0
    "#);
}

#[test]
fn inherited_named_data_rechecks_accessors_and_live_function_properties() {
    check(r#"
        function f(a) { return [arguments.length, f.slot, a.method, a.length] }
        let log="", saved=String.prototype.method;
        f.slot=1;
        String.prototype.method=7;
        for(let i=0;i<60;i++) f("abc");
        let first=f("abc",42);
        Object.defineProperty(String.prototype, "method",{get(){
            'use strict';log+=typeof this;return 8
        }});
        Object.defineProperty(f, 'slot',{get(){log+='f';return 2}});
        let second=f("a😀");
        first.join()==="2,1,7,3" && second.join()==="1,2,8,3" && log==="fstring"
    "#);
}
