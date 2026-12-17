//! AOT preparation. Object emission and linkage follow in M4.

pub use crate::CompileError as AotError;
use crate::{isa, lower_function, LoweredFunction};
use js_bytecode::BytecodeModule;

pub struct ObjectArtifact {
    pub triple: String,
}

pub struct AotCompiler {
    pub triple: String,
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
        self.lower(module, 0)?;
        Err(AotError::Unsupported(
            "AOT object emission is not implemented".into(),
        ))
    }
}

impl ObjectArtifact {
    pub fn finish(self) -> Result<Vec<u8>, AotError> {
        Err(AotError::Unsupported(
            "AOT object emission is not implemented".into(),
        ))
    }
}
