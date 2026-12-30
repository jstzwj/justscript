#![cfg(feature = "aot")]

use cranelift_object::object::{self, Object, ObjectSection, ObjectSymbol};
use js_bytecode::{compile_program_with_source, BytecodeModule, Instruction, Opcode};
use js_codegen::aot::{decode_script, ENTRY_SYMBOL, RUNTIME_SYMBOL};
use js_codegen::{isa, AotCompiler, AotError, LowerError};
use js_syntax::SourceFile;
use std::sync::Arc;

fn compile(text: &str) -> BytecodeModule {
    let ast = js_parser::parse_script(text).unwrap();
    compile_program_with_source(&ast, Arc::new(SourceFile::new("input.js", text))).unwrap()
}

fn emit(text: &str) -> Vec<u8> {
    let obj = AotCompiler::new(isa::host_triple())
        .compile(&compile(text))
        .unwrap();
    assert_eq!(obj.triple, isa::host_triple());
    obj.finish().unwrap()
}

#[test]
fn object_has_host_architecture_export_runtime_and_relocations() {
    let bytes = emit("function add(a,b){return a+b} add(40,2)");
    let object = object::File::parse(bytes.as_slice()).unwrap();
    assert_eq!(object.kind(), object::ObjectKind::Relocatable);
    #[cfg(target_arch = "x86_64")]
    assert_eq!(object.architecture(), object::Architecture::X86_64);
    #[cfg(target_arch = "aarch64")]
    assert_eq!(object.architecture(), object::Architecture::Aarch64);
    #[cfg(target_os = "linux")]
    assert_eq!(object.format(), object::BinaryFormat::Elf);
    let symbol = |name: &str| {
        object
            .symbols()
            .find(|s| s.name().is_ok_and(|n| n.trim_start_matches('_') == name))
            .unwrap()
    };
    let entry = symbol(ENTRY_SYMBOL);
    assert!(entry.is_global() && entry.is_definition());
    assert_eq!(entry.kind(), object::SymbolKind::Text);
    let runtime = symbol(RUNTIME_SYMBOL);
    assert!(runtime.is_undefined());
    let text = object
        .section_by_index(entry.section_index().unwrap())
        .unwrap();
    assert!(text
        .relocations()
        .any(|(_, r)| r.target() == object::RelocationTarget::Symbol(runtime.index())));
    assert!(symbol("justscript_body").is_local());
    assert!(symbol("justscript_body_1").is_local());
    let table = symbol("justscript_entries");
    let entries = object
        .section_by_index(table.section_index().unwrap())
        .unwrap();
    assert_eq!(entries.relocations().count(), 2);
    #[cfg(target_os = "linux")]
    assert_eq!(table.size(), 16);
}

#[cfg(target_os = "linux")]
fn script_image(bytes: &[u8]) -> &[u8] {
    let object = object::File::parse(bytes).unwrap();
    let image = object.symbol_by_name("justscript_script").unwrap();
    object
        .section_by_index(image.section_index().unwrap())
        .unwrap()
        .data_range(image.address(), image.size())
        .unwrap()
        .unwrap()
}

#[cfg(target_os = "linux")]
#[test]
fn data_restores_constant_indices_bindings_and_source_without_recompiling() {
    let text =
        r#"let s = "\uD800"; var n=42n; function add(a,b){return a+b} {let x=1.5; add(x,2)}"#;
    let original = compile(text);
    let bytes = emit(text);
    let bytes = script_image(&bytes);
    let restored = decode_script(bytes).unwrap();
    assert_eq!(restored.main.code, original.main.code);
    assert_eq!(
        restored.global_declarations.functions,
        original.global_declarations.functions
    );
    let f = &restored.functions[0];
    assert_eq!(f.code, original.functions[0].code);
    assert_eq!(f.source_map, original.functions[0].source_map);
    assert_eq!(f.locals.param_names, ["a", "b"]);
    assert_eq!(f.locals.get("b"), Some(1));
    assert_eq!(f.function_length, 2);
    assert_eq!(restored.main.source_map, original.main.source_map);
    assert_eq!(restored.main.locals.kinds(), original.main.locals.kinds());
    assert_eq!(
        restored.global_declarations.var_names,
        original.global_declarations.var_names
    );
    assert_eq!(
        restored.global_declarations.lexical,
        original.global_declarations.lexical
    );
    assert_eq!(&*restored.source.unwrap().src, text);
    use js_runtime::value::ValueData::*;
    for (a, b) in original
        .constants
        .items()
        .iter()
        .zip(restored.constants.items())
    {
        match (a.data(), b.data()) {
            (String(a), String(b)) => assert_eq!(a.code_units(), b.code_units()),
            (BigInt(a), BigInt(b)) => assert_eq!(*a.borrow(), *b.borrow()),
            (Number(a), Number(b)) => assert_eq!(a.to_bits(), b.to_bits()),
            (Integer(a), Integer(b)) => assert_eq!(a, b),
            _ => panic!("literal mismatch"),
        }
    }
    assert!(decode_script(&bytes[..bytes.len() - 1]).is_err());
    let mut incompatible: serde_json::Value = serde_json::from_slice(bytes).unwrap();
    incompatible["declarations"][0][1] = 10.into();
    assert!(decode_script(&serde_json::to_vec(&incompatible).unwrap()).is_err());
    incompatible["declarations"][0][1] = 1.into();
    incompatible["version"] = 0.into();
    assert!(decode_script(&serde_json::to_vec(&incompatible).unwrap()).is_err());
}

