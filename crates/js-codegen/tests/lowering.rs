#![cfg(feature = "ir")]

use cranelift_codegen::{verify_function, Context};
use js_bytecode::{compile_program_with_source, BytecodeModule, Instruction, Opcode};
use js_codegen::isa::{host_target, host_triple, named_target, TargetError};
use js_codegen::{lower_function, LowerError};
use js_syntax::SourceFile;
use std::sync::Arc;

fn compile(text: &str) -> BytecodeModule {
    let ast = js_parser::parse_script(text).unwrap();
    compile_program_with_source(&ast, Arc::new(SourceFile::new("sample.js", text))).unwrap()
}

#[test]
fn host_and_explicit_targets_are_real_isas() {
    let host = host_target().unwrap();
    let explicit = named_target(&host_triple()).unwrap();
    assert_eq!(host.triple(), explicit.triple());
    assert_eq!(
        host.pointer_type().bytes() as usize,
        std::mem::size_of::<usize>()
    );
    for bad in [
        "",
        "garbage",
        "x86_64",
        "x86_64-unknown",
        "bad-target-triple",
    ] {
        assert!(matches!(
            named_target(bad),
            Err(TargetError::InvalidTriple(_))
        ));
    }
    assert!(matches!(
        named_target("wasm32-unknown-wasi"),
        Err(TargetError::Unavailable { .. })
    ));
}

#[test]
fn verified_clif_for_real_compiler_output() {
    let target = host_target().unwrap();
    let cases: &[(&str, usize, &[&str])] = &[
        ("var o={x:1};o.x+=2;o.x", 0, &["call_indirect", "brif"]),
        ("var a=[1,2];a[0]=a[1];a[0]", 0, &["call_indirect", "brif"]),
        ("40.25 + 1.75", 0, &["f64const", "fadd", "call_indirect"]),
        ("function add(a,b){return a+b}", 1, &["fadd"]),
        (
            "function branch(n){if(n<2)return 5;else return n*3}",
            1,
            &["fcmp lt", "fmul", "brif"],
        ),
        (
            "function sum(n){let s=0;for(let i=0;i<n;i++)s+=i;return s}",
            1,
            &["fcmp lt", "fadd", "jump"],
        ),
        ("let n=0; while(n<4) n++; n", 0, &["fcmp lt", "fadd"]),
        ("var n=4; while(n>0) n--; n", 0, &["fcmp gt", "fsub"]),
        (
            "function calc(a,b){return -(a-b)/b}",
            1,
            &["fneg", "fsub", "fdiv"],
        ),
        ("function choose(a,b){return (a ?? b) || 1}", 1, &["brif"]),
    ];
    for &(text, index, patterns) in cases {
        let module = compile(text);
        let result = lower_function(&module, index, target.as_ref()).unwrap();
        assert_eq!(result.index, index);
        verify_function(&result.ir, target.as_ref()).unwrap();
        // The printer omits the type suffix for locally defined operands.
        let ir = result
            .ir
            .display()
            .to_string()
            .replace("fcmp.f64 ", "fcmp ");
        for pattern in patterns {
            assert!(ir.contains(pattern), "missing {pattern} in {text}");
        }
        assert!(ir.contains("return "));
        // The backend must also be able to legalize and encode this IR.
        let mut context = Context::for_function(result.ir);
        context
            .compile(target.as_ref(), &mut Default::default())
            .unwrap();
    }
}

#[test]
fn control_flow_handles_pc_zero_and_the_implicit_exit() {
    let target = host_target().unwrap();
    for code in [
        vec![],
        vec![Instruction::a(Opcode::Jump, 1)],
        vec![Instruction::a(Opcode::Jump, 0)],
        vec![
            Instruction::a(Opcode::LdaTrue, 0),
            Instruction::ab(Opcode::JumpIfTrue, 2, 0),
        ],
    ] {
        let mut module = compile("1");
        module.main.source_map = vec![module.main.span; code.len()];
        module.main.code = code;
        lower_function(&module, 0, target.as_ref()).unwrap();
    }
}

#[test]
fn verifier_checks_all_functions_before_lowering() {
    let target = host_target().unwrap();
    for bad in [
        Instruction::a(Opcode::Jump, u16::MAX),
        Instruction::a(Opcode::LdaTrue, u16::MAX),
        Instruction::a(Opcode::Return, 0), // undefined on entry
    ] {
        let mut module = compile("function f(a){return a}");
        module.functions[0].code[0] = bad;
        let err = lower_function(&module, 0, target.as_ref()).unwrap_err();
        let LowerError::InvalidBytecode { site, errors } = err else {
            panic!("{err}")
        };
        assert_eq!((site.index, site.pc), (1, Some(0)));
        assert_eq!(site.function, "f");
        assert!(!errors.is_empty());
    }
}

#[test]
fn regexp_opcode_retains_function_pc_and_source() {
    let target = host_target().unwrap();
    let module = compile("function read(obj) {\n  return /x/.test(obj);\n}");
    let body = lower_function(&module, 1, target.as_ref()).unwrap();
    assert_eq!(body.name, "read");
    let func = &module.functions[0];
    let pc = func
        .code
        .iter()
        .position(|i| i.op == Opcode::NewRegex)
        .unwrap();
    let loc = module
        .source
        .as_ref()
        .unwrap()
        .loc(func.source_map[pc].start);
    assert_eq!((loc.line, loc.column), (2, 10));
    assert!(matches!(
        lower_function(&module, 2, target.as_ref()),
        Err(LowerError::MissingFunction(2))
    ));
}

