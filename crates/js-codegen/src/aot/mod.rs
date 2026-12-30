//! Position-independent script objects. An exported C entry supplies the
//! linked runtime with this object's native entry table and VM metadata.

mod image;

pub use crate::CompileError as AotError;
use crate::{isa, lower_function, LoweredFunction};
use cranelift_codegen::ir::{types::I32, AbiParam, InstBuilder};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_module::{default_libcall_names, DataDescription, Linkage, Module, ModuleError};
use cranelift_object::{ObjectBuilder, ObjectModule};
pub use image::{decode_bundle, decode_script};
use js_bytecode::BytecodeModule;
use target_lexicon::{Architecture, BinaryFormat, PointerWidth};

pub const ENTRY_SYMBOL: &str = "justscript_entry";
pub const RUNTIME_SYMBOL: &str = "justscript_runtime_v10";

/// Resolution uses the original loader's canonical module keys even when
/// the linked host has no filesystem or uses a different working directory.
pub struct BundleEntry<T> {
    pub bytecode: T,
    pub resolutions: std::collections::BTreeMap<String, String>,
}

/// Link-time hint. The actual callee must still match at each execution.
pub struct ImportedFunction {
    pub caller: usize,
    pub local: usize,
    pub target: usize,
    pub index: u32,
}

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
        self.compile_bundle(&[BundleEntry {
            bytecode: module,
            resolutions: Default::default(),
        }])
    }

    /// Emit one table in input order. Each module contributes its top-level
    /// body followed by its nested functions in local function-index order.
    pub fn compile_bundle(
        &self,
        modules: &[BundleEntry<&BytecodeModule>],
    ) -> Result<ObjectArtifact, AotError> {
        self.compile_linked(modules, &[])
    }

    pub fn compile_linked(
        &self,
        modules: &[BundleEntry<&BytecodeModule>],
        imports: &[ImportedFunction],
    ) -> Result<ObjectArtifact, AotError> {
        if modules.is_empty() || modules.iter().skip(1).any(|m| !m.bytecode.is_module) {
            return Err(AotError::Unsupported(
                "expected an entry followed by modules".into(),
            ));
        }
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
        let builder = ObjectBuilder::new(isa.clone(), "justscript", default_libcall_names())?;
        let mut object = ObjectModule::new(builder);
        // Index 0 is the script. The linker fixes up each pointer in a
        // read-only-after-relocation section, including recursive targets.
        let count: usize = modules.iter().map(|m| 1 + m.bytecode.functions.len()).sum();
        let stride = ptr.bytes() as usize;
        let mut table = DataDescription::new();
        table.set_align(stride as u64);
        table.define(vec![0; count * stride].into_boxed_slice());
        let mut ctx = object.make_context();
        // Verify every dependency before examining a cross-module body.
        let mut bases = Vec::with_capacity(modules.len());
        let mut slot = 0;
        for entry in modules {
            crate::lower::verify(entry.bytecode).map_err(|e| AotError::Lowering(Box::new(e)))?;
            bases.push(slot);
            slot += 1 + entry.bytecode.functions.len();
        }
        let mut targets = vec![Vec::new(); modules.len()];
        for hint in imports {
            let (Some(caller), Some(target)) =
                (targets.get_mut(hint.caller), modules.get(hint.target))
            else {
                continue;
            };
            if hint.index == 0 || hint.index as usize > target.bytecode.functions.len() {
                continue;
            }
            let Ok(slot) = u32::try_from(bases[hint.target] + hint.index as usize) else {
                continue;
            };
            caller.push(crate::lower::Imported {
                local: hint.local,
                module: target.bytecode,
                index: hint.index,
                slot,
            });
        }
        let mut traces = Vec::new();
        for (i, entry) in modules.iter().enumerate() {
            let module = entry.bytecode;
            for (index, func) in std::iter::once(&module.main)
                .chain(&module.functions)
                .enumerate()
            {
                let slot = bases[i] + index;
                let mut heads = Vec::new();
                let regions = js_bytecode::region::plans(module, func);
                for head in 0..func.code.len() {
                    if func.code[head].op != js_bytecode::Opcode::LdaLocal
                        || regions.iter().any(|(p, _)| p.head == head)
                    {
                        continue;
                    }
                    let Some(plan) = crate::trace::Plan::new(module, index, head) else {
                        continue;
                    };
                    let ir = crate::trace::lower(&plan, isa.as_ref());
                    cranelift_codegen::verify_function(&ir, isa.as_ref())
                        .map_err(|e| AotError::Codegen(e.to_string()))?;
                    let name = format!("justscript_loop_{slot}_{head}");
                    let id = object.declare_function(&name, Linkage::Local, &ir.signature)?;
                    ctx.func = ir;
                    object.define_function(id, &mut ctx)?;
                    object.clear_context(&mut ctx);
                    traces.push((slot as u32, head as u32, id));
                    heads.push(head);
                    if heads.len() == 8 {
                        break;
                    }
                }
                let body = crate::lower::lower_verified(
                    module,
                    index,
                    isa.as_ref(),
                    &targets[i],
                    crate::lower::Backend::Linked(&heads),
                )
                .map_err(|e| AotError::Lowering(Box::new(e)))?;
                let name = if slot == 0 {
                    "justscript_body".into()
                } else {
                    format!("justscript_body_{slot}")
                };
                let id = object.declare_function(&name, Linkage::Local, &body.ir.signature)?;
                ctx.func = body.ir;
                object.define_function(id, &mut ctx)?;
                object.clear_context(&mut ctx);
                let entry = object.declare_func_in_data(id, &mut table);
                table.write_function_addr((slot * stride) as u32, entry);
            }
        }

        // LinkedTrace is two u32s followed by a relocated pointer on all
        // supported 64-bit targets. Keep the table aligned even when empty.
        let trace_count = traces.len();
        let mut data = vec![0; 16 * trace_count.max(1)];
        let bytes = match target.endianness() {
            Ok(target_lexicon::Endianness::Little) => u32::to_le_bytes,
            Ok(target_lexicon::Endianness::Big) => u32::to_be_bytes,
            _ => return Err(AotError::Unsupported("unknown target endianness".into())),
        };
        for (chunk, &(slot, head, _)) in data.chunks_exact_mut(16).zip(&traces) {
            chunk[..4].copy_from_slice(&bytes(slot));
            chunk[4..8].copy_from_slice(&bytes(head));
        }
        let mut loops = DataDescription::new();
        loops.set_align(8);
        loops.define(data.into_boxed_slice());
        for (n, (_, _, id)) in traces.into_iter().enumerate() {
            let entry = object.declare_func_in_data(id, &mut loops);
            loops.write_function_addr((16 * n + 8) as u32, entry);
        }
        let loops_id = object.declare_data("justscript_loops", Linkage::Local, false, false)?;
        object.define_data(loops_id, &loops)?;
        let table_id = object.declare_data("justscript_entries", Linkage::Local, false, false)?;
        object.define_data(table_id, &table)?;

        let data = image::encode(modules)?;
        let len = data.len();
        let image_id = object.declare_data("justscript_script", Linkage::Local, false, false)?;
        let mut desc = DataDescription::new();
        desc.define(data.into_boxed_slice());
        object.define_data(image_id, &desc)?;

        // uint32_t justscript_runtime_v10(host, data, size_t len, entries, count, loops, loop_count)
        let mut runtime_sig = object.make_signature();
        runtime_sig.params.extend([AbiParam::new(ptr); 7]);
        runtime_sig.returns.push(AbiParam::new(I32));
        let runtime_id = object.declare_function(RUNTIME_SYMBOL, Linkage::Import, &runtime_sig)?;
        ctx.func.signature.params.push(AbiParam::new(ptr));
        ctx.func.signature.returns.push(AbiParam::new(I32));
        let entry_id =
            object.declare_function(ENTRY_SYMBOL, Linkage::Export, &ctx.func.signature)?;
        let runtime = object.declare_func_in_func(runtime_id, &mut ctx.func);
        let table = object.declare_data_in_func(table_id, &mut ctx.func);
        let image = object.declare_data_in_func(image_id, &mut ctx.func);
        let loops = object.declare_data_in_func(loops_id, &mut ctx.func);
        let mut builder_ctx = FunctionBuilderContext::new();
        let mut b = FunctionBuilder::new(&mut ctx.func, &mut builder_ctx);
        let block = b.create_block();
        b.append_block_params_for_function_params(block);
        b.switch_to_block(block);
        let host = b.block_params(block)[0];
        let bytes = b.ins().global_value(ptr, image);
        let size = b.ins().iconst(ptr, len as i64);
        let entries = b.ins().global_value(ptr, table);
        let count = b.ins().iconst(ptr, count as i64);
        let kernels = b.ins().global_value(ptr, loops);
        let n = b.ins().iconst(ptr, trace_count as i64);
        let call = b
            .ins()
            .call(runtime, &[host, bytes, size, entries, count, kernels, n]);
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
