//! The opcode set.
//!
//! Stack-based with explicit local slots, modeled loosely on V8/Lua: operands
//! pull from / push to the operand stack, and named locals are accessed by a
//! 16-bit slot index. Each opcode lowers to a short Cranelift sequence.

use js_syntax::ast::op::{BinOp, UnaryOp};

/// A single instruction: an [`Opcode`] plus a 16-bit immediate operand.
///
/// Immediates are interpreted per-opcode: slot index, constant-pool index,
/// jump target (instruction index), or argument count.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct Instruction {
    pub op: Opcode,
    pub operand: u16,
}

impl Instruction {
    pub const fn new(op: Opcode, operand: u16) -> Instruction {
        Instruction { op, operand }
    }
    pub const fn bare(op: Opcode) -> Instruction {
        Instruction { op, operand: 0 }
    }
}

/// The opcode set.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum Opcode {
    // --- stack / locals -------------------------------------------------
    /// Push constant pool entry `operand` onto the stack.
    LdaConst,
    /// Load local slot `operand` and push it.
    LdaLocal,
    /// Create a fresh Array from the current invocation's arguments beginning
    /// at index `operand` and push it. Used by BindingRestElement in formal
    /// parameters; the original argument list remains available to the
    /// independent `arguments` exotic object.
    LdaRestArgs,
    /// Pop and store into local slot `operand`.
    StaLocal,
    /// Pop the top of the stack (discard).
    Pop,
    /// Pop an expression-statement value into the frame's ECMAScript
    /// Completion Record register.
    SetCompletionValue,
    /// Set the frame's Completion Record value to `undefined`.
    SetCompletionUndefined,
    /// Push the current Completion Record value, substituting `undefined` for
    /// the spec's empty value.
    LoadCompletionValue,
    /// Duplicate the top of the operand stack.
    Dup,
    /// Swap the top two operands.
    Swap,
    /// `undefined`
    LdaUndefined,
    /// `null`
    LdaNull,
    LdaTrue,
    LdaFalse,
    /// Push a function value (function-table index `operand`).
    LdaFunction,
    /// Apply SetFunctionName to the value on top using string constant `operand`.
    SetFunctionName,
    /// Stack `[superclass, class]` -> `[class]` and records class heritage.
    SetClassHeritage,
    /// Stack `[class, initializer]` -> `[class]`; records instance field work.
    SetClassInstanceInitializer,
    /// Stack `[class, key]` -> `[class]`; append a definition-time computed key.
    DefineClassFieldKey,
    /// Load computed class element key `operand` captured during definition.
    LoadClassFieldKey,
    /// Make the class value on top's private environment active in this frame.
    ActivateClassPrivateEnvironment,
    /// Restore the private environment active before class evaluation.
    DeactivateClassPrivateEnvironment,
    /// Push the current `this` binding.
    LdaThis,
    /// Push the current function Environment Record's [[NewTarget]], or
    /// `undefined` for an ordinary call. Arrow frames carry the lexical value.
    LdaNewTarget,
    /// Snapshot the active method's super base (`[[HomeObject]].[[Prototype]]`).
    /// Emitted after evaluating a computed key but before `ToPropertyKey`.
    LdaSuperBase,
    /// Load captured upvalue slot `operand` and push it.
    LdaUpvalue,
    /// Pop and store into captured upvalue slot `operand`.
    StaUpvalue,
    /// InitializeBinding for a local slot: pop a value and write it into a
    /// not-yet-initialized (TDZ) binding. The only path that finalizes a
    /// `let`/`const` initializer or a fresh lexical declaration. Rejects an
    /// already-initialized binding (re-initialization is a compile error).
    InitLocal,
    /// InitializeBinding for a captured upvalue slot. Same semantics as
    /// [`InitLocal`] but resolved through the closure's upvalue table.
    InitUpvalue,
    /// Mint a fresh binding cell for local slot `operand` (low 14 bits),
    /// replacing whatever cell the slot currently holds. The high two bits of
    /// `operand` carry the [`BindingKind`](crate::local::BindingKind) u8 so the
    /// runtime knows whether to start the new cell in the TDZ (`Let`/`Const`)
    /// or already initialized to `undefined` (`Var`/`Parameter` — currently
    /// unused by the compiler but honored if emitted).
    ///
    /// This realizes per-block and per-iteration *fresh binding* without
    /// changing the compile-time slot model: the slot index is a stable
    /// position, but the cell occupying it at runtime is swapped. Any closure
    /// that already captured the previous cell keeps holding it (a `Cell` is a
    /// shared `Rc`), which is exactly the ECMAScript "fresh binding per
    /// iteration" semantics for `for`/`for-in`/`for-of` with `let`.
    /// A `let`/`const` declarator emits `RenewLocal` immediately before its
    /// `InitLocal`/`InitUpvalue` so the second declaration of the same name in
    /// a sibling block (or a later loop iteration) initializes a brand-new
    /// cell instead of colliding with the frozen one-shot `Cell::initialize`.
    RenewLocal,
    /// Pop an object and push an object Environment Record for `with`.
    EnterWith,
    /// Pop the innermost object Environment Record.
    LeaveWith,

    // --- arithmetic / binary (operands popped, result pushed) -----------
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Exp,
    // `++`/`--` (§13.4.3 prefix / §13.4.4 postfix). `ToNumeric` converts the
    // operand (object → valueOf, exactly once) and is emitted by `compile_update`
    // right after the target load — BEFORE the postfix `Dup`, so the postfix
    // "old value" is the converted primitive (1n), not the raw object. `Inc`/
    // `Dec` are then a pure ±1/±1n delta (BigInt unit is 1n, §13.4.3/§13.4.4):
    // they must NOT re-run ToNumeric, which would call valueOf a second time.
    ToNumeric,
    /// ECMAScript ToString: object operands use ToPrimitive with the String
    /// hint before primitive conversion. Template substitutions use this
    /// instead of `Add`, whose Default hint has different observable order.
    ToString,
    Inc,
    Dec,
    // comparison
    Eq,
    StrictEq,
    Lt,
    Le,
    Gt,
    Ge,
    // bitwise
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    Ushr,
    /// ECMAScript `in`: tests a property key against an object and its
    /// prototype chain. Throws when the right operand is not an object.
    In,
    // logical short-circuit (handled specially in the interp/codegen)
    LogicalAnd,
    LogicalOr,
    NullishCoal,

    // --- unary ----------------------------------------------------------
    Neg,
    Pos,
    Not,
    BitNot,
    Typeof,
    /// Evaluate the operand for side effects and produce `undefined`.
    Void,

    // --- control flow ---------------------------------------------------
    /// Unconditional jump to instruction index `operand`.
    Jump,
    /// A `break`/`continue` jump that may have to cross a source `finally`.
    AbruptJump,
    /// Pop; jump if falsy.
    JumpIfFalse,
    /// Pop; jump if truthy.
    JumpIfTrue,
    /// Pop; jump if null or undefined.
    JumpIfNullish,
    /// `return` (pops the return value if any; pushes undefined otherwise).
    Return,
    /// `yield` (generator): pop the yielded value, suspend the frame, push the
    /// value passed to the next `.next(v)` onto resumption.
    Yield,
    /// Delegate to a sync or async iterator. The VM retains the iterator record
    /// across suspension and forwards next/throw/return completions.
    YieldStar,
    /// `await`: perform Promise resolution and suspend a top-level module;
    /// resumption pushes the fulfillment or throws the rejection reason.
    Await,
    /// Await an explicit `return` expression in an async generator before the
    /// subsequent `Return` consumes the settled value. This uses the async
    /// generator request continuation, not an ordinary async-function frame.
    AsyncGeneratorAwaitReturn,
    /// `throw expr` (pops a value): raise it as an exception.
    Throw,
    /// Annex B web-compat: a `CallExpression` used as an assignment/update
    /// target or a for-in/of head (`f() = 1`, `f()++`, `for (f() in o)`).
    /// The compiler evaluates the call first (for its side effects — the
    /// callee DOES run); this opcode then raises `ReferenceError`. It does
    /// NOT pop an operand: the compiler discards the call's value itself.
    ThrowCallTarget,
    /// Push an exception handler (catch_pc + finally_pc from the function's
    /// handler table at index `operand`).
    TryBegin,
    /// Pop the innermost exception handler (normal exit of a protected region).
    TryEnd,
    /// End of a `finally` block: consume the pending completion — re-raise a
    /// `Throw`, finish a `Return`, or continue normally when none is set.
    FinallyEnd,
    /// Pop an iterable; push an iterator over it (generator→itself;
    /// array/string→an array-iterator object).
    GetIterator,
    /// Pop an iterator; step it once, leaving an iterator-result `{value, done}`
    /// on the stack. For generators this drives a `.next()` (the result lands
    /// when the generator yields/returns).
    IterNext,
    /// IteratorStep. Pop an iterator record; if `[[Done]]` is already true push
    /// `false` without calling `next`. Otherwise call the next method, validate
    /// the result is an object, observe `result.done` (Get), set `[[Done]]` when
    /// true, and push the result object — or `false` when done. The compiler
    /// branches on this value (`JumpIfFalse`): `false` is exhausted, an object
    /// is a live iterator result.
    IterStep,
    /// IteratorValue. Stack `[iterRecord, result]` -> `[value]`. Reads
    /// `result.value` via an observable Get. Carries the iterator record so an
    /// abrupt completion from the `value` getter can mark `[[Done]]` true,
    /// preventing a later close from invoking `return()` spuriously (the
    /// destructuring completion-record rules). Used only after `IterStep`
    /// returned a live result (never for elisions, which step but do not read
    /// value).
    IterValue,
    /// IteratorToList. Pop an iterator record and push a fresh current-realm
    /// Array containing every remaining value (steps to completion). Used by
    /// array-pattern rest (`[...rest]`).
    IterCollect,
    /// IteratorClose. Pop an iterator record and close it per the spec: when
    /// `[[Done]]` is false and a `return` method exists, call it (validating the
    /// return result is an object where required). Completion-aware — if the
    /// frame is already unwinding (an abrupt completion is pending), an error
    /// raised by `return` does not replace the original exception.
    IterClose,
    /// RequireObjectCoercible. `[value] -> [value]`; throws a TypeError when the
    /// value is `null` or `undefined`. Used at the entry of every object
    /// destructuring pattern (and its nested patterns) so that destructuring a
    /// nullish source raises rather than silently reading through prototypes.
    RequireObjectCoercible,
    /// `for await` GetIterator(async). `[iterable] -> [iterRecord]`. Prefers
    /// `Symbol.asyncIterator`; when absent, falls back to `Symbol.iterator` and
    /// wraps the sync iterator in a `%AsyncFromSyncIterator%` adapter (whose
    /// `.next()` returns the `AsyncFromSyncIteratorContinuation` promise), so the
    /// body observes a uniform async iterator.
    GetAsyncIterator,
    /// `for await` step — call `next`. `[iterRecord] -> [nextRaw]`. Drives
    /// `record.nextMethod(iterator)` and pushes the RAW result (a Promise for a
    /// native async iterator and for the async-from-sync wrapper alike). A
    /// synchronous throw from `next()` marks `[[Done]]` and propagates
    /// (close-skip, matching sync). The caller emits a separate `Await` so the
    /// suspension goes through the Promise job queue even when the value is
    /// already settled.
    AsyncIterNext,
    /// `for await` validate + read `done`. `[iterRecord, result] -> [result |
    /// false]`. Validates the (awaited) `next()` result is an object (mark done
    /// + TypeError otherwise, close-skip), then observes `result.done` via Get;
    /// when truthy marks `[[Done]]` and pushes `false`, otherwise pushes the
    /// result object. Mirrors sync `IterStep`'s output so the compiler branches
    /// identically.
    AsyncIterComplete,
    /// `for await` read `value`. `[iterRecord, result] -> [value]`. Reads
    /// `result.value` via an observable Get; an abrupt value getter marks
    /// `[[Done]]` true before propagating (matching sync `IterValue`). The value
    /// is already unwrapped for an async-from-sync iterator (the wrapper's
    /// continuation awaited it), so no extra unwrap opcode follows.
    AsyncIterValue,
    /// `for await` AsyncIteratorClose. `[iterRecord] -> []`. Completion-aware:
    /// when a `return` method exists it is called and its result AWAITED (the
    /// opcode suspends and replays on resume), then validated as an object —
    /// unless the frame is already unwinding (a throw completion is pending), in
    /// which case any error from `return()` is suppressed so the original
    /// completion wins. A missing/non-callable `return` is a no-op.
    AsyncIterClose,
    /// Push the cached frozen template object for function-local site operand.
    GetTemplateObject,
    /// Push the active Module Record's cached import.meta object.
    GetImportMeta,

    // --- objects / calls ------------------------------------------------
    /// Create a fresh object and push it.
    NewObject,
    /// Create an array with `operand` elements popped from the stack.
    NewArray,
    /// `callee`, pop `operand` args, push result.
    Call,
    /// Call an IdentifierReference named `eval`. The VM performs direct-eval
    /// semantics only when the resolved callee is the realm's intrinsic eval;
    /// a shadowed binding is invoked as an ordinary function.
    CallDirectEval,
    /// Method call: stack `[obj, fn, args...]`, `this` = obj.
    CallMethod,
    /// Dynamic argument-list variants consume a freshly built Array rather
    /// than a fixed number of stack operands.
    CallWithArgumentList,
    CallDirectEvalWithArgumentList,
    CallMethodWithArgumentList,
    /// `new` call with `operand` args.
    New,
    NewWithArgumentList,
    /// Call the current derived constructor's superclass. `u16::MAX` forwards
    /// all arguments from a synthesized default constructor.
    CallSuper,
    CallSuperWithArgumentList,
    /// Capture `[newTarget, superConstructor]` before evaluating a SuperCall's
    /// argument list. `CallSuper*` consumes these after argument evaluation.
    PrepareSuperCall,
    /// Set a captured super Reference. Stack:
    /// `[value, base, receiver, key] -> []`.
    SetSuperProp,
    /// Read a captured super Reference. Stack:
    /// `[base, receiver, key] -> [value]`. The converted key is written back to
    /// local slot `operand`, so a following `SetSuperProp` reuses it.
    GetSuperProp,
    /// Pop object + key, push the property.
    GetProp,
    /// Pop value + key + object.
    SetProp,
    /// `SetProp` with the Reference's strict bit forced true.
    SetPropStrict,
    /// Compound member read (`a[p] op= ...`, `a[p]++`, `a[p] &&= ...`): pop
    /// object + key, null-check the base, ToPropertyKey the key ONCE (writing
    /// the converted key back into the local slot named by the operand), then
    /// push the current property value. A later `SetProp` reuses that converted
    /// key (ToPropertyKey is idempotent on an already-converted key), so user
    /// conversion runs exactly once across the get+set.
    GetMemberRef,
    /// Resolve a member Reference's key without reading or writing: pop key,
    /// null-check the base (still on the stack below it), ToPropertyKey the key
    /// ONCE and stash the converted key into the operand local slot. The base is
    /// left on the stack for a later `SetProp`/`GetProp` to consume. Used by
    /// computed property names in object literals, where spec orders the key's
    /// ToPropertyKey ahead of the value (§13.2.5.5).
    PrepareMemberRef,
    /// Define a public class field (`enumerable: true`).
    DefineDataProperty,
    /// Define an object-literal property value that may need SetFunctionName:
    /// when the value is an anonymous function/class/arrow, name it after the
    /// property key (string directly, Symbol as `[desc]`). Stack `[obj, value,
    /// key]`. Enumeration matches DefineDataProperty (enumerable: true).
    DefineObjectPropertyNamed,
    /// Define a public class method (`enumerable: false`).
    DefineMethod,
    /// Define an object-literal method (`enumerable: true`) and install its
    /// `[[HomeObject]]` for `super` property references.
    DefineObjectMethod,
    /// Object-literal ProtoSetterDefinition: stack `[target, proto] -> []`.
    /// The compiler retains the literal result below `target`. Object/null
    /// values replace `[[Prototype]]`; primitives are ignored.
    SetObjectPrototype,
    /// Define an accessor. Stack input is `[function, object, key]`.
    DefineGetter,
    DefineSetter,
    DefineObjectGetter,
    DefineObjectSetter,
    /// Private element operations. `operand` identifies a class-local private
    /// name whose runtime brand is captured by the executing closure.
    GetPrivate,
    SetPrivate,
    DefinePrivate,
    DefinePrivateMethod,
    DefinePrivateGetter,
    DefinePrivateSetter,
    DefinePrivateMethodTemplate,
    DefinePrivateGetterTemplate,
    DefinePrivateSetterTemplate,
    PrivateIn,
    /// Stack `[target, source, excluded]` -> `[target]`, copying enumerable own
    /// properties not in `excluded` (an Array of already-selected Property Keys,
    /// compared by SameValue). Object spread passes an empty exclusion array;
    /// object rest passes the keys destructured so far, in source order.
    CopyDataProperties,
    /// Delete an own property. Stack input is `[object, key]`; pushes a bool.
    DeleteProp,
    /// `DeleteProp` with the Reference's strict bit forced true.
    DeletePropStrict,
    /// Evaluate and reject deletion of a super property Reference.
    DeleteSuperProp,
    /// Delete an unqualified global reference named by a string constant.
    DeleteGlobal,
    /// `a instanceof B`: pop B, pop a, push boolean.
    Instanceof,
    /// Create a RegExp object from constant `operand` (pattern + "\0" + flags).
    NewRegex,
    /// Push the named global `operand` (constant index).
    GetGlobal,
    /// Load a name which this bytecode's GlobalDeclarationInstantiation
    /// created in the global Object Record. The VM may take the stable own-data
    /// property fast path, but must fall back to ordinary [[Get]] if user code
    /// changes the descriptor.
    GetGlobalObject,
    /// Apply `typeof` to a named global reference. Unlike `GetGlobal`, an
    /// unresolvable reference produces the string `"undefined"`.
    TypeofGlobal,
    /// Set the named global `operand`.
    SetGlobal,
    /// Store a name known to belong to this bytecode's global Object Record.
    /// Existing own writable data properties use the direct slot path;
    /// accessors and other mutations fall back to ordinary [[Set]].
    SetGlobalObject,
    /// Push a top-level lexical (`let`/`const`/`class`) binding named by the
    /// string constant `operand` from the GlobalEnvironmentRecord's Declarative
    /// sub-record (`realm.global_lexical`). Unlike `GetGlobal`, this NEVER
    /// consults the global object or the intrinsics cache — a top-level
    /// lexical is not a `globalThis` property. A TDZ cell surfaces
    /// `ReferenceError` through the cell's `get`.
    GetGlobalLexical,
    /// SetMutableBinding on a top-level lexical binding: `let` accepts the
    /// write, `const` rejects with `TypeError`, a TDZ cell rejects with
    /// `ReferenceError`.
    SetGlobalLexical,
    /// InitializeBinding (one-shot) on a top-level lexical binding — finalizes
    /// a `let`/`const`/`class` initializer. Routes through `Cell::initialize` so
    /// `const` accepts exactly one write at the declaration site (and a second
    /// initializer, which would indicate a slot-reuse bug, is rejected).
    InitGlobalLexical,
    /// Resolve a name through active object Environment Records, then through
    /// the statically known local/upvalue/global fallback.
    GetName,
    /// Resolve an identifier used as a CallExpression callee. Pushes
    /// `[thisValue, function]`: an Object Environment Record contributes its
    /// `WithBaseObject()` as `thisValue`; every other Environment Record uses
    /// `undefined`. This preserves the Reference through call evaluation.
    GetNameForCall,
    SetName,
    /// `SetName` with the Reference's strict bit forced true.
    SetNameStrict,
    /// Resolve an identifier Reference once and retain its Environment Record
    /// in the frame entry keyed by local `operand`. The identifier name is
    /// popped from the stack. `GetNameRef` and `PutNameRef` reuse that exact
    /// Reference across RHS side effects and suspension.
    PrepareNameRef,
    /// Retain an identifier Reference with its strict bit forced true.
    PrepareNameRefStrict,
    GetNameRef,
    PutNameRef,
    TypeofName,
    DeleteName,
    /// Pop import options and a module specifier, then push the host's
    /// dynamic-import Promise. The three opcodes preserve the ModuleRequest
    /// phase for both literal and runtime specifiers.
    DynamicImport,
    DynamicImportSource,
    DynamicImportDefer,

    // --- bookkeeping ----------------------------------------------------
    /// No-op / padding.
    Nop,
    /// Pop an object/array; push a fresh array of its enumerable own key
    /// strings (numeric indices for arrays). Used by `for-in`.
    ObjectKeys,
    /// Stack `[arr, value]` → `[arr]`: append `value` to the array.
    ArrayPush,
    /// Stack `[arr, src]` → `[arr]`: append every element of `src` to `arr`.
    ArrayExtend,

    // --- explicit resource management (using / await using) ------------
    /// Push a fresh empty [`DisposableScope`] onto the frame's disposable-scope
    /// stack. Emitted at the start of any statement list that may contain a
    /// `using`/`await using` declaration (block, function body, module body,
    /// loop body). `DisposeResources` pops it at scope exit.
    EnterDisposableScope,
    /// Stack `[value]` → `[value]`: record the value on top as a disposable
    /// resource in the innermost [`DisposableScope`], reading its dispose
    /// method via `GetDisposeMethod` (sync: `@@dispose`; async:
    /// `@@asyncDispose` then fallback `@@dispose`). `null`/`undefined` for a
    /// *sync* `using` records nothing; for *async* `await using` it still
    /// records a `kind: Async` resource with `method: undefined` so the scope
    /// performs an `Await(undefined)` on exit (per spec). Operand:
    /// `0` = sync (`using`), `1` = async (`await using`).
    AddDisposableResource,
    /// Dispose the innermost [`DisposableScope`] in LIFO order and pop it.
    /// Each resource's dispose method is called; a `kind: Async` resource
    /// performs `Await(result)` before the next resource (may suspend). If a
    /// prior completion (throw/return/break/continue) is pending, it is
    /// preserved and re-raised afterwards. Errors are aggregated into
    /// `%SuppressedError%` when a disposal error coincides with an existing
    /// one.
    DisposeResources,
}

