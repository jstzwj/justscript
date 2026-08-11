use js_bytecode::{compile_program_with_source, Opcode};
use js_runtime::ValueData;
use js_syntax::{ProgramKind, SourceFile, Utf16String};
use std::sync::Arc;

#[test]
fn regexp_constant_preserves_lone_surrogate_code_units() {
    let text = Utf16String::from_code_units(vec!['/' as u16, 0xd800, '/' as u16]);
    let source = Arc::new(SourceFile::from_utf16("eval", &text));
    let session = js_parser::ParseSess::from_shared(source.clone());
    let program = js_parser::Parser::new(&session)
        .parse_syntax(ProgramKind::Script)
        .expect("parse");
    let module = compile_program_with_source(&program, source).expect("compile");
    let operand = module
        .main
        .code
        .iter()
        .find(|instruction| instruction.op == Opcode::NewRegex)
        .expect("NewRegex")
        .operand;
    let ValueData::String(encoded) = module.constants.get(operand).data() else {
        panic!("regexp constant must be a string");
    };
    assert_eq!(encoded.code_units(), &['1' as u16, ':' as u16, 0xd800]);
}
