#![cfg(feature = "jit")]
use js_engine::{Engine, EngineConfig, ExecutionMode};

fn engine(threshold: u64, steps: u64) -> Engine {
    Engine::new(EngineConfig {
        mode: ExecutionMode::Jit,
        jit_threshold: threshold,
        max_steps: steps,
        ..Default::default()
    })
}

#[test]
fn single_hot_invocation_and_short_loop() {
    let mut e = engine(16, 10_000_000);
    let v=e.run("function sum(n){let s=0;for(let i=0;i<n;i++)s+=i;return s}sum(10)===45&&sum(400000)===79999800000").unwrap();
    assert_eq!(format!("{:?}", v.value), "Boolean(true)");
    let stats = e.jit_stats();
    let f = stats.iter().find(|f| f.name == "sum").unwrap();
    assert_eq!(
        (
            f.calls,
            f.interpreted_calls,
            f.native_entries,
            f.osr_entries,
            f.compilation_attempts
        ),
        (2, 1, 1, 1, 1)
    );
    assert!(f.optimizations.loop_iterations > 390_000);
}

#[test]
fn transfer_preserves_cells_and_handlers() {
    let mut e = engine(16, 10_000_000);
    let v = e
        .run(
            r#"let hits=0;function hot(){
      hits++;let s=0;let read=()=>s;try{let i=0;do {s++;if(i===7000)throw 42;}while(++i<8000)}
      catch(x){return x+read()}finally{hits++}}
      hot()===7043&&hits===2"#,
        )
        .unwrap();
    assert_eq!(format!("{:?}", v.value), "Boolean(true)");
    assert_eq!(
        e.jit_stats()
            .iter()
            .find(|f| f.name == "hot")
            .unwrap()
            .osr_entries,
        1
    );
}

#[test]
fn numeric_exit_preserves_effects_and_allows_next_invocation() {
    let mut e = engine(16, 10_000_000);
    let v = e
        .run(
            r#"let calls=0,entered=0;
      function total(x){entered++;let s=0;for(let i=0;i<7000;i++)s+=x;return s}
      const obj={valueOf(){calls++;return 1}};
      total(obj)===7000&&total(2)===14000&&calls===7000&&entered===2"#,
        )
        .unwrap();
    assert_eq!(format!("{:?}", v.value), "Boolean(true)");
    let stats = e.jit_stats();
    let f = stats.iter().find(|f| f.name == "total").unwrap();
    assert_eq!((f.calls, f.osr_entries, f.deoptimizations), (2, 1, 1));
    assert!(f.optimizations.loop_iterations > 6000);
}

#[test]
fn instruction_boundary_across_osr_and_numeric_exit() {
    let src = "function hot(x){let n=0n;for(let i=0;i<5000;i++)n+=x;return n}hot(1n)===5000n";
    for steps in [26620, 26630, 26640, 26999, 30120, 65010, 70000, 100000] {
        let run = |threshold| {
            let mut e = engine(threshold, steps);
            match e.run(src) {
                Ok(r) => format!("{:?}", r.value),
                Err(e) => e.to_string(),
            }
        };
        assert_eq!(run(16), run(u64::MAX), "{steps}");
    }
}

#[test]
fn hoist_only_invariant_numbers() {
    let mut e = engine(1, 1000000);
    let v = e
        .run(
            r#"function product(n,a,b){let s=0;for(let i=0;i<n;i++)s+=a*b;return s}
        function index(n,a){let s=0;for(let i=0;i<n;i++)s+=a*i;return s}
        function down(n,a){let s=0;for(let i=n;i>=1;i--)s-=a/2;return s}
        let hits=0;
        product(12,2,3)===72 && index(5,2)===20 && down(5,3)===-7.5 &&
        product(13,{valueOf(){hits++;return 2}},3)===78 && hits===13"#,
        )
        .unwrap();
    assert_eq!(format!("{:?}", v.value), "Boolean(true)");
    for f in e.jit_stats() {
        match f.name.as_str() {
            "product" => assert_eq!(f.optimizations.loop_iterations, 10),
            "down" => assert_eq!(f.optimizations.loop_iterations, 3),
            "index" => assert_eq!(f.optimizations.loop_iterations, 0),
            _ => {}
        }
    }
}

#[test]
fn shapes_accessors_and_scalar_replacement() {
    let mut e = engine(1, 1000000);
    let r = e
        .run(
            r#"
        function add(a,b){let s=0;for(let i=0;i<20;i++){let o=i&1?a:b;s+=o.x}return s}
        function project(x){return ({p:x}).p===[x][0]}
        function escape(x){return {p:x}}
        let a={x:1},b={y:3,x:2}, hits=0;
        let n=add(a,b);
        Object.defineProperty(a,'x',{get(){hits++;return 2}});
        n===30&&add(a,b)===40&&hits===10&&project(b)&&escape(a)!==escape(a)"#,
        )
        .unwrap();
    assert_eq!(format!("{:?}", r.value), "Boolean(true)");
    let stats = e.jit_stats();
    let opt = |n: &str| stats.iter().find(|f| f.name == n).unwrap().optimizations;
    assert_eq!(opt("add").field_adds, 28);
    assert_eq!(opt("project").elided_allocations, 2);
    assert_eq!(opt("escape").elided_allocations, 0);
}

#[test]
fn repeated_script_shares_code_but_has_distinct_template_identity() {
    let mut e = engine(1, 100000);
    let src = "function tag(t){return t}var previous=current;var current=tag`t`;previous!==current";
    for _ in 0..3 {
        assert_eq!(format!("{:?}", e.run(src).unwrap().value), "Boolean(true)");
    }
    let stats = e.jit_stats();
    let entries: Vec<_> = stats.iter().filter(|s| s.function_index == 0).collect();
    assert_eq!(entries.len(), 3);
    assert_ne!(entries[0].code_id, entries[1].code_id);
    assert_eq!(entries[1].shared_code_hits, 1);
    assert_eq!(entries[2].compilation_attempts, 0);
    assert_eq!(format!("{:?}", e.run("40+2").unwrap().value), "Integer(42)");
    assert_eq!(e.jit_stats().last().unwrap().shared_code_hits, 0);
}

#[test]
fn symbol_conversion_and_descriptors() {
    for mode in [ExecutionMode::Interpret, ExecutionMode::Jit] {
        let mut e = Engine::new(EngineConfig {
            mode,
            jit_threshold: 1,
            ..Default::default()
        });
        let r = e
            .run(
                r#"let hits=0,threw=false;
          let s=Symbol({toString(){hits++;return "tag"}});
          try { Symbol(s) } catch(err) {threw=err instanceof TypeError}
          const d=Object.getOwnPropertyDescriptor(Symbol,'iterator');
          threw && hits===1 && s.description==="tag" && Symbol(undefined).description===undefined &&
          Symbol("").description==="" && !d.enumerable && !d.writable &&
          !d.configurable && d.value===Symbol.iterator"#,
            )
            .unwrap();
        assert_eq!(format!("{:?}", r.value), "Boolean(true)");
    }
}