/// The meaning of [`Instruction::operand`] for an opcode.
///
/// Keeping this metadata beside the opcode list gives the verifier, debugger,
/// interpreter and future native backends one authoritative bytecode contract.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum OperandKind {
    None,
    Constant,
    Local,
    Upvalue,
    Function,
    JumpTarget,
    ArgumentCount,
    Handler,
    AbruptJump,
    ClassField,
    TemplateSite,
    /// `RenewLocal`: low 14 bits = local slot, high 2 bits = `BindingKind` u8.
    RenewLocal,
    /// `AddDisposableResource`: `0` = sync (`using`), `1` = async
    /// (`await using`).
    DisposeKind,
    /// `GetProp`/`SetProp`/`SetPropStrict`（阶段 9b）：属性 IC 槽位索引。
    /// 编译期为每个属性访问站点分配（[`crate::module::BytecodeFunction`]
    /// 的 `ic_slots` 计数与 `feedback` 向量）。
    Ic,
}

impl Opcode {
    pub const fn operand_kind(self) -> OperandKind {
        use OperandKind::*;
        match self {
            Opcode::LdaConst
            | Opcode::SetFunctionName
            | Opcode::NewRegex
            | Opcode::GetGlobal
            | Opcode::GetGlobalObject
            | Opcode::TypeofGlobal
            | Opcode::SetGlobal
            | Opcode::SetGlobalObject
            | Opcode::GetGlobalLexical
            | Opcode::SetGlobalLexical
            | Opcode::InitGlobalLexical
            | Opcode::DeleteGlobal
            | Opcode::GetName
            | Opcode::GetNameForCall
            | Opcode::SetName
            | Opcode::SetNameStrict
            | Opcode::TypeofName
            | Opcode::DeleteName
            | Opcode::GetPrivate
            | Opcode::SetPrivate
            | Opcode::DefinePrivate
            | Opcode::DefinePrivateMethod
            | Opcode::DefinePrivateGetter
            | Opcode::DefinePrivateSetter
            | Opcode::DefinePrivateMethodTemplate
            | Opcode::DefinePrivateGetterTemplate
            | Opcode::DefinePrivateSetterTemplate
            | Opcode::PrivateIn => Constant,
            Opcode::LdaLocal | Opcode::StaLocal | Opcode::InitLocal => Local,
            Opcode::GetMemberRef
            | Opcode::PrepareMemberRef
            | Opcode::GetSuperProp
            | Opcode::PrepareNameRef
            | Opcode::PrepareNameRefStrict
            | Opcode::GetNameRef
            | Opcode::PutNameRef => Local,
            Opcode::LdaUpvalue | Opcode::StaUpvalue | Opcode::InitUpvalue => Upvalue,
            Opcode::LdaFunction => Function,
            Opcode::Jump | Opcode::JumpIfFalse | Opcode::JumpIfTrue | Opcode::JumpIfNullish => {
                JumpTarget
            }
            Opcode::AbruptJump => AbruptJump,
            Opcode::Call
            | Opcode::CallDirectEval
            | Opcode::CallMethod
            | Opcode::New
            | Opcode::CallSuper
            | Opcode::NewArray
            | Opcode::DynamicImport
            | Opcode::DynamicImportSource
            | Opcode::DynamicImportDefer
            | Opcode::LdaRestArgs => ArgumentCount,
            Opcode::TryBegin => Handler,
            Opcode::LoadClassFieldKey => ClassField,
            Opcode::GetTemplateObject => TemplateSite,
            Opcode::RenewLocal => RenewLocal,
            Opcode::AddDisposableResource => DisposeKind,
            Opcode::GetProp | Opcode::SetProp | Opcode::SetPropStrict => Ic,
            _ => None,
        }
    }

