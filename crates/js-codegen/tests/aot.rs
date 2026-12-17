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
    let bytes = emit("40 + 2;");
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
}

#[cfg(target_os = "linux")]
#[test]
fn data_restores_constant_indices_bindings_and_source_without_recompiling() {
    let text = r#"let s = "\uD800"; var n=42n; {let x=1.5; x+2}"#;
    let original = compile(text);
    let bytes = emit(text);
    let object = object::File::parse(bytes.as_slice()).unwrap();
    let image = object.symbol_by_name("justscript_script").unwrap();
    let section = object
        .section_by_index(image.section_index().unwrap())
        .unwrap();
    let bytes = section
        .data_range(image.address(), image.size())
        .unwrap()
        .unwrap();
    let restored = decode_script(bytes).unwrap();
    assert_eq!(restored.main.code, original.main.code);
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
    incompatible["version"] = 0.into();
    assert!(decode_script(&serde_json::to_vec(&incompatible).unwrap()).is_err());
}

#[test]
fn rejects_invalid_targets_bytecode_and_unsupported_script_bodies() {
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
    assert!(
        matches!(compiler.compile(&compile("console.log(42)")), Err(AotError::Lowering(e))
        if matches!(*e, LowerError::Unsupported{ opcode: Opcode::GetNamedProp, .. }))
    );
    assert!(matches!(
        compiler.compile(&compile("function f(){return 1}")),
        Err(AotError::Unsupported(_))
    ));
}
