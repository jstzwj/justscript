//! Opaque, store-scoped identifier for a piece of bytecode registered with the
//! engine's `CodeStore` (see `js_vm::persistent`).
//!
//! Function identity — which bytecode a function value resolves to — must
//! outlive the execution that created it: a function declared in one
//! Script/Module/eval has to stay callable after that execution ends, with its
//! bytecode retained by the engine. A per-execution graph index cannot serve
//! that role (two unrelated executions both have a module at index 0), so
//! bytecode identity uses [`CodeId`] — assigned once at registration, stable
//! for the engine's lifetime, shared across every `Interpreter` the engine
//! creates.
//!
//! `CodeId` is **scoped to one `CodeStore`** (and thus one engine). It is not
//! globally unique across processes or engines.
//!
//! # What `CodeId` is — and is not
//!
//! `CodeId` identifies a *piece of immutable bytecode* (a compiled module).
//! It deliberately does **not** encode:
//!
//! - the module-graph slot the bytecode currently occupies,
//! - a Module Record or module instance,
//! - a realm,
//! - an `import.meta` cache key.
//!
//! The same bytecode may be instantiated under different Module Records or in
//! different realms; those runtime-instance concerns carry a separate identity,
//! and the caches keyed on them use richer keys (see `js_vm::persistent`).
//! `CodeId` exists purely so a function value resolved in a later execution
//! still finds the right bytecode.
//!
//! This type lives in the runtime crate (alongside `JsFunction` /
//! `GeneratorState` / `ConstructorIdentity`) so those identity-bearing structs
//! can carry a `CodeId` without the runtime crate depending on the bytecode
//! crate. The actual bytecode registry lives in `js_vm::persistent`.

/// Opaque bytecode identity. The inner counter is intentionally private: new
/// ids are minted only by `CodeStore::register`, under checked allocation.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Default)]
pub struct CodeId(u64);

impl CodeId {
    /// Sentinel for "no bytecode registered". Used only while a function/state
    /// is under construction before its defining module is registered; real ids
    /// are always non-zero (the store starts allocating at 1).
    pub const NULL: CodeId = CodeId(0);

    /// `true` for the [`NULL`](Self::NULL) sentinel.
    pub const fn is_null(&self) -> bool {
        self.0 == 0
    }

    /// Reconstruct an id from its raw counter value.
    ///
    /// Intentionally `#[doc(hidden)]`: only `CodeStore` (which lives in a
    /// different crate) needs to build ids, and it does so via checked
    /// allocation. Do not call this to forge ids elsewhere.
    #[doc(hidden)]
    pub const fn from_raw(raw: u64) -> CodeId {
        CodeId(raw)
    }
}