    /// Map a parsed [`BinOp`] to its lowering opcode, where possible.
    pub fn for_binop(op: BinOp) -> Opcode {
        use BinOp::*;
        match op {
            Add => Opcode::Add,
            Sub => Opcode::Sub,
            Mul => Opcode::Mul,
            Div => Opcode::Div,
            Mod => Opcode::Mod,
            Exp => Opcode::Exp,
            Eq => Opcode::Eq,
            NotEq => Opcode::Eq, // negated by caller
            StrictEq => Opcode::StrictEq,
            StrictNotEq => Opcode::StrictEq, // negated by caller
            Lt => Opcode::Lt,
            Gt => Opcode::Gt,
            Le => Opcode::Le,
            Ge => Opcode::Ge,
            And => Opcode::LogicalAnd,
            Or => Opcode::LogicalOr,
            NullishCoal => Opcode::NullishCoal,
            BitAnd => Opcode::BitAnd,
            BitOr => Opcode::BitOr,
            BitXor => Opcode::BitXor,
            Shl => Opcode::Shl,
            Shr => Opcode::Shr,
            Ushr => Opcode::Ushr,
            In => Opcode::In,
            Instanceof => Opcode::Instanceof,
        }
    }

    /// Map a parsed [`UnaryOp`] to its lowering opcode.
    pub fn for_unaryop(op: UnaryOp) -> Option<Opcode> {
        use UnaryOp::*;
        Some(match op {
            Neg => Opcode::Neg,
            Pos => Opcode::Pos,
            Not => Opcode::Not,
            BitNot => Opcode::BitNot,
            Typeof => Opcode::Typeof,
            Void => Opcode::Void,
            Delete => return None,
        })
    }
}

