//! Shared register-bytecode to Cranelift IR translation. The interpreter
//! build does not pull in Cranelift. Both native backends enable `ir`.

#[cfg(feature = "ir")]
pub mod abi;
#[cfg(feature = "aot")]
pub mod aot;
#[cfg(feature = "ir")]
pub mod isa;
#[cfg(feature = "jit")]
pub mod jit;
#[cfg(feature = "ir")]
pub mod lower;
#[cfg(feature = "ir")]
pub mod region;
#[cfg(feature = "ir")]
pub mod trace;

#[cfg(feature = "aot")]
pub use aot::{AotCompiler, AotError, ObjectArtifact};
#[cfg(feature = "jit")]
pub use jit::{JitCompiler, JitError, JitModule};
#[cfg(feature = "ir")]
pub use lower::{lower_function, LowerError, LoweredFunction};

#[cfg(any(feature = "jit", feature = "aot"))]
#[derive(Debug)]
pub enum CompileError {
    Target(isa::TargetError),
    Lowering(Box<LowerError>),
    Unsupported(String),
    Codegen(String),
    Io(String),
}

#[cfg(any(feature = "jit", feature = "aot"))]
impl std::fmt::Display for CompileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Target(e) => e.fmt(f),
            Self::Lowering(e) => e.fmt(f),
            Self::Unsupported(s) | Self::Codegen(s) | Self::Io(s) => f.write_str(s),
        }
    }
}

#[cfg(any(feature = "jit", feature = "aot"))]
impl std::error::Error for CompileError {}
