//! Read-only VM data for an AOT script. No heap handles, native addresses,
//! parser or recompilation are needed to restore the helper operands.

use super::AotError;
use crate::lower::{support, Support};
use js_bytecode::{
    local::BindingKind, verify_module, BytecodeFunction, BytecodeModule, ConstantPool, Instruction,
    LocalTable, BYTECODE_FORMAT_VERSION,
};
use js_runtime::value::{JsString, ValueData};
use js_syntax::{BytePos, SourceFile, Span};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Serialize, Deserialize)]
enum Literal {
    Int(i32),
    Number(u64),
    String(Vec<u16>),
    BigInt(String),
}

#[derive(Serialize, Deserialize)]
struct Script {
    version: u32,
    source: Option<(String, String)>,
    name: String,
    span: (u32, u32),
    strict: bool,
    global: bool,
    registers: u16,
    locals: Vec<BindingKind>,
    vars: Vec<String>,
    lexical: Vec<(String, BindingKind)>,
    constants: Vec<Literal>,
    instructions: Vec<(Instruction, u32, u32)>,
}

pub(super) fn encode(module: &BytecodeModule) -> Result<Vec<u8>, AotError> {
    let main = &module.main;
    if module.is_module
        || main.is_generator
        || main.is_async
        || main.param_count != 0
        || !main.upvalues.is_empty()
        || !module.eval_function_initializers.is_empty()
    {
        return Err(AotError::Unsupported(
            "AOT requires a classic script entry".into(),
        ));
    }
    if !module.functions.is_empty() || !module.global_declarations.functions.is_empty() {
        return Err(AotError::Unsupported(
            "AOT scripts with nested functions or hoisted function declarations are unsupported"
                .into(),
        ));
    }
    let constants = module
        .constants
        .items()
        .iter()
        .map(|v| match v.data() {
            ValueData::Integer(i) => Ok(Literal::Int(*i)),
            ValueData::Number(n) => Ok(Literal::Number(n.to_bits())),
            ValueData::String(s) => Ok(Literal::String(s.code_units().to_vec())),
            ValueData::BigInt(n) => Ok(Literal::BigInt(n.borrow().0.clone())),
            _ => Err(AotError::Unsupported("unsupported AOT literal".into())),
        })
        .collect::<Result<_, _>>()?;
    let script = Script {
        version: BYTECODE_FORMAT_VERSION,
        source: module
            .source
            .as_ref()
            .map(|s| (s.name.clone(), s.src.to_string())),
        name: main.name.clone(),
        span: (main.span.start.0, main.span.end.0),
        strict: main.is_strict,
        global: module.is_global_body,
        registers: main.register_count,
        locals: main.locals.kinds().to_vec(),
        vars: module.global_declarations.var_names.clone(),
        lexical: module.global_declarations.lexical.clone(),
        constants,
        instructions: main
            .code
            .iter()
            .zip(&main.source_map)
            .map(|(&ins, span)| (ins, span.start.0, span.end.0))
            .collect(),
    };
    serde_json::to_vec(&script).map_err(|e| AotError::Codegen(e.to_string()))
}

/// Decode the metadata packaged with an entry by this version of the compiler.
/// The host must still trust the linked machine code and its matching data.
pub fn decode_script(data: &[u8]) -> Result<BytecodeModule, AotError> {
    let script: Script = serde_json::from_slice(data)
        .map_err(|e| AotError::Codegen(format!("invalid AOT script metadata: {e}")))?;
    if script.version != BYTECODE_FORMAT_VERSION {
        return Err(AotError::Unsupported(format!(
            "AOT bytecode version {} differs from runtime {BYTECODE_FORMAT_VERSION}",
            script.version
        )));
    }
    let mut pool = ConstantPool::new();
    for (i, literal) in script.constants.into_iter().enumerate() {
        let index = match literal {
            Literal::Int(v) => pool.intern_int(v),
            Literal::Number(bits) => pool.intern_num(f64::from_bits(bits)),
            Literal::String(units) => pool.intern_str(JsString::from_code_units(units)),
            Literal::BigInt(digits) => {
                if digits.is_empty() || !digits.bytes().all(|c| c.is_ascii_digit()) {
                    return Err(AotError::Codegen("invalid AOT BigInt literal".into()));
                }
                pool.intern_bigint(&digits)
            }
        };
        if usize::from(index) != i {
            return Err(AotError::Codegen("invalid AOT constant indices".into()));
        }
    }
    let span = Span::new(BytePos(script.span.0), BytePos(script.span.1));
    let mut main = BytecodeFunction::new(span, script.name, 0);
    main.is_strict = script.strict;
    main.is_script_main = true;
    main.register_count = script.registers;
    main.locals = LocalTable::from_script_kinds(script.locals)
        .ok_or_else(|| AotError::Codegen("too many AOT local slots".into()))?;
    for (ins, start, end) in script.instructions {
        if support(ins.op) == Support::Unsupported {
            return Err(AotError::Unsupported(format!(
                "unsupported AOT opcode {:?}",
                ins.op
            )));
        }
        main.code.push(ins);
        main.source_map
            .push(Span::new(BytePos(start), BytePos(end)));
    }
    let mut module = BytecodeModule::new(pool, main);
    module.source = script
        .source
        .map(|(name, src)| Arc::new(SourceFile::new(name, src)));
    module.is_global_body = script.global;
    module.global_declarations.var_names = script.vars;
    module.global_declarations.lexical = script.lexical;
    verify_module(&module)
        .map_err(|errors| AotError::Codegen(format!("invalid AOT bytecode: {}", errors[0])))?;
    Ok(module)
}
