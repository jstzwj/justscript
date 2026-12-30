//! Compile one verified function at a time. Each artifact owns its executable
//! allocation independently so an active entry survives cache changes.

pub use crate::CompileError as JitError;
use crate::{abi::Entry, isa, lower, region::Region, LoweredFunction};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{default_libcall_names, Linkage, Module};
use js_bytecode::BytecodeModule;

pub struct JitModule {
    pub name: String,
    index: usize,
    entry: Entry,
    regions: Box<[Region]>,
    hot_calls: std::cell::Cell<u32>,
    _memory: ExecutableMemory,
}

// Cranelift intentionally leaks executable pages on ordinary JITModule drop.
// Own them from creation, including when definition or finalization fails.
pub(crate) struct ExecutableMemory(pub(crate) Option<JITModule>);

impl Drop for ExecutableMemory {
    fn drop(&mut self) {
        if let Some(module) = self.0.take() {
            // SAFETY: the last owner is going away. All callers must retain
            // the owner across the entire invocation, including JS reentry.
            unsafe { module.free_memory() };
        }
    }
}

/// A weak identity ensures a verified allocation cannot be reused or
/// mutated in place. Rc::make_mut disassociates an outstanding Weak.
#[derive(Default)]
pub struct Verification(std::rc::Weak<BytecodeModule>);

pub struct JitCompiler {
    target: Result<isa::Target, isa::TargetError>,
}

impl JitCompiler {
    pub fn for_host() -> JitCompiler {
        JitCompiler {
            target: isa::host_target(),
        }
    }

    fn target(&self) -> Result<&isa::Target, JitError> {
        self.target
            .as_ref()
            .map_err(|e| JitError::Target(e.clone()))
    }

    pub fn lower(
        &self,
        module: &BytecodeModule,
        index: usize,
    ) -> Result<LoweredFunction, JitError> {
        self.lower_with_regions(module, index, &mut Vec::new())
    }

    fn lower_with_regions(
        &self,
        module: &BytecodeModule,
        index: usize,
        regions: &mut Vec<Region>,
    ) -> Result<LoweredFunction, JitError> {
        let isa = self.target()?.as_ref();
        lower::verify(module)
            .and_then(|_| {
                lower::lower_verified(module, index, isa, &[], lower::Backend::Jit(regions))
            })
            .map_err(|e| JitError::Lowering(Box::new(e)))
    }

    /// Compile only the script entry. Nested functions are selected separately.
    pub fn compile(&self, module: &BytecodeModule) -> Result<JitModule, JitError> {
        self.compile_function(module, 0)
    }

    pub fn compile_function(
        &self,
        module: &BytecodeModule,
        index: usize,
    ) -> Result<JitModule, JitError> {
        lower::verify(module).map_err(|e| JitError::Lowering(Box::new(e)))?;
        self.compile_verified(module, index)
    }

    pub fn compile_shared(
        &self,
        module: &std::rc::Rc<BytecodeModule>,
        index: usize,
        last: &mut Verification,
    ) -> Result<JitModule, JitError> {
        if !std::ptr::eq(last.0.as_ptr(), std::rc::Rc::as_ptr(module)) {
            lower::verify(module).map_err(|e| JitError::Lowering(Box::new(e)))?;
            last.0 = std::rc::Rc::downgrade(module);
        }
        self.compile_verified(module, index)
    }

    fn compile_verified(
        &self,
        module: &BytecodeModule,
        index: usize,
    ) -> Result<JitModule, JitError> {
        let mut regions = Vec::new();
        let target = if index == 0 && module.main.code.len() >= 512 {
            isa::large_script_target().map_err(JitError::Target)?
        } else {
            self.target()?.clone()
        };
        let lowered = lower::lower_verified(
            module,
            index,
            target.as_ref(),
            &[],
            lower::Backend::Jit(&mut regions),
        )
        .map_err(|e| JitError::Lowering(Box::new(e)))?;
        let builder = JITBuilder::with_isa(target, default_libcall_names());
        let mut memory = ExecutableMemory(Some(JITModule::new(builder)));
        let jit = memory.0.as_mut().unwrap();
        let error = |e: cranelift_module::ModuleError| {
            JitError::Codegen(format!("JIT function {index} ({}): {e}", lowered.name))
        };
        let id = jit
            .declare_function("entry", Linkage::Local, &lowered.ir.signature)
            .map_err(error)?;
        let mut context = jit.make_context();
        context.func = lowered.ir;
        jit.define_function(id, &mut context).map_err(error)?;
        jit.finalize_definitions().map_err(error)?;
        // SAFETY: lowering uses the host C ABI and the exact signature of
        // abi::Entry. The module now owns finalized code at this address.
        let entry =
            unsafe { std::mem::transmute::<*const u8, Entry>(jit.get_finalized_function(id)) };
        Ok(JitModule {
            name: lowered.name,
            index,
            entry,
            regions: regions.into_boxed_slice(),
            hot_calls: Default::default(),
            _memory: memory,
        })
    }
}

impl JitModule {
    /// Sharing an entry never shares a callable. A stale or colliding bit
    /// just causes one extra probe in the caller's own call-site cache.
    pub fn hint_call(&self, pc: u32) {
        self.hot_calls
            .set(self.hot_calls.get() | 1u32.rotate_left(pc));
    }
    pub fn hot_calls(&self) -> u32 {
        self.hot_calls.get()
    }

    pub fn region(&self, id: u32) -> Option<&Region> {
        self.regions.get(id as usize)
    }

    /// The entry can only be called while this module is alive, with its
    /// original verified bytecode, initialized frame and host ABI.
    pub fn entry(&self, func_index: usize) -> Result<Entry, JitError> {
        if self.index != func_index {
            return Err(JitError::Codegen(format!(
                "no JIT entry for function {func_index}"
            )));
        }
        Ok(self.entry)
    }
}

pub mod function;
pub use crate::trace;
