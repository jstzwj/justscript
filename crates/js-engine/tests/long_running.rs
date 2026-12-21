//! Cross-execution ownership, cache retirement and frame recycling.
use js_engine::{Engine, EngineConfig, ExecutionMode, MemoryModuleLoader};
use js_runtime::value::ValueData;

fn engines() -> impl Iterator<Item = Engine> {
    [
        ExecutionMode::Interpret,
        #[cfg(feature = "jit")]
        ExecutionMode::Jit,
    ]
    .into_iter()
    .map(|mode| {
        Engine::new(EngineConfig {
            mode,
            jit_threshold: 1,
            ..EngineConfig::default()
        })
    })
}

fn check(engine: &mut Engine, source: &str) {
    let result = engine.run(source).unwrap();
    assert!(
        matches!(result.value.data(), ValueData::Boolean(true)),
        "{source}"
    );
}

#[test]
fn short_runs_bound_code_and_release_executables() {
    for mut engine in engines() {
        for i in 0..800 {
            check(&mut engine, &format!("40+2===42 // {i}"));
        }
        let stats = engine.memory_stats();
        assert!(
            stats.code_modules <= 256 && stats.retired_modules >= 768,
            "{stats:?}"
        );
        assert!(stats.jit_functions <= stats.code_modules);
        let stats = engine.collect_garbage();
        assert_eq!(stats.code_modules, 0);
        assert_eq!(stats.jit_functions, 0);
        assert_eq!(stats.retired_modules, 800);
    }
}

#[test]
fn compacting_jit_slots_preserves_captured_cells_and_generator_code() {
    for mut engine in engines() {
        engine.run("40 + 2").unwrap();
        engine
            .run("globalThis.next=(()=>{let x=40;return ()=>++x})();next()")
            .unwrap();
        engine
            .run("globalThis.it=(function*(){yield 1;yield 42})();it.next()")
            .unwrap();
        engine
            .run("globalThis.site=()=>((x)=>x)`hello`;globalThis.old=site()")
            .unwrap();
        engine.run("globalThis.e=eval('()=>42')").unwrap();
        for _ in 0..3 {
            engine.collect_garbage();
        }
        check(
            &mut engine,
            "next()===42 && it.next().value===42 && old===site() && e()===42",
        );
        assert_eq!(engine.memory_stats().template_sites, 1);
        #[cfg(feature = "jit")]
        if engine.config().mode == ExecutionMode::Jit {
            let stats = engine.jit_stats();
            assert!(stats
                .iter()
                .any(|f| f.native_entries >= 2 && f.compilation_attempts == 1));
        }
    }
}

#[test]
fn idle_realms_and_escaped_module_metadata_survive_collection() {
    let mut other = Engine::default_interpreter();
    for mut engine in engines() {
        let mut loader = MemoryModuleLoader::new();
        loader.insert(
            "saved.mjs",
            "const x={n:42};globalThis.read=()=>[x.n,import.meta];globalThis.meta=import.meta",
        );
        loader.insert("unused.mjs", "import.meta");
        engine.run_module("saved.mjs", &loader).unwrap();
        engine.run_module("unused.mjs", &loader).unwrap();
        assert_eq!(engine.memory_stats().import_meta_objects, 2);
        for _ in 0..4 {
            other.collect_garbage();
        }
        let stats = engine.collect_garbage();
        assert_eq!(stats.import_meta_objects, 1);
        check(&mut engine, "read()[0]===42&&read()[1]===meta");
    }
}

#[test]
fn recycled_storage_does_not_leak_arguments_or_tdz_after_unwind() {
    for mut engine in engines() {
        engine.install_test262_harness();
        check(
            &mut engine,
            r#"
          function f(x,y){
            if(x===1) throw y;
            if(x===2) return z;
            let z=40;
            return [y,arguments.length,z];
          }
          let ok=true;
          for(let i=0;i<100;i++){
            try{f(1,42)}catch(e){ok=ok&&e===42}
            try{f(2);ok=false}catch(e){ok=ok&&e instanceof ReferenceError}
            let r=f(3);ok=ok&&r[0]===undefined&&r[1]===1&&r[2]===40;
          }
          function re(){return /hello/g}
          re().test('hello');$262.gc();
          ok&&re().test('hello')
        "#,
        );
    }
}

#[test]
fn host_roots_live_until_the_last_handle_is_dropped() {
    use js_engine::RootedValue;
    for mut engine in engines() {
        let a = RootedValue::new(engine.run("(()=>40)").unwrap().value);
        let b = RootedValue::new(engine.run("(()=>2)").unwrap().value);
        let saved = b.clone();
        drop(a);
        drop(b);
        engine.collect_garbage();
        let function = saved.value().as_function().unwrap();
        assert!(!function.code.is_null());
        drop(function);
        assert!(engine.memory_stats().code_modules >= 1);
        drop(saved);
    }
}

#[test]
fn failed_compiles_do_not_keep_source_snapshots() {
    let engine = Engine::default_interpreter();
    let first = engine.compile("1").unwrap();
    let old = std::sync::Arc::downgrade(&first.source);
    let id = first.source.id;
    drop(first);
    assert!(old.upgrade().is_none());
    let error = engine.compile("function (").err().expect("syntax error");
    let old_error = std::sync::Arc::downgrade(&error.source);
    drop(error);
    assert!(old_error.upgrade().is_none());
    assert_ne!(id, engine.compile("2").unwrap().source.id);
}
