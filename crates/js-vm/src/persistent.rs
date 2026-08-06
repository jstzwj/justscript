//! Engine-owned, execution-spanning VM state.
//!
//! The engine holds one `Rc<RefCell<PersistentVmState>>` and hands a clone to
//! every fresh `Interpreter`. This keeps bytecode (and the identity-bearing
//! caches that key on it) alive across `execute` / `run_module` calls, while
//! each interpreter still owns its own per-execution scheduling state (frames,
//! jobs, suspended modules, dynamic-import state). Function identity is
//! [`CodeId`](js_runtime::code::CodeId) — not a graph-local index — precisely
//! so a function created in one execution resolves its bytecode from this
//! store in a later execution (the fix for the harness "includes as
//! independent Scripts" limitation, where a helper defined by one Script must
//! be callable from the next Script/Module).
//!
//! # Scope of `CodeId` — what the store does and does not key
//!
//! `CodeId` identifies bytecode only. Caches that depend on runtime-instance
//! state are NOT keyed by `CodeId` alone, and migrate here in a later step
//! with their correct keys:
//!
//! - `import.meta` objects belong to a *Module Record / instance*. The same
//!   bytecode instantiated in two modules — or a single module re-evaluated —
//!   needs distinct `import.meta`; the key is the module instance, not the
//!   bytecode.
//! - tagged-template objects depend on the calling realm AND the call site.
//!   A correct key needs at least `(RealmId, CodeId, function_id, site)`;
//!   `CodeId` alone would collide across realms.
//! - the private-brand counter is engine/agent level; it does not key on
//!   `CodeId` at all.
//!
//! For now the store holds bytecode only.

use js_bytecode::BytecodeModule;
use js_runtime::code::{CodeId, ModuleInstanceId};
use js_runtime::value::Value;
use std::collections::HashMap;
use std::rc::Rc;

/// Returned when the store can no longer allocate a fresh id. Practically
/// unreachable (the id space is 64-bit), but allocation is checked so it never
/// silently overflows.
#[derive(Debug)]
pub struct CodeStoreError;

impl std::fmt::Display for CodeStoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "CodeStore id space exhausted")
    }
}

impl std::error::Error for CodeStoreError {}

/// Retained bytecode modules keyed by a stable, store-scoped [`CodeId`].
///
/// A module is registered exactly once (when its host finishes compiling it)
/// and the returned `CodeId` is what `JsFunction` / `GeneratorState` /
/// `ConstructorIdentity` carry. The `Rc<BytecodeModule>` stays alive here for
/// the rest of the engine's lifetime, so a function value resolved in a later
/// execution still finds valid bytecode.
#[derive(Default)]
pub struct CodeStore {
    next_id: u64,
    modules: HashMap<CodeId, Rc<BytecodeModule>>,
}

impl CodeStore {
    /// Register a compiled module and return its fresh id. The id space is
    /// checked; on (practically unreachable) exhaustion this returns
    /// [`CodeStoreError`] rather than wrapping the counter. Registering the
    /// same `Rc` twice yields two distinct ids; callers dedup externally if
    /// they need value-identity equality.
    pub fn register(&mut self, module: Rc<BytecodeModule>) -> Result<CodeId, CodeStoreError> {
        let next = self.next_id.checked_add(1).ok_or(CodeStoreError)?;
        self.next_id = next;
        let id = CodeId::from_raw(next);
        self.modules.insert(id, module);
        Ok(id)
    }

    /// Resolve a registered module by id, returning a *clone* of the handle.
    ///
    /// The internal borrow is released before this returns, so the caller may
    /// run VM dispatch while holding the cloned `Rc` — no borrow is carried
    /// across a `RefCell` boundary into the dispatch loop.
    pub fn get(&self, id: CodeId) -> Option<Rc<BytecodeModule>> {
        self.modules.get(&id).cloned()
    }
}

