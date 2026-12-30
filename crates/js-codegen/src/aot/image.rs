//! Read-only VM data for an AOT script. No heap handles, native addresses,
//! parser or recompilation are needed to restore the helper operands.

use super::AotError;
use crate::lower::{support, Support};
use js_bytecode::module::{
    AbruptJumpSpec, EvalEnvironmentSite, HandlerSpec, TemplateSite, UpvalueSpec,
};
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
struct Request {
    specifier: String,
    phase: Phase,
    attributes: Vec<(String, String)>,
}

#[derive(Serialize, Deserialize)]
enum Phase {
    Eval,
    Source,
    Defer,
}

#[derive(Serialize, Deserialize)]
struct Script {
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    resolutions: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    module: bool,
    #[serde(default)]
    initializers: Vec<(u16, u32)>,
    #[serde(default)]
    requests: Vec<Request>,
    version: u32,
    source: Option<(String, String)>,
    global: bool,
    vars: Vec<String>,
    lexical: Vec<(String, BindingKind)>,
    declarations: Vec<(String, u32)>,
    constants: Vec<Literal>,
    main: Body,
    functions: Vec<Body>,
}

#[derive(Serialize, Deserialize)]
struct Body {
    name: String,
    span: (u32, u32),
    strict: bool,
    arrow: bool,
    #[serde(default)]
    generator: bool,
    #[serde(default)]
    asynchronous: bool,
    #[serde(default)]
    prologue_end: u32,
    #[serde(default)]
    method: bool,
    #[serde(default)]
    class_constructor: bool,
    #[serde(default)]
    templates: Vec<TemplateSite>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    array_segments: Vec<Vec<js_bytecode::module::ArrayPart>>,
    #[serde(default)]
    eval_sites: Vec<EvalEnvironmentSite>,
    #[serde(default)]
    refs: u16,
    #[serde(default)]
    captures: Vec<UpvalueSpec>,
    #[serde(default)]
    capture_names: Vec<String>,
    #[serde(default)]
    handlers: Vec<HandlerSpec>,
    #[serde(default)]
    abrupt_jumps: Vec<AbruptJumpSpec>,
    registers: u16,
    params: u16,
    length: u16,
    simple_params: bool,
    param_names: Vec<String>,
    arguments_slot: Option<u16>,
    name_slot: Option<u16>,
    locals: Vec<BindingKind>,
    names: Vec<(String, u16)>,
    instructions: Vec<(Instruction, u32, u32)>,
}

impl Body {
    fn encode(f: &BytecodeFunction) -> Self {
        let mut names: Vec<_> = f.locals.entries().map(|(n, i)| (n.to_owned(), i)).collect();
        names.sort_unstable();
        Self {
            name: f.name.clone(),
            span: (f.span.start.0, f.span.end.0),
            strict: f.is_strict,
            arrow: f.is_arrow,
            generator: f.is_generator,
            asynchronous: f.is_async,
            prologue_end: f.prologue_end,
            method: f.is_method,
            class_constructor: f.is_class_constructor,
            templates: f.template_sites.clone(),
            array_segments: f.array_segments.clone(),
            eval_sites: f.eval_environments.clone(),
            refs: f.ref_count,
            captures: f.upvalues.clone(),
            capture_names: f.upvalue_names.clone(),
            handlers: f.handlers.clone(),
            abrupt_jumps: f.abrupt_jumps.clone(),
            registers: f.register_count,
            params: f.param_count,
            length: f.function_length,
            simple_params: f.is_simple_params,
            param_names: f.locals.param_names.clone(),
            arguments_slot: f.arguments_object_slot,
            name_slot: f.function_name_slot,
            locals: f.locals.kinds().to_vec(),
            names,
            instructions: f
                .code
                .iter()
                .zip(&f.source_map)
                .map(|(&ins, span)| (ins, span.start.0, span.end.0))
                .collect(),
        }
    }

    fn decode(self, main: bool) -> Result<BytecodeFunction, AotError> {
        if (main
            && (self.generator
                || self.asynchronous
                || self.params != 0
                || !self.captures.is_empty()))
            || self.length > self.params
            || [self.arguments_slot, self.name_slot]
                .into_iter()
                .flatten()
                .any(|i| usize::from(i) >= self.locals.len())
        {
            return Err(AotError::Codegen("invalid AOT function layout".into()));
        }
        let span = Span::new(BytePos(self.span.0), BytePos(self.span.1));
        let mut f = BytecodeFunction::new(span, self.name, self.params);
        f.is_strict = self.strict;
        f.is_script_main = main;
        f.is_arrow = self.arrow;
        f.is_generator = self.generator;
        f.is_async = self.asynchronous;
        f.prologue_end = self.prologue_end;
        f.is_method = self.method;
        f.is_class_constructor = self.class_constructor;
        f.template_sites = self.templates;
        f.array_segments = self.array_segments;
        f.eval_environments = self.eval_sites;
        f.ref_count = self.refs;
        f.upvalues = self.captures;
        f.upvalue_names = self.capture_names;
        f.handlers = self.handlers;
        f.abrupt_jumps = self.abrupt_jumps;
        f.register_count = self.registers;
        f.function_length = self.length;
        f.is_simple_params = self.simple_params;
        f.arguments_object_slot = self.arguments_slot;
        f.function_name_slot = self.name_slot;
        f.locals = LocalTable::from_layout(self.locals, self.names, self.params, self.param_names)
            .ok_or_else(|| AotError::Codegen("invalid AOT local slots".into()))?;
        for (ins, start, end) in self.instructions {
            if support(ins.op) == Support::Unsupported {
                return Err(AotError::Unsupported(format!(
                    "unsupported AOT opcode {:?}",
                    ins.op
                )));
            }
            f.emit_at(ins, Span::new(BytePos(start), BytePos(end)));
        }
        Ok(f)
    }
}

