//! Long-running, non-reentrant loops must retain normal JavaScript effects.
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
            "{mode:?}: {result:?}"
        );
    }
}

#[test]
fn preserve_arithmetic_order_update_and_final_trip() {
    check(
        r#"
        function sum(n,x){let s=0,i=0;for(;i<n;i++)s+=x;return [s,i]}
        function reverse(n){let s=0,i=n;for(;i>=1;i--)s-=i;return [s,i]}
        function product(n){let s=-1;for(let i=0;i<n;i++)s*=0;return s}
        function sub(n){let s=12;for(let i=0;i<n;i++)s/=2;return s}
        let a=sum(1000,0.1), b=reverse(1000);
        a[0]===99.9999999999986 && a[1]===1000 &&
        b[0]===-500500 && b[1]===0 && Object.is(product(1000),-0) &&
        sub(512) === 12 / 2 ** 512 && sum(1000,2147483647)[0]===2147483647000
    "#,
    );
}

#[test]
fn data_snapshots_do_not_hide_accessors_holes_or_rebinding() {
    check(
        r#"
        function sum(a,n){let s=0;for(let i=0;i<n;i++)s+=a[i&3];return s}
        function update(o,n){for(let i=0;i<n;i++)o.x=o.x+1;return o.x}
        function add(a,b){return a+b}
        function fold(n){let s=0;for(let i=0;i<n;i++)s=add(s,i);return s}
        function read(o,n){let s=0;for(let i=0;i<n;i++)s+=o.get();return s}
        let hits=0, writes=0, a=[0,,2,3], p={get 1(){hits++;return 1}};
        Object.setPrototypeOf(a,p);
        let obj={get x(){hits++;return 2},set x(v){writes+=v}};
        let o={x:2,get(){return this.x}};
        let ok=sum(a,1000)===1500 && hits===250 &&
            update(obj,1000)===2 && writes===3000 && hits===1251 &&
            update({x:2147483640},1000)===2147484640 &&
            fold(1000)===499500 && read(o,1000)===2000;
        let f=add;
        add=new Proxy(f,{apply(){hits++;return 1}});
        o.get=o.get.bind({x:3});
        ok && read(o,1000)===3000 && fold(1000)===1 && hits===2251
    "#,
    );
}

#[test]
fn exceptional_iteration_observes_live_state() {
    check(
        r#"
        function run(o,n) {
            let i=0,s=0;
            try {for(;i<n;i++)s+=o.get()} catch(err){return [s,i,err]}
        }
        let count=0;
        let obj={get(){if(++count===600)throw 42;return 3}};
        let r=run(obj,1000);
        r[0]===1797 && r[1]===599 && r[2]===42 && count===600
    "#,
    );
}

#[test]
fn dense_updates_replay_only_the_failed_trip() {
    check(
        r#"
        function run(a,b,n) {
            try {while(--n>=0){a[n]+=1;b[n]*=3}} catch(e){return n+e}
        }
        let a=new Array(128).fill(1), b=new Array(128).fill(2), hits=0;
        b[25]={valueOf(){hits++;throw 17}};
        run(a,b,128)===42 && hits===1 && a[25]===2 && a[24]===1 && b[26]===6
    "#,
    );
}

#[test]
fn dense_operations_preserve_snapshots_and_numeric_conversions() {
    check(
        r#"
        function copy(a,b,c,n) {
            let i=-1, j=0;
            while(++i<n) {
                let x=a[i];
                b[j]=(x>>>1)+(x|0);
                c[j++]=(x<<i)^(x>>3);
            }
            return i+j;
        }
        let v=[0,-0,1,1.5,-3.7,NaN,Infinity,-Infinity,-2147483649,4294967297,1e34];
        let a=new Array(256), b=new Array(256).fill(0), c=new Array(256).fill(1);
        for(let i=0;i<256;i++)a[i]=v[i%v.length];
        let ok=copy(a,b,c,256)===512;
        for(let i=0;i<256;i++){
            let x=a[i];
            if(b[i]!==((x>>>1)+(x|0)) || c[i]!==((x<<i)^(x>>3)))ok=false;
        }
        ok
    "#,
    );
}

