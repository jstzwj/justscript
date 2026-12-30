//! Guarded numeric recursion must keep normal activation and fault semantics.
use js_engine::{Engine, EngineConfig, EngineError, ExecutionMode};
use js_runtime::value::ValueData;

fn modes() -> impl Iterator<Item = ExecutionMode> {
    [ExecutionMode::Interpret, ExecutionMode::Jit]
        .into_iter()
        .filter(|m| *m != ExecutionMode::Jit || cfg!(feature = "jit"))
}

#[test]
fn arithmetic_order_strides_and_boundary_values() {
    for mode in modes() {
        let mut engine = Engine::new(EngineConfig {
            mode,
            jit_threshold: 1,
            ..Default::default()
        });
        let result = engine
            .run(
                r#"
            function down(n){return n<=1?1:n*down(n-1)}
            function up(n){if(n>=100)return 0;return n+up(n+3)}
            function split(n){return n<1?n:split(n-2)-split(n-3)}
            function ratio(n){return n>15?1:n/ratio(n+1)}
            function reverse(n){if(n>1)return reverse(n-1)+reverse(n-3);return n}
            function expected(f,x){return f(x)}
            function reference(n){
                if(n<1)return n;
                return expected(reference,n-2)-expected(reference,n-3)
            }
            let x=0,r=1;
            for(let i=10;i<100;i+=3)x+=i;
            for(let i=15;i>=3;i--)r=i/r;
            let v=[-1,0,1];
            for(let i=2;i<=22;i++)v[i+1]=v[i]+v[i-2];
            down(12)===479001600 && up(10)===x && split(22)===reference(22) &&
            ratio(3)===r && reverse(22)===v[23]
        "#,
            )
            .unwrap();
        assert!(
            matches!(result.value.data(), ValueData::Boolean(true)),
            "{mode:?}: {:?}",
            result.value
        );
        #[cfg(feature = "jit")]
        if mode == ExecutionMode::Jit {
            let stats = engine.jit_stats();
            for name in ["down", "up", "split", "ratio", "reverse"] {
                let f = stats.iter().find(|s| s.name == name).unwrap();
                assert!(f.optimizations.inlined_calls > 0, "{f:?}");
                assert_eq!(f.native_entries + f.optimizations.inlined_calls, f.calls);
            }
        }
    }
}

#[test]
fn live_globals_wrappers_and_abrupt_completion_are_observable() {
    for mode in modes() {
        let mut engine = Engine::new(EngineConfig {
            mode,
            jit_threshold: 1,
            ..Default::default()
        });
        let result = engine
            .run(
                r#"
            function tree(n){if(n<=1)return n;return tree(n-1)+tree(n-2)}
            let original=tree,ok=tree(16)===987;
            tree=new Proxy(original,{apply(t,r,args){hits++;return args[0]+1}});
            let hits=0;
            ok=ok && original(19)===37 && hits===2;
            tree=original.bind(null,1);
            ok=ok && original(22)===2;
            tree=original;
            let x=0;
            function side(n){x++;if(n<1)return 1;return side(n-1)+side(n-1)}
            function fail(n){if(n<1)throw 42;return 1+fail(n-1)}
            let caught=false;
            try{fail(24)}catch(e){caught=e===42}
            ok && caught && side(10)===1024 && x===2047 && tree(17)===1597
        "#,
            )
            .unwrap();
        assert!(
            matches!(result.value.data(), ValueData::Boolean(true)),
            "{mode:?}: {:?}",
            result.value
        );
    }
}

#[test]
fn deep_or_nonprogressing_recursive_calls_retain_the_vm_limit() {
    for mode in modes() {
        let mut engine = Engine::new(EngineConfig {
            mode,
            jit_threshold: 1,
            max_steps: 200_000,
            ..Default::default()
        });
        for source in [
            "function f(n){return n<1?0:f(n-1)+1}f(2020)",
            "function f(n){return n<1?0:f(n+1)+1}f(10)",
        ] {
            let error = engine.run(source).unwrap_err();
            assert!(matches!(error, EngineError::Fault(_)), "{mode:?} {error:?}");
        }
        let result = engine
            .run("function f(n){return n<1?0:f(n-1)+1}f(80)")
            .unwrap();
        assert!(matches!(result.value.data(), ValueData::Integer(80)));
    }
}