#[test]
fn rejects_invalid_targets_bytecode_and_suspension_sites() {
    let compiler = AotCompiler::new(isa::host_triple());
    let mut script = compile("40+2");
    for triple in [
        "x86_64",
        "x86_64-unknown-linux-gnux32",
        "aarch64-pc-windows-msvc",
    ] {
        assert!(matches!(
            AotCompiler::new(triple).compile(&script),
            Err(AotError::Target(_))
        ));
    }
    script.main.code[0] = Instruction::a(Opcode::Jump, u16::MAX);
    assert!(
        matches!(compiler.compile(&script), Err(AotError::Lowering(e))
        if matches!(*e, LowerError::InvalidBytecode{..}))
    );
    assert!(compiler.compile(&compile("var a = /abc/;")).is_ok());
    let mut script = compile("function* iter(){yield 42}");
    script.functions[0].is_generator = false;
    assert!(matches!(
        compiler.compile(&script),
        Err(AotError::Lowering(e)) if matches!(*e, LowerError::InvalidBytecode { .. })
    ));
}

#[cfg(target_os = "linux")]
#[test]
fn resumable_image_checks_function_kind_and_body_entry() {
    let bytes = emit("async function* g(a=1){yield await a; return 42}");
    let data = script_image(&bytes);
    let module = decode_script(data).unwrap();
    let func = &module.functions[0];
    assert!(func.is_async && func.is_generator && func.prologue_end > 0);
    let original: serde_json::Value = serde_json::from_slice(data).unwrap();
    for (field, bad) in [
        ("generator", false.into()),
        ("asynchronous", false.into()),
        ("prologue_end", u32::MAX.into()),
        ("prologue_end", (func.code.len() - 1).into()),
    ] {
        let mut invalid = original.clone();
        invalid["functions"][0][field] = bad;
        assert!(
            decode_script(&serde_json::to_vec(&invalid).unwrap()).is_err(),
            "{field}"
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn image_preserves_capture_chains_and_verifies_unwind_tables() {
    let bytes = emit("function f(x){return ()=>()=>x} while(true){try{break}catch(e){throw e}finally{1}} f(42)()()");
    let data = script_image(&bytes);
    let decoded = decode_script(data).unwrap();
    for (index, local) in [(1, true), (2, false)] {
        let f = &decoded.functions[index];
        let slot = f.upvalue_names.iter().position(|name| name == "x").unwrap();
        assert_eq!(f.upvalues[slot].is_local, local);
    }
    assert_eq!(decoded.main.abrupt_jumps[0].handler_count, 1);
    assert!(decoded.main.handlers[0].catch_pc.is_some());
    assert!(decoded.main.handlers[0].finally_pc.is_some());

    let original: serde_json::Value = serde_json::from_slice(data).unwrap();
    for field in [
        "/functions/1/captures/0/index",
        "/functions/2/captures/0/index",
        "/main/handlers/0/catch_pc",
        "/main/handlers/0/catch_reg",
        "/main/handlers/0/finally_pc",
        "/main/abrupt_jumps/0/target_pc",
    ] {
        let mut image = original.clone();
        *image.pointer_mut(field).unwrap() = u16::MAX.into();
        assert!(
            matches!(decode_script(&serde_json::to_vec(&image).unwrap()),
            Err(AotError::Codegen(msg)) if msg.contains("invalid AOT bytecode")),
            "{field}"
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn class_images_validate_constructor_flags_private_names_and_capture_owners() {
    let bytes =
        emit("function make(x){return class C{#read(){return x} read(){return this.#read()}}}");
    let data = script_image(&bytes);
    let module = decode_script(data).unwrap();
    let ctor = module
        .functions
        .iter()
        .position(|f| f.is_class_constructor)
        .unwrap();
    let template = module
        .functions
        .iter()
        .flat_map(|f| &f.code)
        .find(|i| i.op == Opcode::DefinePrivateMethodTemplate)
        .unwrap();
    let child = template.c as usize - 1;
    assert!(!module.functions[child].upvalues.is_empty());
    let original: serde_json::Value = serde_json::from_slice(data).unwrap();
    for (field, bad) in [
        (format!("/functions/{ctor}/strict"), false.into()),
        (format!("/functions/{ctor}/arrow"), true.into()),
        (format!("/functions/{ctor}/method"), true.into()),
        (format!("/functions/{ctor}/generator"), true.into()),
        (format!("/functions/{ctor}/asynchronous"), true.into()),
        (
            format!("/functions/{child}/captures/0/index"),
            u16::MAX.into(),
        ),
    ] {
        let mut image = original.clone();
        *image.pointer_mut(&field).unwrap() = bad;
        assert!(
            matches!(decode_script(&serde_json::to_vec(&image).unwrap()),
            Err(AotError::Codegen(msg)) if msg.contains("invalid AOT bytecode")),
            "{field}"
        );
    }
    let mut bad = module;
    let index = bad.constants.intern_str("not a private name");
    bad.functions
        .iter_mut()
        .flat_map(|f| &mut f.code)
        .find(|i| i.op == Opcode::DefinePrivateMethodTemplate)
        .unwrap()
        .b = index;
    let errors = js_bytecode::verify_module(&bad).unwrap_err();
    assert!(errors.iter().any(|e| e.message.contains("private-name")));
}

#[cfg(target_os = "linux")]
#[test]
fn template_images_round_trip_unpaired_surrogates() {
    let bytes = emit(r"function tag(s){return s} tag`\uD800${1}\u{DC00}`");
    let data = script_image(&bytes);
    let module = decode_script(data).unwrap();
    let site = &module.main.template_sites[0];
    assert_eq!(site.cooked[0].as_ref().unwrap().code_units(), &[0xd800]);
    assert_eq!(site.cooked[1].as_ref().unwrap().code_units(), &[0xdc00]);
    assert_eq!(site.raw, [r"\uD800", r"\u{DC00}"]);
    let mut image: serde_json::Value = serde_json::from_slice(data).unwrap();
    image["main"]["templates"][0]["cooked"][0] = serde_json::json!([65536]);
    assert!(decode_script(&serde_json::to_vec(&image).unwrap()).is_err());
}

#[cfg(target_os = "linux")]
#[test]
fn literal_images_verify_template_layout_and_regexp_boundaries() {
    let bytes = emit(r"function tag(s){return s.raw} tag`\u{}${1}☃`; /a:😀/gu");
    let data = script_image(&bytes);
    let mut module = decode_script(data).unwrap();
    let site = &module.main.template_sites[0];
    assert_eq!(site.cooked, [None, Some("☃".into())]);
    assert_eq!(site.raw, [r"\u{}", "☃"]);
    let mut image: serde_json::Value = serde_json::from_slice(data).unwrap();
    image["main"]["templates"][0]["raw"] = serde_json::json!([]);
    assert!(decode_script(&serde_json::to_vec(&image).unwrap()).is_err());
    let bad = module.constants.intern_str("9999:x");
    module
        .main
        .code
        .iter_mut()
        .find(|i| i.op == Opcode::NewRegex)
        .unwrap()
        .b = bad;
    assert!(js_bytecode::verify_module(&module)
        .unwrap_err()
        .iter()
        .any(|e| e.message.contains("RegExp")));
}

#[cfg(target_os = "linux")]
#[test]
fn eval_snapshots_must_match_their_call_and_binding_slots() {
    let bytes = emit("function f(x){eval('x++');return eval(...['x'])}");
    let data = script_image(&bytes);
    let original: serde_json::Value = serde_json::from_slice(data).unwrap();
    let module = decode_script(data).unwrap();
    let sites = &module.functions[0].eval_environments;
    assert_eq!(sites.len(), 2);
    assert!(sites
        .iter()
        .all(|s| s.bindings.iter().any(|b| b.name == "x")));
    for (field, value) in [
        ("/functions/0/eval_sites", serde_json::json!([])),
        ("/functions/0/eval_sites/1/pc", sites[0].pc.into()),
        (
            "/functions/0/eval_sites/0/bindings/0/source",
            serde_json::json!({"Local":65535}),
        ),
    ] {
        let mut image = original.clone();
        *image.pointer_mut(field).unwrap() = value;
        assert!(
            decode_script(&serde_json::to_vec(&image).unwrap()).is_err(),
            "{field}"
        );
    }
}

#[test]
fn linked_loop_table_only_relocates_eligible_bodies() {
    let bytes = emit(
        "function scale(a,b,n){for(let i=0;i<n;i++)a[i]=b[i]*2}
         function effects(a,n){for(let i=0;i<n;i++)a[i]=unknown(i)}",
    );
    let obj = object::File::parse(bytes.as_slice()).unwrap();
    let loops: Vec<_> = obj
        .symbols()
        .filter(|s| s.name().is_ok_and(|n| n.contains("justscript_loop_")))
        .collect();
    assert_eq!(loops.len(), 1);
    assert!(loops[0].name().unwrap().contains("justscript_loop_1_"));
    assert!(loops[0].is_local() && loops[0].is_definition());
    let table = obj
        .symbols()
        .find(|s| {
            s.name()
                .is_ok_and(|n| n.trim_start_matches('_') == "justscript_loops")
        })
        .unwrap();
    assert!(table.is_local());
    let section = obj
        .section_by_index(table.section_index().unwrap())
        .unwrap();
    assert!(section
        .relocations()
        .any(|(offset, _)| { offset + section.address() == table.address() + 8 }));
}