#[test]
fn guarded_targets_keep_closure_identity_and_alternating_costs() {
    check(
        r#"
        function make(x){return y=>x+y}
        function fold(a,b,n){
            let s=0;
            for(let i=0;i<n;i++){let f=i&1?a:b;s=f(s)}
            return s
        }
        let hits=0,a=make(2),b=make(3);
        let ok=fold(a,b,1001)===2503 && fold(b,a,1001)===2502;
        let p=new Proxy(a,{apply(f,t,args){hits++;return args[0]-1}});
        ok && fold(p,b,1000)===1000 && hits===500 &&
        fold(a,b.bind(null,5),1001)===8
    "#,
    );
}

#[test]
fn guarded_methods_recheck_prototypes_and_receiver_identity() {
    check(
        r#"
        function invoke(o,x){return o.apply(x)*2}
        function fold(a,b,n){
            let s=0;
            for(let i=0;i<n;i++)s+=invoke(i&1?a:b,i);
            return s
        }
        let hits=0, proto={apply(x){return this.n+x}};
        let a={n:1}, b={n:2};
        Object.setPrototypeOf(a,proto);Object.setPrototypeOf(b,proto);
        let ok=fold(a,b,1000)===1002000;
        proto.apply=function(x){return this.n-x};
        ok=ok&&fold(a,b,1000)===-996000;
        Object.defineProperty(a,'apply',{get(){hits++;return proto.apply}});
        ok && fold(a,b,1000)===-996000 && hits===500
    "#,
    );
}

#[test]
fn bit_test_joins_preserve_both_sums_and_counter() {
    check(
        r#"
        function f(n,x){
            let s=0,t=0,i=n;
            for(;i>=0;i--){if(i&5)s+=x;else s-=1;t+=s}
            return [s,t,i]
        }
        let r=f(1000,0.1),s=0,t=0;
        for(let j=1000;j>=0;j--){s+=(j&5)?0.1:-1;t+=s}
        r[0]===s && r[1]===t && r[2]===-1
    "#,
    );
}

#[cfg(feature = "jit")]
#[test]
fn long_polymorphic_calls_retain_activation_counts() {
    let mut engine = Engine::new(EngineConfig {
        mode: ExecutionMode::Jit,
        jit_threshold: 1,
        ..Default::default()
    });
    let result = engine
        .run(
            r#"
        function plus(s){return s+1}
        function minus(s){return s-1}
        function fold(n){
            let sum=42;
            for(let i=0;i<n;i++){let f=i&1?plus:minus;sum=f(sum)}
            return sum
        }
        fold(1001)
    "#,
        )
        .unwrap();
    assert!(matches!(result.value.data(), ValueData::Integer(41)));
    let stats = engine.jit_stats();
    let named = |name: &str| stats.iter().find(|f| f.name == name).unwrap();
    assert!(
        named("fold").optimizations.fold_iterations > 900,
        "{stats:?}"
    );
    for (name, count) in [("plus", 500), ("minus", 501)] {
        let f = named(name);
        assert_eq!(f.calls, count);
        assert_eq!(f.native_entries + f.optimizations.inlined_calls, count);
    }
}

#[test]
fn closures_publish_only_guarded_mutable_captures() {
    check(
        r#"
        function counter(x, inc, mask) {
            return [function next(){x=(x+inc)&mask;return x},()=>x]
        }
        function sum(next,n){
            let s=0;
            for(let i=0;i<n;i++)s+=next();
            return s
        }
        function compare(x,d,m){
            let c=counter(x,d,m), s=0;
            for(let i=0;i<1003;i++){x=(x+d)&m;s+=x}
            return sum(c[0],1003)===s && c[1]()===x
        }
        function fractional(x){
            return [function(){x=x-0.1;return x},()=>x]
        }
        let pair=fractional(3.2), x=3.2, expected=0;
        for(let j=0;j<1300;j++){x-=0.1;expected+=x}
        let ok=sum(pair[0],1300)===expected && pair[1]()===x;
        ok && compare(0,3,255) && compare(-31,0.5,15) &&
        compare(2147483535,2147483647,-1) && compare(3.7,1e25,127)
    "#,
    );
}