/// Engine-owned state shared across every interpreter. Lives for the engine's
/// lifetime; `Interpreter` borrows through `Rc<RefCell<Self>>`.
///
/// The bytecode store is private; access goes through [`register_code`] and
/// [`resolve_code`], which never expose a borrow into VM dispatch.
///
/// [`register_code`]: PersistentVmState::register_code
/// [`resolve_code`]: PersistentVmState::resolve_code
#[derive(Default)]
pub struct PersistentVmState {
    code: CodeStore,
    /// Monotonic counter for `ModuleInstanceId` allocation (starts at 0; the
    /// first real id is 1, leaving 0 as the internal "unallocated" sentinel).
    /// The allocator holds NO map — a module instance's content (Environment
    /// Record, `import.meta`, suspend state) lives in the per-execution
    /// Interpreter/graph; the id is pure identity, minted once per
    /// instantiation, engine-unique.
    next_module_instance: u64,
    /// Tagged-template objects, keyed by `(CodeId, function_id, site)` — the
    /// bytecode identity of the function that lexically contains the template
    /// literal, plus the literal's site index within that function. The same
    /// ParseNode executed repeatedly (the same `CodeId`, e.g. a Script run twice,
    /// or a function called twice) MUST return the same frozen template object
    /// (ECMA-262 13.2.8.5 GetTemplateObject — a per-realm, per-site cache). Two
    /// `eval` compilations of different source get distinct `CodeId`s, so their
    /// templates never collide. (A multi-realm engine would also key on
    /// `RealmId`; this engine is single-realm.)
    templates: HashMap<(CodeId, u16, u16), Value>,
}

impl PersistentVmState {
    pub fn new() -> PersistentVmState {
        PersistentVmState::default()
    }

    /// Register bytecode and return its stable id. See [`CodeStore::register`].
    pub fn register_code(&mut self, module: Rc<BytecodeModule>) -> Result<CodeId, CodeStoreError> {
        self.code.register(module)
    }

    /// Resolve bytecode by id. See [`CodeStore::get`].
    pub fn resolve_code(&self, id: CodeId) -> Option<Rc<BytecodeModule>> {
        self.code.get(id)
    }

    /// Look up a cached tagged-template object by `(CodeId, function_id, site)`.
    pub fn get_template(&self, key: (CodeId, u16, u16)) -> Option<Value> {
        self.templates.get(&key).cloned()
    }

    /// Cache a tagged-template object under `(CodeId, function_id, site)`.
    pub fn insert_template(&mut self, key: (CodeId, u16, u16), value: Value) {
        self.templates.insert(key, value);
    }

    /// Allocate a fresh, engine-unique [`ModuleInstanceId`] for a newly
    /// instantiated Module Record. The id space is checked; on (practically
    /// unreachable) exhaustion this returns [`CodeStoreError`] (reused as the
    /// store's "id space exhausted" sentinel). The counter starts at 0 and the
    /// first allocated id is 1, so `from_raw` always yields `Some` here — the
    /// `NonZeroU64` invariant makes a zero id unrepresentable.
    pub fn allocate_module_instance(&mut self) -> Result<ModuleInstanceId, CodeStoreError> {
        let next = self
            .next_module_instance
            .checked_add(1)
            .ok_or(CodeStoreError)?;
        self.next_module_instance = next;
        Ok(ModuleInstanceId::from_raw(next).expect(
            "checked_add from 0 guarantees the first id is 1 (non-zero), and each successor is larger",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each allocation mints a distinct, non-zero id (uniqueness), and the
    /// counter is checked: saturating the 64-bit space returns `Err` rather
    /// than wrapping to 0 (which would forge a second identity for id 1, or —
    /// were 0 representable — a spurious "no instance" id).
    #[test]
    fn module_instance_ids_are_unique_nonzero_and_checked() {
        let mut state = PersistentVmState::new();
        let a = state.allocate_module_instance().expect("first alloc");
        let b = state.allocate_module_instance().expect("second alloc");
        let c = state.allocate_module_instance().expect("third alloc");
        assert_ne!(a, b, "distinct allocations must yield distinct ids");
        assert_ne!(b, c);
        assert_ne!(a, c);
        // The allocator starts at 1; a zero id must never be produced (it is
        // unrepresentable as NonZeroU64, so this is a type-level guarantee).
        assert_eq!(
            ModuleInstanceId::from_raw(0),
            None,
            "from_raw(0) must be None — zero is not a valid instance id"
        );

        // Exhaustion: drive the counter to u64::MAX and confirm the next
        // allocation is rejected (no wrap-around to 0/1).
        state.next_module_instance = u64::MAX;
        assert!(
            state.allocate_module_instance().is_err(),
            "id space exhaustion must return Err, not wrap"
        );
    }
}