fn validate_declarations(declarations: &[(String, u32)], count: usize) -> Result<(), AotError> {
    if declarations
        .iter()
        .any(|(_, id)| *id == 0 || *id as usize > count)
    {
        return Err(AotError::Codegen(
            "invalid AOT function declaration index".into(),
        ));
    }
    Ok(())
}

fn encode_body(module: &BytecodeModule) -> Result<Script, AotError> {
    if module.main.is_async
        || module.main.is_generator
        || !module.main.upvalues.is_empty()
        || module.main.param_count != 0
        || !module.eval_function_initializers.is_empty()
    {
        return Err(AotError::Unsupported(
            "invalid script or module entry".into(),
        ));
    }
    validate_declarations(
        &module.global_declarations.functions,
        module.functions.len(),
    )?;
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
    Ok(Script {
        resolutions: Default::default(),
        module: module.is_module,
        initializers: module.module_function_initializers.clone(),
        requests: module
            .dynamic_import_requests
            .iter()
            .map(|r| Request {
                specifier: r.specifier.clone(),
                phase: match r.phase {
                    js_syntax::ImportPhase::Eval => Phase::Eval,
                    js_syntax::ImportPhase::Source => Phase::Source,
                    js_syntax::ImportPhase::Defer => Phase::Defer,
                },
                attributes: r.attributes.clone(),
            })
            .collect(),
        version: BYTECODE_FORMAT_VERSION,
        source: module
            .source
            .as_ref()
            .map(|s| (s.name.clone(), s.src.to_string())),
        global: module.is_global_body,
        vars: module.global_declarations.var_names.clone(),
        lexical: module.global_declarations.lexical.clone(),
        declarations: module.global_declarations.functions.clone(),
        constants,
        main: Body::encode(&module.main),
        functions: module.functions.iter().map(Body::encode).collect(),
    })
}

pub(super) fn encode(modules: &[super::BundleEntry<&BytecodeModule>]) -> Result<Vec<u8>, AotError> {
    let records = modules
        .iter()
        .map(|m| {
            let mut body = encode_body(m.bytecode)?;
            body.resolutions = m.resolutions.clone();
            Ok::<_, AotError>(body)
        })
        .collect::<Result<Vec<_>, _>>()?;
    match records.as_slice() {
        [single] => serde_json::to_vec(single),
        _ => serde_json::to_vec(&records),
    }
    .map_err(|e| AotError::Codegen(e.to_string()))
}

/// Restore a single script or module. The entry table is always trusted host code.
pub fn decode_script(data: &[u8]) -> Result<BytecodeModule, AotError> {
    decode_body(
        serde_json::from_slice(data)
            .map_err(|e| AotError::Codegen(format!("invalid AOT script metadata: {e}")))?,
    )
}

/// Objects with dependencies store a flat list in entry-table order.
pub fn decode_bundle(data: &[u8]) -> Result<Vec<super::BundleEntry<BytecodeModule>>, AotError> {
    let records: Vec<Script> = if data.first() == Some(&b'[') {
        serde_json::from_slice(data)
    } else {
        serde_json::from_slice(data).map(|m| vec![m])
    }
    .map_err(|e| AotError::Codegen(format!("invalid AOT bundle: {e}")))?;
    if records.is_empty() || records.iter().skip(1).any(|m| !m.module) {
        return Err(AotError::Codegen("invalid AOT module list".into()));
    }
    records
        .into_iter()
        .map(|mut m| {
            let resolutions = std::mem::take(&mut m.resolutions);
            Ok(super::BundleEntry {
                bytecode: decode_body(m)?,
                resolutions,
            })
        })
        .collect()
}

fn decode_body(script: Script) -> Result<BytecodeModule, AotError> {
    // V20 omitted array segments. V20 and v21 name lookups have a zero
    // fourth operand and use the original direct-eval binding variants.
    if !(20..=BYTECODE_FORMAT_VERSION).contains(&script.version) {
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
    validate_declarations(&script.declarations, script.functions.len())?;
    let mut module = BytecodeModule::new(pool, script.main.decode(true)?);
    module.functions = script
        .functions
        .into_iter()
        .map(|f| f.decode(false))
        .collect::<Result<_, _>>()?;
    module.is_module = script.module;
    module.module_function_initializers = script.initializers;
    module.dynamic_import_requests = script
        .requests
        .into_iter()
        .map(|r| js_bytecode::module::DynamicModuleRequest {
            specifier: r.specifier,
            phase: match r.phase {
                Phase::Eval => js_syntax::ImportPhase::Eval,
                Phase::Source => js_syntax::ImportPhase::Source,
                Phase::Defer => js_syntax::ImportPhase::Defer,
            },
            attributes: r.attributes,
        })
        .collect();
    module.global_declarations.functions = script.declarations;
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