#[test]
fn capture_aliases_const_and_exceptions_follow_ordinary_semantics() {
    check(
        r#"
        function sum(next,n){let s=0;for(let i=0;i<n;i++)s+=next();return s}
        function both(a,b,n){let s=0;for(let i=0;i<n;i++)s+=a()+b();return s}
        function counter(x){
            return [function(){x=x+1;return x},()=>x]
        }
        function fixed(){
            const x=1;
            return function(){x=x+1;return x}
        }
        let c=counter(0), ok=both(c[1],c[0],1000)===1000000 && c[1]()===1000;
        ok=ok && both(c[0],c[1],1000)===3001000 && c[1]()===2000;
        let failed=0;
        try{sum(fixed(),1000)}catch(e){if(e instanceof TypeError)failed++}
        let x=0;
        function throwing(){x=x+1;if(x===601)throw 17;return x}
        try{sum(throwing,1000)}catch(e){if(e===17)failed++}
        ok && failed===2 && x===601
    "#,
    );
}

#[test]
fn fresh_receivers_must_not_hide_inherited_descriptors_or_escape() {
    check(
        r#"
        function Point(x,y){this.x=x;this.y=y}
        function read(P,n){
            let s=0;
            for(let i=0;i<n;i++){let p=new P(i,2);s+=p.x+p.y}
            return s
        }
        let ok=read(Point,1000)===501500, hits=0;
        Object.defineProperty(Point.prototype,"x",{
            set(v){hits++;this.other=v}, get(){return this.other+1}
        });
        ok=ok && read(Point,1000)===502500 && hits===1000;
        Point.prototype={};
        Object.defineProperty(Point.prototype,"x",{value:5,writable:false});
        ok=ok && read(Point,1000)===7000;
        let last;
        function Escaping(x,y){this.x=x;this.y=y;last=this}
        ok=ok && read(Escaping,1000)===501500 && last.x===999;
        let proxied=new Proxy(Point,{construct(P,args){hits++;return {x:args[0],y:1}}});
        ok && read(proxied,1000)===500500 && hits===2000
    "#,
    );
}

#[cfg(feature = "jit")]
#[test]
fn scalar_replacement_and_mutable_capture_use_live_inputs() {
    let mut engine = Engine::new(EngineConfig {
        mode: ExecutionMode::Jit,
        jit_threshold: 1,
        ..Default::default()
    });
    let result = engine
        .run(
            r#"
        function Point(x,y){this.x=x;this.y=y}
        function points(n){
            let s=0;
            for(let i=0;i<n;i++){let p=new Point(i,3);s+=p.x+p.y}
            return s
        }
        function make(x){return function next(){x=(x+3)&255;return x}}
        function count(next,n){let s=0;for(let i=0;i<n;i++)s+=next();return s}
        let c=make(42);
        points(1000)===502500 && count(c,1024)===130560 && c()===45
    "#,
        )
        .unwrap();
    assert!(matches!(result.value.data(), ValueData::Boolean(true)));
    let stats = engine.jit_stats();
    let named = |name: &str| stats.iter().find(|f| f.name == name).unwrap();
    assert!(
        named("points").optimizations.elided_allocations > 900,
        "{stats:?}"
    );
    assert!(
        named("count").optimizations.fold_iterations > 900,
        "{stats:?}"
    );
    assert_eq!(named("Point").calls, 1000);
    assert_eq!(named("next").calls, 1025);
}

#[test]
fn array_strips_preserve_cross_trip_dependencies_and_failure_positions() {
    check(
        r#"
        function shift(a,n){
            for(let i=1;i<n;i++)a[i]=a[i-1]+1
        }
        function transform(a,b,n) {
            let i=0,s=0;
            try {for(;i<n;i++){s+=a[i]*0.2;b[i]=a[i]+1;a[i]*=3}}
            catch(e){return [i,s,e]}
        }
        function reverse(a,b,n){
            let j=0;
            while(--n>=0)b[j++]=a[n]+n;
            return j
        }
        let a=new Array(513).fill(0), b=new Array(513).fill(3), hits=0;
        shift(a,513);
        let ok=a[512]===512 && reverse(a,b,513)===513 && b[512]===0 && b[0]===1024;
        a[133]={valueOf(){hits++;throw 91}};
        let sum=0;
        for(let k=0;k<133;k++)sum+=k*0.2;
        let r=transform(a,b,513);
        ok && r[0]===133 && r[1]===sum && r[2]===91 && hits===1 &&
        b[132]===133 && b[133]===758 && a[132]===396 && a[134]===134
    "#,
    );
}

