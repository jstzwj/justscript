//! Translate a verified register function into target-specific Cranelift IR.
//! Function zero is the module entry. Positive indices match LdaFunction.

mod emit;

use cranelift_codegen::{ir, isa::TargetIsa, verify_function};
use js_bytecode::{verify_module, BytecodeFunction, BytecodeModule, Opcode, VerifyError};
use js_syntax::{Loc, Span};
use std::fmt;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Support {
    /// Native control flow, register operations or a guarded fast path.
    Native,
    /// Probe a site-local property cache before generic VM execution.
    Cached,
    /// Execute exactly this bytecode instruction in the active VM frame.
    Runtime,
    Unsupported,
}

/// The admission policy for the shared lowering. Every new opcode must be classified explicitly.
pub fn support(op: Opcode) -> Support {
    use Opcode::*;
    match op {
        Nop
        | Call
        | CallMethod
        | CallDirectEval
        | CallDirectEvalWithArgumentList
        | CallWithArgumentList
        | CallMethodWithArgumentList
        | New
        | NewWithArgumentList
        | CallSuper
        | CallSuperWithArgumentList
        | Mov
        | LdaLocal
        | StaLocal
        | LdaConst
        | LdaTrue
        | LdaFalse
        | LdaUndefined
        | LdaNull
        | BitAnd
        | BitOr
        | BitXor
        | BitNot
        | Shl
        | Shr
        | Ushr
        | Add
        | Sub
        | Mul
        | Div
        | Neg
        | Pos
        | Inc
        | Dec
        | ToNumeric
        | Eq
        | StrictEq
        | Lt
        | Le
        | Gt
        | Ge
        | Jump
        | JumpIfTrue
        | JumpIfFalse
        | JumpIfNullish
        | Return
        | FinallyEnd
        | AbruptJump
        | Yield
        | YieldStar
        | Await
        | AsyncGeneratorAwaitReturn
        | AsyncIterClose
        | DisposeResources => Support::Native,

        GetNamedProp | SetNamedProp | SetNamedPropStrict | GetProp | SetProp | SetPropStrict
        | GetMemberRef => Support::Cached,

        NewRegex
        | GetTemplateObject
        | EnterDisposableScope
        | AddDisposableResource
        | EnterWith
        | LeaveWith
        | GetName
        | GetNameForCall
        | SetName
        | SetNameStrict
        | TypeofName
        | DeleteName
        | DeleteGlobal
        | GetIterator
        | IterNext
        | IterStep
        | IterValue
        | IterCollect
        | IterClose
        | GetAsyncIterator
        | AsyncIterNext
        | AsyncIterComplete
        | AsyncIterValue
        | RequireObjectCoercible
        | ObjectKeys
        | LdaRestArgs
        | LdaUpvalue
        | StaUpvalue
        | InitUpvalue
        | TryBegin
        | TryEnd
        | FinallyBegin
        | Throw
        | ThrowCallTarget
        | LdaNewTarget
        | LdaSuperBase
        | PrepareSuperCall
        | GetSuperProp
        | SetSuperProp
        | DeleteSuperProp
        | DefineMethod
        | DefineGetter
        | DefineSetter
        | SetClassHeritage
        | SetClassInstanceInitializer
        | DefineClassFieldKey
        | LoadClassFieldKey
        | ActivateClassPrivateEnvironment
        | DeactivateClassPrivateEnvironment
        | GetPrivate
        | SetPrivate
        | DefinePrivate
        | DefinePrivateMethod
        | DefinePrivateGetter
        | DefinePrivateSetter
        | DefinePrivateMethodTemplate
        | DefinePrivateGetterTemplate
        | DefinePrivateSetterTemplate
        | PrivateIn
        | Instanceof
        | PrepareNameRef
        | PrepareNameRefStrict
        | GetNameRef
        | PutNameRef
        | GetImportMeta
        | DynamicImport
        | DynamicImportSource
        | DynamicImportDefer
        | NewObject
        | DefineDataProperty
        | DefineObjectPropertyNamed
        | DefineObjectPropertyComputed
        | DefineObjectMethod
        | DefineObjectGetter
        | DefineObjectSetter
        | SetObjectPrototype
        | NewArray
        | AppendArrayLiteral
        | ArrayPush
        | ArrayExtend
        | CopyDataProperties
        | In
        | DeleteProp
        | DeletePropStrict
        | DeleteNamedProp
        | DeleteNamedPropStrict
        | PrepareMemberRef
        | LdaRefKey
        | LdaThis
        | LdaFunction
        | SetFunctionName
        | InitLocal
        | RenewLocal
        | SetCompletionValue
        | SetCompletionUndefined
        | LoadCompletionValue
        | Mod
        | Exp
        | Not
        | Typeof
        | Void
        | NullishCoal
        | ToString
        | GetGlobal
        | SetGlobal
        | GetGlobalObject
        | SetGlobalObject
        | GetGlobalLexical
        | SetGlobalLexical
        | InitGlobalLexical
        | TypeofGlobal => Support::Runtime,
    }
}

