//! Compile JavaScript syntax trees to register bytecode.
//!
//! [`reg`] defines the instructions exported here. [`verify_module`] checks
//! each function before execution. The [`opcode`] module preserves the
//! previous stack instruction set for reference.

pub mod compiler;
pub mod constant;
pub mod disasm;
pub mod fusion;
pub mod local;
pub mod module;
pub mod opcode;
pub mod reg;
pub mod region;
pub mod trace;
pub mod verify;

pub use compiler::{
    compile_eval_program_with_scope, compile_eval_program_with_source, compile_program, compile_program_with_source,
    eval_var_declared_names,
};
pub use constant::ConstantPool;
pub use local::LocalTable;
pub use module::{BytecodeFunction, BytecodeModule, DynamicModuleRequest, DEFAULT_EXPORT_LOCAL};
pub use reg::{
    reg_effects, signature as opcode_signature, Instruction, OpRole, Opcode, RegHandlerSpec,
    RegVerifyError, RegVerifySpec, verify_reg,
};
pub use verify::{verify_module, VerifyError, BYTECODE_FORMAT_VERSION};