#[test]
fn array_strips_keep_order_across_partial_chunks_and_holes() {
    check(
        r#"
        function dot(a,b,n){let s=-0;for(let i=0;i<n;i++)s+=a[i]*b[i];return s}
        function write(a,b,n){for(let i=0;i<n;i++){a[i]+=i;b[i]=i+0.5}}
        let a=new Array(519).fill(0.1),b=new Array(519).fill(3),reads=0;
        let ok=true;
        for(let n=191;n<=519;n++){
            let expected=-0;
            for(let i=0;i<n;i++)expected+=0.1*3;
            if(dot(a,b,n)!==expected)ok=false;
        }
        let proto=Object.create(Array.prototype);
        Object.defineProperty(proto,132,{get(){reads++;return 5}});
        delete a[132];
        Object.setPrototypeOf(a,proto);
        dot(a,b,519);
        ok=ok && reads===1;
        let setters=0;
        Object.defineProperty(b,231,{set(v){setters++;throw 42}});
        try{write(a,b,519)}catch(e){ok=ok && e===42}
        ok && setters===1 && a[231]===231.1 && a[232]===0.1 && b[230]===230.5 && b[232]===3
    "#,
    );
}

#[test]
fn invariant_literal_tests_preserve_legacy_captures_and_observable_calls() {
    check(
        r#"
        function count(s,n) {
            let total=0;
            for(let i=0;i<n;i++)total+=/a(b+)c/gy.test(s);
            return total;
        }
        if (count("abbc",2048)!==2048 || RegExp.$1!=="bb" || RegExp.input!=="abbc")
            throw "match";
        if (count("zabc",2048)!==0 || RegExp.$1!=="bb") throw "sticky";
        const exec=RegExp.prototype.exec, test=RegExp.prototype.test;
        let calls=0, fresh=new Set();
        RegExp.prototype.exec=function(s){fresh.add(this);calls++;return exec.call(this,s)};
        if(count("abc",517)!==517 || calls!==517 || fresh.size!==517)throw "exec hook";
        RegExp.prototype.exec=exec;
        calls=0;
        Object.defineProperty(RegExp.prototype,"test",{get(){calls++;return test},configurable:true});
        if(count("ac",518)!==0 || calls!==518)throw "test getter";
        Object.defineProperty(RegExp.prototype,"test",{value:test,writable:true});
        calls=0;
        count({toString(){calls++;return "abc"}},519);
        calls===519
        "#,
    );
}

#[cfg(feature = "jit")]
#[test]
fn literal_predicate_enters_the_loop_optimizer() {
    let mut engine = Engine::new(EngineConfig {
        mode: ExecutionMode::Jit,
        jit_threshold: 1,
        ..Default::default()
    });
    engine
        .run(
            r#"
        function matches(s,n){let x=0;for(let i=0;i<n;i++)x+=/x+/u.test(s);return x}
        if(matches("xxx",1024)!==1024)throw "count";
    "#,
        )
        .unwrap();
    let stats = engine.jit_stats();
    let f = stats.iter().find(|f| f.name == "matches").unwrap();
    assert!(f.optimizations.fold_iterations > 900, "{stats:?}");
}

#[test]
fn numeric_diamonds_preserve_side_effects_and_the_failing_iteration() {
    check(
        r#"
        function update(a,b,n){
            var i=0,x=0,s=0;
            try {
                for(;i<n;i++){
                    x=a[i];
                    if(x<0)x=-x;
                    else if(x>80)x=80;
                    s+=x;
                    a[i]=x+1;
                    b[i]=s;
                }
            } catch(e) {return [i,x,s,e]}
            return [i,x,s,0];
        }
        let a=Array.from({length:204},(_,i)=>i-30), b=new Array(204).fill(0);
        let calls=0, proto=Object.create(Array.prototype);
        Object.defineProperty(proto,127,{set(v){calls++;throw v}});
        delete b[127];
        Object.setPrototypeOf(b,proto);
        let r=update(a,b,204);
        let ok=r[0]===127 && r[1]===80 && r[2]===5065 && r[3]===5065 &&
            calls===1 && a[126]===81 && a[127]===81 && a[128]===98 &&
            b[126]===4985 && b[128]===0;
        let c=new Array(204).fill(2), d=new Array(204).fill(0);
        c[87]={valueOf(){calls++; throw 91}};
        r=update(c,d,204);
        ok && r[0]===87 && r[1]===c[87] && r[2]===174 && r[3]===91 &&
            calls===2 && d[86]===174 && d[87]===0 && c[86]===3 && c[88]===2
        "#,
    );
}

