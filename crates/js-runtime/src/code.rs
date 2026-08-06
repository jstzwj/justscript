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

/// Opaque runtime identity for a Module Record *instance* — assigned once each
/// time a module is instantiated (each `run_module` graph), stable for the
/// engine's lifetime. Two instantiations of the SAME bytecode get DISTINCT
/// `ModuleInstanceId`s even though they share a [`CodeId`]: the bytecode is one
/// immutable artifact, but each instantiation has its own Environment Record,
/// its own `import.meta`, its own top-level-await/suspend state.
///
/// This is the identity that module-instance-scoped state keys on. A
/// per-execution graph slot cannot serve that role — two unrelated executions
/// both have a module at slot 0 — so anything that must distinguish one
/// instantiation from another uses `ModuleInstanceId`.
///
/// `ModuleInstanceId` is **scoped to one engine** (allocated from the engine's
/// `PersistentVmState`). It is not globally unique across processes or engines.
///
/// # What it is — and is not
///
/// `ModuleInstanceId` identifies a *runtime Module Record instance*. It
/// deliberately does **not** encode:
///
/// - the bytecode (that is [`CodeId`]),
/// - the module-graph slot the instance currently occupies (a transient
///   addressing concern, kept on `CallFrame` as `graph_slot`, never on an
///   escape-capable struct),
/// - a realm.
///
/// Identity-bearing structs that escape a single execution (`JsFunction`,
/// `GeneratorState`, `ConstructorIdentity`) carry `Option<ModuleInstanceId>`:
/// `None` for Script/eval-defined values (no Module Record), `Some(id)` for
/// values born inside a module instance. The graph-slot ↔ instance-id mapping
/// for the *current* execution lives on the `Interpreter`.
///
/// This type deliberately has **no `Default`** and **no public `NULL`**: the
/// absence of an instance is `Option::None`, not a zero id.
///
/// This type lives in the runtime crate (alongside `CodeId`) so the
/// identity-bearing structs can carry it without depending on the bytecode or
/// engine crate. The allocator lives in `js_vm::persistent`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct ModuleInstanceId(std::num::NonZeroU64);

impl ModuleInstanceId {
    /// Reconstruct an id from its raw counter value, or `None` for `0`.
    ///
    /// The inner value is a `NonZeroU64`, so a zero id is unrepresentable at
    /// the type level: `from_raw(0)` returns `None` rather than constructing a
    /// sentinel. The allocator (the only legitimate caller) never passes `0`
    /// (it starts counting at 1 via checked allocation). Escape-capable structs
    /// represent "no instance" with `Option::<ModuleInstanceId>::None`, NOT a
    /// zero id.
    ///
    /// Intentionally `#[doc(hidden)]`: only the allocator in
    /// `js_vm::persistent` builds ids. Do not call this to forge ids elsewhere.
    #[doc(hidden)]
    pub const fn from_raw(raw: u64) -> Option<ModuleInstanceId> {
        match std::num::NonZeroU64::new(raw) {
            Some(value) => Some(ModuleInstanceId(value)),
            None => None,
        }
    }
}

/// Opaque runtime identity for a *realm* — assigned once when a realm is
/// created, stable for the engine's lifetime. A realm owns its global
/// environment, global object, and intrinsic prototypes; anything that is
/// per-realm — most notably the GetTemplateObject cache (ECMA-262 13.2.8.5:
/// the frozen template object for a call site is shared within ONE realm but
/// MUST NOT leak across realms) — keys on `RealmId`.
///
/// `RealmId` is **scoped to one engine** (allocated from the engine's
/// `PersistentVmState`). It is not globally unique across processes or engines.
///
/// # What it is — and is not
///
/// `RealmId` identifies a *realm*. It deliberately does **not** encode:
///
/// - the bytecode (that is [`CodeId`]),
/// - a Module Record instance (that is [`ModuleInstanceId`]),
/// - a private brand (that is engine/agent identity, allocated independently),
/// - an `import.meta` cache key (that is `ModuleInstanceId` alone).
///
/// Two realms compiled from the SAME source and registered under the SAME
/// [`CodeId`] are still DISTINCT realms: a tagged template at the same
/// `(CodeId, function_id, site)` MUST yield a different frozen object in each
/// realm. The template cache therefore keys on `(RealmId, CodeId, function_id,
/// site)` — drop `RealmId` and the two realms would silently share one template
/// object (a spec violation and a cross-realm leak).
///
/// This type deliberately has **no `Default`** and **no public `NULL`**: a
/// realm always has a real id (minted by the engine at realm creation), and the
/// absence of a realm is not representable (every execution has exactly one
/// current realm).
///
/// This type lives in the runtime crate (alongside `CodeId` /
/// `ModuleInstanceId`) so `Realm` can carry it without depending on the
/// bytecode or engine crate. The allocator lives in `js_vm::persistent`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct RealmId(std::num::NonZeroU64);

impl RealmId {
    /// Reconstruct an id from its raw counter value, or `None` for `0`.
    ///
    /// The inner value is a `NonZeroU64`, so a zero id is unrepresentable at
    /// the type level: `from_raw(0)` returns `None`. The allocator (the only
    /// legitimate caller) never passes `0` (it starts counting at 1 via
    /// checked allocation).
    ///
    /// Intentionally `#[doc(hidden)]`: only the allocator in
    /// `js_vm::persistent` builds ids. Do not call this to forge ids elsewhere.
    #[doc(hidden)]
    pub const fn from_raw(raw: u64) -> Option<RealmId> {
        match std::num::NonZeroU64::new(raw) {
            Some(value) => Some(RealmId(value)),
            None => None,
        }
    }
}
