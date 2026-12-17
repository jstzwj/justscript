//! Position-independent script objects. An exported C entry supplies the
//! linked runtime with this object's native body and matching VM metadata.

mod image;

pub use crate::CompileError as AotError;
use crate::{isa, lower_function, LoweredFunction};
use cranelift_codegen::ir::{types::I32, AbiParam, InstBuilder};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_module::{default_libcall_names, DataDescription, Linkage, Module, ModuleError};
use cranelift_object::{ObjectBuilder, ObjectModule};
pub use image::decode_script;
use js_bytecode::BytecodeModule;
use target_lexicon::{Architecture, BinaryFormat, PointerWidth};

pub const ENTRY_SYMBOL: &str = "justscript_entry";
pub const RUNTIME_SYMBOL: &str = "justscript_runtime_v1";

pub struct ObjectArtifact {
    pub triple: String,
    object: ObjectModule,
}

pub struct AotCompiler {
    pub triple: String,
}

impl From<ModuleError> for AotError {
    fn from(error: ModuleError) -> Self {
        Self::Codegen(error.to_string())
    }
}

impl AotCompiler {
    pub fn new(triple: impl Into<String>) -> AotCompiler {
        AotCompiler {
            triple: triple.into(),
        }
    }

    pub fn lower(
        &self,
        module: &BytecodeModule,
        index: usize,
    ) -> Result<LoweredFunction, AotError> {
        let isa = isa::named_target(&self.triple).map_err(AotError::Target)?;
        lower_function(module, index, isa.as_ref()).map_err(|e| AotError::Lowering(Box::new(e)))
    }

    pub fn compile(&self, module: &BytecodeModule) -> Result<ObjectArtifact, AotError> {
        let isa = isa::named_target(&self.triple).map_err(AotError::Target)?;
        let target = isa.triple();
        // ObjectModule chooses the file class by CPU. For example, x32 would
        // receive an ELF64 object with a 32-bit pointer ABI. Cranelift 0.115
        // also lacks AArch64 GOT relocations for COFF.
        if target.pointer_width() != Ok(PointerWidth::U64)
            || matches!(
                (target.architecture, target.binary_format),
                (Architecture::Aarch64(_), BinaryFormat::Coff)
            )
        {
            return Err(AotError::Target(isa::TargetError::Unavailable {
                triple: self.triple.clone(),
                reason: "unsupported AOT object format or pointer ABI".into(),
            }));
        }
        let triple = isa.triple().to_string();
        let ptr = isa.pointer_type();
        let body =
            lower_function(module, 0, isa.as_ref()).map_err(|e| AotError::Lowering(Box::new(e)))?;
        let data = image::encode(module)?;
        let len = data.len();
        let builder = ObjectBuilder::new(isa, "justscript", default_libcall_names())?;
        let mut object = ObjectModule::new(builder);
        let body_id =
            object.declare_function("justscript_body", Linkage::Local, &body.ir.signature)?;
        let mut ctx = object.make_context();
        ctx.func = body.ir;
        object.define_function(body_id, &mut ctx)?;
        object.clear_context(&mut ctx);

        let image_id = object.declare_data("justscript_script", Linkage::Local, false, false)?;
        let mut desc = DataDescription::new();
        desc.define(data.into_boxed_slice());
        object.define_data(image_id, &desc)?;

        // uint32_t justscript_runtime_v1(host, data, size_t len, body)
        let mut runtime_sig = object.make_signature();
        runtime_sig.params.extend([AbiParam::new(ptr); 4]);
        runtime_sig.returns.push(AbiParam::new(I32));
        let runtime_id = object.declare_function(RUNTIME_SYMBOL, Linkage::Import, &runtime_sig)?;
        ctx.func.signature.params.push(AbiParam::new(ptr));
        ctx.func.signature.returns.push(AbiParam::new(I32));
        let entry_id =
            object.declare_function(ENTRY_SYMBOL, Linkage::Export, &ctx.func.signature)?;
        let runtime = object.declare_func_in_func(runtime_id, &mut ctx.func);
        let body = object.declare_func_in_func(body_id, &mut ctx.func);
        let image = object.declare_data_in_func(image_id, &mut ctx.func);
        let mut builder_ctx = FunctionBuilderContext::new();
        let mut b = FunctionBuilder::new(&mut ctx.func, &mut builder_ctx);
        let block = b.create_block();
        b.append_block_params_for_function_params(block);
        b.switch_to_block(block);
        let host = b.block_params(block)[0];
        let bytes = b.ins().global_value(ptr, image);
        let size = b.ins().iconst(ptr, len as i64);
        let entry = b.ins().func_addr(ptr, body);
        let call = b.ins().call(runtime, &[host, bytes, size, entry]);
        let status = b.inst_results(call)[0];
        b.ins().return_(&[status]);
        b.seal_all_blocks();
        b.finalize();
        object.define_function(entry_id, &mut ctx)?;
        Ok(ObjectArtifact { triple, object })
    }
}

impl ObjectArtifact {
    pub fn finish(self) -> Result<Vec<u8>, AotError> {
        self.object
            .finish()
            .emit()
            .map_err(|e| AotError::Codegen(e.to_string()))
    }
}