#[test]
fn numeric_branches_keep_nan_signed_zero_and_untaken_reads() {
    check(
        r#"
        function run(a,b,n){
            var s=0,v=0;
            for(var i=0;i<n;i++){
                v=(i-78)/(i-78);
                if(v)s+=a[i]; else s+=20;
                if(i===107)v=-0; else if(i>115)v=2;
                b[i]=v;
            }
            return s;
        }
        let a=new Array(256).fill(1),b=new Array(256).fill(0);
        let proto=Object.create(Array.prototype), hits=0;
        Object.defineProperty(proto,78,{get(){throw 43}});
        Object.defineProperty(proto,133,{get(){hits++;return 6}});
        delete a[78];
        delete a[133];
        Object.setPrototypeOf(a,proto);
        run(a,b,256)===280 && hits===1 && 1/b[107]===-Infinity &&
            b[115]===1 && b[116]===2 && Number.isNaN(b[78])
        "#,
    );
}

#[test]
fn strided_reads_and_running_values_keep_program_order() {
    check(
        r#"
        function sweep(a,b,n,start,read,other,scale){
            var s=0.25, t=-0;
            for (var i=0;i<n;i++) {
                var value=a[++read];
                s=(b[i]+scale*(s+value+a[++other]))*0.75;
                t=s-t;
                a[start++]=s;
            }
            return [s,t,start,read,other];
        }
        function backward(a,n,start,read){
            var s=1;
            for(var i=n;i>0;i--){
                s=(a[read--]-s)*0.5;
                a[start--]=s;
            }
            return s;
        }
        let n=261, ok=true;
        for(let delta of [-77,-32,-31,-1,0,1,31,32,77]){
            let a=Array.from({length:640},(_,i)=>i*0.2-42), expected=a.slice();
            let b=Array.from({length:n},(_,i)=>i+0.1);
            let r=sweep(a,b,n,100,99+delta,369,-0.25);
            let s=0.25,t=-0;
            for(let i=0;i<n;i++){
                s=(b[i]-0.25*(s+expected[i+100+delta]+expected[i+370]))*0.75;
                t=s-t;
                expected[i+100]=s;
            }
            if(!Object.is(s,r[0])||!Object.is(t,r[1])||r[2]!==361||r[3]!==360+delta||
                r[4]!==630||!a.every((v,i)=>Object.is(v,expected[i])))ok=false;
            let reverse=backward(a,n,440,440+delta);
            let d=1;
            for(let j=0;j<n;j++){
                d=(expected[440+delta-j]-d)*0.5;
                expected[440-j]=d;
            }
            if(!Object.is(d,reverse)||!a.every((v,i)=>Object.is(v,expected[i])))ok=false;
        }
        ok
    "#,
    );
}

#[test]
fn a_failed_strip_replays_only_uncommitted_iterations() {
    check(
        r#"
        function run(a,b,n) {
            var i=0,s=0;
            try {
                for(;i<n;i++){
                    s=(s+b[i])*0.5;
                    a[i]=s;
                }
            } catch(e) {return [i,s,e]}
        }
        let a=new Array(320).fill(-1),b=new Array(320).fill(2),hits=0;
        let proto=Object.create(Array.prototype);
        Object.defineProperty(proto,164,{get(){hits++;throw 17}});
        delete b[164];
        Object.setPrototypeOf(b,proto);
        let r=run(a,b,320);
        r[0]===164 && r[1]===2 && r[2]===17 && hits===1 &&
            a[0]===1 && a[1]===1.5 && a[163]===2 && a[164]===-1 && a[165]===-1
    "#,
    );
}