// ---- RenewLocal operand packing ---------------------------------------------

use crate::local::BindingKind;

/// Number of low bits of a `RenewLocal` operand reserved for the local slot
/// index. The remaining high bits carry the [`BindingKind`] discriminant.
pub const RENEW_LOCAL_SLOT_BITS: u32 = 14;
const RENEW_LOCAL_SLOT_MASK: u16 = (1u16 << RENEW_LOCAL_SLOT_BITS) - 1;

/// Pack a `(slot, kind)` pair into the single `u16` operand carried by
/// [`Opcode::RenewLocal`]. The inverse of [`decode_renew_local`].
pub const fn pack_renew_local(slot: u16, kind: BindingKind) -> u16 {
    let slot_part = slot & RENEW_LOCAL_SLOT_MASK;
    let kind_part = (kind.as_u8() as u16) << RENEW_LOCAL_SLOT_BITS;
    slot_part | kind_part
}

/// Decode a `RenewLocal` operand back into `(slot, kind)`.
pub const fn decode_renew_local(operand: u16) -> (u16, BindingKind) {
    let slot = operand & RENEW_LOCAL_SLOT_MASK;
    let kind = BindingKind::from_u8((operand >> RENEW_LOCAL_SLOT_BITS) as u8);
    (slot, kind)
}