#[cfg(feature = "jit")]
#[test]
fn jit_lowers_selected_function() {
    let module = compile("function add(a,b){return a+b}");
    let add = js_codegen::JitCompiler::for_host()
        .lower(&module, 1)
        .unwrap();
    assert_eq!((add.name.as_str(), add.param_count), ("add", 2));
    assert!(add.ir.display().to_string().contains("fadd"));
}

#[cfg(feature = "aot")]
#[test]
fn aot_lowers_selected_function_and_propagates_bad_targets() {
    use js_codegen::{AotCompiler, AotError};
    let module = compile("function add(a,b){return a+b}");
    let add = AotCompiler::new(host_triple()).lower(&module, 1).unwrap();
    assert!(add.ir.display().to_string().contains("fadd"));
    assert!(matches!(
        AotCompiler::new("x86_64").lower(&module, 1),
        Err(AotError::Target(TargetError::InvalidTriple(_)))
    ));
}

#[cfg(feature = "jit")]
#[test]
fn jit_artifacts_own_only_the_selected_verified_entry() {
    use js_codegen::{JitCompiler, JitError};
    let jit = JitCompiler::for_host();
    let mut module = compile("function add(a,b){return a+b} add(40,2)");
    let caller = jit.compile(&module).unwrap();
    assert!(caller.entry(0).is_ok());
    assert!(caller.entry(1).is_err());
    let add = jit.compile_function(&module, 1).unwrap();
    assert!(add.entry(1).is_ok());
    assert!(add.entry(0).is_err());
    module.main.code[0] = Instruction::a(Opcode::Jump, u16::MAX);
    assert!(
        matches!(jit.compile_function(&module, 1), Err(JitError::Lowering(e))
        if matches!(*e, LowerError::InvalidBytecode { .. }))
    );
    let main = jit.compile(&compile("40+2")).unwrap();
    assert!(main.entry(0).is_ok());
    assert!(main.entry(1).is_err());
}

#[test]
fn large_literal_tables_do_not_emit_a_block_per_bytecode() {
    let text = format!("var a=[{}];a.length", "{name:'x',rating:2},".repeat(2048));
    let module = compile(&text);
    let isa = host_target().unwrap();
    let f = lower_function(&module, 0, isa.as_ref()).unwrap();
    assert!(module.main.code.len() > 10_000);
    let blocks = f.ir.layout.blocks().count();
    assert!(blocks < 2_000, "unexpected IR growth: {blocks} blocks");
}

#[test]
fn direct_constant_operands_need_no_numeric_probe() {
    let target = host_target().unwrap();
    let module = compile("function f(){return 40+2}");
    let lowered = lower_function(&module, 1, target.as_ref()).unwrap();
    let ir = lowered.ir.display().to_string();
    assert!(ir.contains("fadd"), "{ir}");
    assert!(!ir.contains("call_indirect"), "{ir}");
}

#[cfg(feature = "jit")]
#[test]
fn jit_region_has_a_call_free_back_edge_and_preserves_the_slow_path() {
    use cranelift_codegen::ir::Opcode as Ir;
    let compiler = js_codegen::JitCompiler::for_host();
    for (source,index) in [
        ("function f(a,n){let s=0;for(let i=0;i<n;i++)s+=a[i&7];return s}",1),
        ("function add(a,b){return a+b}function f(n){let s=0;for(let i=0;i<n;i++)s=add(s,i);return s}",2),
        ("function f(o,n){let s=0;for(let i=0;i<n;i++)s+=o.get();return s}",1),
        ("function f(o,n){for(let i=0;i<n;i++)o.x=o.x+1;return o.x}",1),
    ]{
        let m=compile(source);
        let f=compiler.lower(&m,index).unwrap().ir;
        let mut loops=0;
        let mut slow=false;
        for block in f.layout.blocks(){
            let end=f.layout.last_inst(block).unwrap();
            let back=f.dfg.insts[end].branch_destination(&f.dfg.jump_tables).iter()
                .any(|dest|dest.block(&f.dfg.value_lists)==block);
            let ops=f.layout.block_insts(block).map(|i|f.dfg.insts[i].opcode()).collect::<Vec<_>>();
            if back {
                loops+=1;
                assert!(ops.contains(&Ir::Fadd),"{source}");
                assert!(!ops.iter().any(|op|op.is_call()),"{source}");
            } else {
                slow|=ops.contains(&Ir::CallIndirect);
            }
        }
        assert_eq!(loops,1,"{source}");
        assert!(slow);
    }
}

#[cfg(feature = "jit")]
#[test]
fn shared_verification_requires_the_exact_immutable_allocation() {
    use js_codegen::jit::Verification;
    use js_codegen::{JitCompiler, JitError};
    use std::rc::Rc;
    let jit = JitCompiler::for_host();
    let mut verified = Verification::default();
    let original = Rc::new(compile("function f(){return 1} f()"));
    jit.compile_shared(&original, 0, &mut verified).unwrap();
    jit.compile_shared(&original, 1, &mut verified).unwrap();
    assert_eq!(Rc::strong_count(&original), 1);
    let mut invalid = Rc::try_unwrap(original).unwrap();
    invalid.main.code[0] = Instruction::a(Opcode::Jump, u16::MAX);
    assert!(
        matches!(jit.compile_shared(&Rc::new(invalid),1,&mut verified),
        Err(JitError::Lowering(e)) if matches!(*e,LowerError::InvalidBytecode{..}))
    );
}