#[derive(Debug)]
pub struct LoweredFunction {
    pub index: usize,
    pub name: String,
    pub param_count: u16,
    pub ir: ir::Function,
}

#[derive(Debug)]
pub struct Site {
    pub index: usize,
    pub function: String,
    pub pc: Option<usize>,
    pub span: Span,
    pub source: Option<(String, Loc)>,
}

impl fmt::Display for Site {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "function {} ({})", self.index, self.function)?;
        if let Some(pc) = self.pc {
            write!(f, " pc {pc}")?;
        }
        if let Some((name, loc)) = &self.source {
            write!(f, " at {name}:{}:{}", loc.line, loc.column)
        } else {
            write!(f, " at bytes {}..{}", self.span.start.0, self.span.end.0)
        }
    }
}

#[derive(Debug)]
pub enum LowerError {
    InvalidBytecode {
        site: Site,
        errors: Vec<VerifyError>,
    },
    MissingFunction(usize),
    Unsupported {
        site: Site,
        opcode: Opcode,
    },
    InvalidIr {
        site: Site,
        message: String,
    },
}

impl LowerError {
    pub fn site(&self) -> Option<&Site> {
        match self {
            Self::InvalidBytecode { site, .. }
            | Self::Unsupported { site, .. }
            | Self::InvalidIr { site, .. } => Some(site),
            Self::MissingFunction(_) => None,
        }
    }
}

impl fmt::Display for LowerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidBytecode { site, errors } => {
                write!(f, "{site}: invalid bytecode: {}", errors[0].message)
            }
            Self::MissingFunction(i) => write!(f, "missing bytecode function {i}"),
            Self::Unsupported { site, opcode } => {
                write!(f, "{site}: lowering for {opcode:?} is not implemented")
            }
            Self::InvalidIr { site, message } => {
                write!(f, "{site}: invalid Cranelift IR: {message}")
            }
        }
    }
}

impl std::error::Error for LowerError {}

fn function(module: &BytecodeModule, index: usize) -> Option<&BytecodeFunction> {
    match index {
        0 => Some(&module.main),
        i => module.functions.get(i - 1),
    }
}

fn site(module: &BytecodeModule, index: usize, pc: Option<usize>) -> Site {
    let func = function(module, index).expect("verifier and lowering use module indices");
    let span = pc
        .and_then(|p| func.source_map.get(p))
        .copied()
        .unwrap_or(func.span);
    Site {
        index,
        function: func.name.clone(),
        pc,
        span,
        source: module
            .source
            .as_ref()
            .map(|s| (s.name.clone(), s.loc(span.start))),
    }
}

/// Verify the whole module before inspecting any operand, even if only one
/// function was selected. Return only IR accepted by the target verifier.
pub fn lower_function(
    module: &BytecodeModule,
    index: usize,
    isa: &dyn TargetIsa,
) -> Result<LoweredFunction, LowerError> {
    verify(module)?;
    lower_verified(module, index, isa, &[], Backend::Plain)
}

#[derive(Clone, Copy)]
pub(crate) struct Imported<'a> {
    pub local: usize,
    pub module: &'a BytecodeModule,
    pub index: u32,
    pub slot: u32,
}

pub(crate) fn verify(module: &BytecodeModule) -> Result<(), LowerError> {
    verify_module(module).map_err(|errors| LowerError::InvalidBytecode {
        site: site(module, errors[0].function, errors[0].pc),
        errors,
    })
}

/// AOT compiles every body of the same immutable module after the first
/// lowering has verified all operand indices and source maps.
pub(crate) enum Backend<'a> {
    Plain,
    #[cfg(feature = "jit")]
    Jit(&'a mut Vec<crate::region::Region>),
    Linked(&'a [usize]),
}

pub(crate) fn lower_verified(
    module: &BytecodeModule,
    index: usize,
    isa: &dyn TargetIsa,
    imports: &[Imported<'_>],
    backend: Backend<'_>,
) -> Result<LoweredFunction, LowerError> {
    let func = function(module, index).ok_or(LowerError::MissingFunction(index))?;
    for (pc, ins) in func.code.iter().enumerate() {
        if support(ins.op) == Support::Unsupported {
            return Err(LowerError::Unsupported {
                site: site(module, index, Some(pc)),
                opcode: ins.op,
            });
        }
    }
    let ir = emit::translate(module, func, index, isa, imports, backend);
    verify_function(&ir, isa).map_err(|errors| LowerError::InvalidIr {
        site: site(module, index, None),
        message: errors.to_string(),
    })?;
    Ok(LoweredFunction {
        index,
        name: func.name.clone(),
        param_count: func.param_count,
        ir,
    })
}
