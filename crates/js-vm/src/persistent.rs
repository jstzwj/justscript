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
//! `CodeId` identifies bytecode only. Caches/counters that depend on
//! runtime-instance OR engine-agent state are NOT keyed by `CodeId` alone, and
//! live here (this struct) with their correct identity:
//!
//! - `import.meta` objects belong to a *Module Record / instance*. The same
//!   bytecode instantiated in two modules — or a single module re-evaluated —
//!   needs distinct `import.meta`; the key is the module instance, not the
//!   bytecode. That map lives here, keyed by `ModuleInstanceId` (Stage 7B).
//! - tagged-template objects depend on the calling realm AND the call site.
//!   The key is `(RealmId, CodeId, function_id, site)`: the realm (a template
//!   object MUST NOT leak across realms — ECMA-262 13.2.8.5 is a per-realm
//!   cache), the bytecode identity of the lexically-containing function, and the
//!   literal's site within it. `CodeId` alone would collide across realms;
//!   `RealmId` alone would collide across compilations. (Stage 7C adds
//!   `RealmId` and widens `function_id` to `u32`.)
//! - the private-brand counter is **engine/agent** identity: it spans every
//!   interpreter the engine creates and does NOT key on `CodeId`,
//!   `ModuleInstanceId`, or `Realm`. Two class expressions evaluated in two
//!   executions must not share a brand, or `#x` of one would resolve against
//!   `#x` of the other. That counter lives here (Stage 7A).
//!
//! The bytecode store, the `ModuleInstanceId` allocator, the private-brand
//! allocator, the `RealmId` allocator, the `import.meta` cache, and the
//! per-realm tagged-template cache all live here now.

use js_bytecode::BytecodeModule;
use js_runtime::code::{CodeId, ModuleInstanceId, RealmId};
use js_runtime::context::RealmContext;
use js_runtime::value::{JsSymbol, Value};
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::cell::RefCell;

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

/// The store and the JS functions and generators defined by the module
/// share an ownership marker. Dropping a GC payload releases its marker.
struct StoredCode {
    module: Rc<BytecodeModule>,
    owner: Rc<()>,
    instance: Option<ModuleInstanceId>,
}

#[derive(Default)]
pub struct CodeStore {
    next_id: u64,
    modules: HashMap<CodeId, StoredCode>,
    added: usize,
    retired: u64,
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
        self.modules.insert(
            id,
            StoredCode {
                module,
                owner: Rc::new(()),
                instance: None,
            },
        );
        self.added += 1;
        Ok(id)
    }

    /// Resolve a registered module by id, returning a *clone* of the handle.
    ///
    /// The internal borrow is released before this returns, so the caller may
    /// run VM dispatch while holding the cloned `Rc` — no borrow is carried
    /// across a `RefCell` boundary into the dispatch loop.
    pub fn get(&self, id: CodeId) -> Option<Rc<BytecodeModule>> {
        self.modules.get(&id).map(|entry| entry.module.clone())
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
    #[cfg(feature = "jit")]
    pub(crate) jit: crate::jit::JitCache,
    /// Monotonic counter for `ModuleInstanceId` allocation (starts at 0; the
    /// first real id is 1, leaving 0 as the internal "unallocated" sentinel).
    /// The allocator holds NO map — a module instance's content (Environment
    /// Record, `import.meta`, suspend state) lives in the per-execution
    /// Interpreter/graph; the id is pure identity, minted once per
    /// instantiation, engine-unique.
    next_module_instance: u64,
    /// `import.meta` objects, keyed by [`ModuleInstanceId`] ONLY. An
    /// `import.meta` belongs to a Module Record *instance*: each instantiation
    /// gets its own object, stable for that instance's lifetime, and shared by
    /// every function/generator/TLA continuation that runs inside it. The key
    /// is the instance id alone — NOT `CodeId` (the same bytecode instantiated
    /// twice must yield distinct meta objects) and NOT `RealmId` (an instance id
    /// is already engine-unique within this state). The object MUST be stable
    /// across executions: an escaped module function called after its graph is
    /// destroyed resolves `import.meta` on a later interpreter, so the cache
    /// lives here (engine-spanning), not on `Interpreter` (per-execution).
    import_meta_objects: HashMap<ModuleInstanceId, Value>,
    /// Monotonic counter for private-brand id allocation. A private brand is
    /// **engine/agent** identity (not `CodeId`, not `ModuleInstanceId`, not
    /// `Realm`): the same class expression evaluated in two executions — or a
    /// Script class followed by a module class — must NOT share a brand, or a
    /// private field `#x` of one class would resolve against `#x` of another
    /// (the private-element lookup keys on `(brand, description)`). The counter
    /// therefore spans every interpreter the engine creates; it starts at 0 and
    /// the first allocated brand is 1 (checked allocation, never wraps).
    next_private_brand: u64,
    /// Monotonic counter for `RealmId` allocation. A realm id is per-realm
    /// identity (not `CodeId`, not `ModuleInstanceId`, not a private brand): two
    /// realms in one engine MUST get distinct ids, so the per-realm
    /// tagged-template cache can isolate them (the same bytecode at the same
    /// call site yields a DIFFERENT frozen template object in each realm —
    /// ECMA-262 13.2.8.5 is a per-realm cache). The counter spans every realm
    /// the engine creates; it starts at 0 and the first allocated id is 1
    /// (checked allocation, never wraps).
    next_realm_id: u64,
    /// Engine-owned realm registry. Functions carry only their stable
    /// `RealmId`; a call boundary resolves that id here to the long-lived
    /// `RealmContext`. Keeping contexts here also makes realms created by the
    /// Test262 host survive after the temporary creating interpreter returns.
    realms: HashMap<RealmId, RealmContext>,
    /// Tagged-template objects, keyed by `(RealmId, CodeId, function_id, site)`
    /// — the realm, the bytecode identity of the function that lexically
    /// contains the template literal (its `CodeId`), the function's index within
    /// that bytecode (`u32`, NOT `u16` — a module with > 65 535 functions must
    /// not have its function ids truncate and collide), and the literal's site
    /// index within that function. The same ParseNode executed repeatedly in the
    /// SAME realm (the same `(RealmId, CodeId)`, e.g. a Script run twice or a
    /// function called twice) MUST return the same frozen template object
    /// (ECMA-262 13.2.8.5 GetTemplateObject — a per-realm, per-site cache). Two
    /// `eval` compilations of different source get distinct `CodeId`s, so their
    /// templates never collide within a realm; two realms sharing the SAME
    /// `CodeId` are split by `RealmId`. The cache is engine-spanning (lives
    /// here, not on `Interpreter`) so it survives across executions.
    templates: HashMap<(RealmId, CodeId, u32, u16), Value>,
    /// Agent-wide global symbol registry used by `Symbol.for` / `Symbol.keyFor`.
    /// It lives across executions and realms; registered symbols are also
    /// excluded by `CanBeHeldWeakly`.
    global_symbols: HashMap<String, JsSymbol>,
    /// `Atomics.waitAsync` suspended waiters, keyed by
    /// `(ArrayBufferData ptr as usize, byte index)` (the byte offset into the
    /// buffer where the wait is parked). A single-agent engine registers a
    /// waiter here and `Atomics.notify` fulfills its promise to "ok". The key
    /// uses the `ArrayBufferData` allocation pointer because buffer identity is
    /// what matters — two views over the same buffer share the storage `Rc`, so
    /// they wake one another; a detached/reallocated buffer gets a fresh
    /// allocation and its own key. `Value` is kept (not `JsObject`) so the
    /// promise stays alive even if the result object is dropped.
    pub atomics_waiters: HashMap<(usize, usize), Vec<Value>>,
}

/// Engine-local counts. Heap collections themselves are thread-local.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemoryStats {
    pub code_modules: usize,
    pub retired_modules: u64,
    pub template_sites: usize,
    pub import_meta_objects: usize,
    pub jit_functions: usize,
}

thread_local! {
    // Heap ownership is per thread. A second engine can collect while the
    // first is idle and has no interpreter on the root-provider stack.
    static ENGINES: RefCell<Vec<Weak<RefCell<PersistentVmState>>>> =
        const { RefCell::new(Vec::new()) };
}

/// Register one weak root per engine. A single tracer serves the thread.
pub fn track_engine(state: &Rc<RefCell<PersistentVmState>>) {
    thread_local! {
        static INSTALL: () = js_runtime::gc::heap::add_extra_root_tracer(|visitor| {
            ENGINES.with(|engines| {
                for engine in engines.borrow().iter().filter_map(Weak::upgrade) {
                    engine.borrow().trace_roots(visitor);
                }
            });
        });
    }
    INSTALL.with(|_| {});
    ENGINES.with(|engines| {
        let mut engines = engines.borrow_mut();
        engines.retain(|weak| weak.strong_count() != 0);
        engines.push(Rc::downgrade(state));
    });
}

/// Only an idle engine may compact the indices used by native continuations.
/// The engine is the sole owner between runs. Count new registrations so
/// that retaining many live modules never forces a sweep on every call.
pub fn maintain(state: &Rc<RefCell<PersistentVmState>>, force: bool) {
    if Rc::strong_count(state) != 1 {
        return;
    }
    if !force {
        // A floor bounds overhead on small heaps. On large heaps require
        // additions comparable in size to the previously retained set.
        const MIN_BATCH: usize = 256;
        let state = state.borrow();
        if state.code.added < MIN_BATCH.max(state.code.modules.len() / 2) {
            return;
        }
    }
    // A batch of tiny scripts can end before even one dispatch poll.
    // Run the collector before borrowing persistent metadata for pruning.
    js_runtime::gc::heap::collect_between_runs(force);
    let mut state = state.borrow_mut();
    state.retire_unused();
}

impl PersistentVmState {
    pub fn memory_stats(&self) -> MemoryStats {
        MemoryStats {
            code_modules: self.code.modules.len(),
            retired_modules: self.code.retired,
            template_sites: self.templates.len(),
            import_meta_objects: self.import_meta_objects.len(),
            #[cfg(feature = "jit")]
            jit_functions: self.jit.compiled_count(),
            #[cfg(not(feature = "jit"))]
            jit_functions: 0,
        }
    }

    pub(crate) fn code_owner(&self, id: CodeId) -> Option<Rc<()>> {
        self.code.modules.get(&id).map(|entry| entry.owner.clone())
    }

    pub fn bind_module_instance(&mut self, code: CodeId, instance: ModuleInstanceId) {
        self.code
            .modules
            .get_mut(&code)
            .expect("registered module")
            .instance = Some(instance);
    }

    fn retire_unused(&mut self) {
        let before = self.code.modules.len();
        self.code.added = 0;
        self.code.modules.retain(|_, entry| {
            if Rc::strong_count(&entry.owner) > 1 {
                return true;
            }
            if let Some(instance) = entry.instance {
                self.import_meta_objects.remove(&instance);
            }
            false
        });
        let retired = before - self.code.modules.len();
        if retired == 0 {
            return;
        }
        self.code.retired += retired as u64;
        self.templates
            .retain(|(_, id, _, _), _| self.code.modules.contains_key(id));
        #[cfg(feature = "jit")]
        self.jit
            .retain_code(|id| self.code.modules.contains_key(&id));
    }

    pub fn new() -> PersistentVmState {
        PersistentVmState::default()
    }

    /// GC root 遍历:跨执行存活的 `Value` 与全部 realm(引擎级持久根)。
    /// 被 Interpreter 的 root provider 调用(GC 安全点,无活跃 borrow_mut)。
    pub fn trace_roots(&self, v: &mut dyn js_runtime::gc::Visitor) {
        use js_runtime::gc::Trace;
        for value in self.import_meta_objects.values() {
            v.visit_value(value);
        }
        for ctx in self.realms.values() {
            ctx.realm.borrow().trace(v);
        }
        for value in self.templates.values() {
            v.visit_value(value);
        }
        for waiters in self.atomics_waiters.values() {
            v.visit_value_slice(waiters);
        }
    }

    /// Register bytecode and return its stable id. See [`CodeStore::register`].
    pub fn register_code(&mut self, module: Rc<BytecodeModule>) -> Result<CodeId, CodeStoreError> {
        self.code.register(module)
    }

    /// Resolve bytecode by id. See [`CodeStore::get`].
    pub fn resolve_code(&self, id: CodeId) -> Option<Rc<BytecodeModule>> {
        self.code.get(id)
    }

    /// Look up a cached tagged-template object by
    /// `(RealmId, CodeId, function_id, site)`.
    pub fn get_template(&self, key: (RealmId, CodeId, u32, u16)) -> Option<Value> {
        self.templates.get(&key).cloned()
    }

    /// Cache a tagged-template object under
    /// `(RealmId, CodeId, function_id, site)`.
    pub fn insert_template(&mut self, key: (RealmId, CodeId, u32, u16), value: Value) {
        self.templates.insert(key, value);
    }

    pub fn symbol_for(&mut self, key: String) -> JsSymbol {
        self.global_symbols
            .entry(key.clone())
            .or_insert_with(|| JsSymbol::registered(key))
            .clone()
    }

    pub fn symbol_key_for(&self, id: u64) -> Option<String> {
        self.global_symbols
            .iter()
            .find_map(|(key, symbol)| (symbol.id == id).then(|| key.clone()))
    }

    pub fn is_registered_symbol(&self, id: u64) -> bool {
        self.global_symbols.values().any(|symbol| symbol.id == id)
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

    /// Allocate a fresh, engine-unique private-brand id. A private brand is
    /// engine/agent identity: it must be unique across every interpreter the
    /// engine creates (every `execute` / `run_module`), so that the private
    /// field `#x` of a class defined in one execution can never resolve against
    /// `#x` of a class defined in another. The id space is checked; on
    /// (practically unreachable) exhaustion this returns [`CodeStoreError`]
    /// (reused as the store's "id space exhausted" sentinel) rather than
    /// wrapping — a wrap would forge a duplicate brand and silently merge two
    /// unrelated classes' private environments.
    pub fn allocate_private_brand(&mut self) -> Result<u64, CodeStoreError> {
        let next = self
            .next_private_brand
            .checked_add(1)
            .ok_or(CodeStoreError)?;
        self.next_private_brand = next;
        Ok(next)
    }

    /// Allocate a fresh, engine-unique [`RealmId`] for a newly created realm.
    /// A realm id is per-realm identity: it must be unique across every realm
    /// the engine creates, so that the per-realm tagged-template cache can
    /// isolate two realms that happen to share bytecode identity (the same
    /// `CodeId` at the same call site MUST yield distinct frozen template
    /// objects — ECMA-262 13.2.8.5 is a per-realm cache). The id space is
    /// checked; on (practically unreachable) exhaustion this returns
    /// [`CodeStoreError`] (reused as the store's "id space exhausted" sentinel)
    /// rather than wrapping — a wrap would forge a duplicate realm id and
    /// silently merge two realms' template caches.
    pub fn allocate_realm_id(&mut self) -> Result<RealmId, CodeStoreError> {
        let next = self.next_realm_id.checked_add(1).ok_or(CodeStoreError)?;
        self.next_realm_id = next;
        Ok(RealmId::from_raw(next)
            .expect("checked_add from 0 guarantees the first id is 1 (non-zero), and each successor is larger"))
    }

    /// Register a long-lived realm context under its immutable identity.
    pub fn register_realm(&mut self, context: RealmContext) {
        let id = context.realm.borrow().realm_id;
        self.realms.entry(id).or_insert(context);
    }

    /// Resolve a realm identity without retaining a borrow into persistent
    /// state across VM dispatch.
    pub fn resolve_realm(&self, id: RealmId) -> Option<RealmContext> {
        self.realms.get(&id).cloned()
    }

    /// Look up the cached `import.meta` object for a module instance. Phase 1
    /// (read-only probe) of the `GetImportMeta` dance; the caller MUST release
    /// this borrow before any object creation (see
    /// [`get_or_insert_import_meta`]).
    ///
    /// [`get_or_insert_import_meta`]: PersistentVmState::get_or_insert_import_meta
    pub fn get_import_meta(&self, id: ModuleInstanceId) -> Option<Value> {
        self.import_meta_objects.get(&id).cloned()
    }

    /// Return the cached `import.meta` for `id`, inserting `value` only if none
    /// is cached yet (entry/`or_insert` semantics). This is the write phase of
    /// the `GetImportMeta` dance: the caller creates `value` — a fresh null-
    /// prototype object — with NO `PersistentVmState` borrow held, then hands it
    /// here. Using entry/`or_insert` makes the cache reentrancy-safe: if a value
    /// for `id` somehow appeared between the caller's phase-1 probe and this
    /// call, the existing value wins and the freshly-built `value` is dropped —
    /// no duplicate object, no overwrite.
    pub fn get_or_insert_import_meta(&mut self, id: ModuleInstanceId, value: Value) -> Value {
        self.import_meta_objects.entry(id).or_insert(value).clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use js_runtime::value::ValueData;

    #[test]
    fn global_symbol_registry_preserves_identity_and_registration() {
        let mut state = PersistentVmState::new();
        let first = state.symbol_for("shared".into());
        let second = state.symbol_for("shared".into());
        let other = state.symbol_for("other".into());

        assert_eq!(first.id, second.id);
        assert_ne!(first.id, other.id);
        assert_eq!(state.symbol_key_for(first.id).as_deref(), Some("shared"));
        assert!(state.is_registered_symbol(first.id));
        assert!(!state.is_registered_symbol(JsSymbol::new(None).id));
    }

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

    /// Private-brand ids are unique, monotonic, and checked: each allocation
    /// mints a fresh id (so two class expressions — even in two executions —
    /// never share a brand), and saturating the 64-bit space returns `Err`
    /// rather than wrapping (a wrap would forge a duplicate brand and merge two
    /// classes' private environments).
    #[test]
    fn private_brand_ids_are_unique_and_checked() {
        let mut state = PersistentVmState::new();
        let a = state.allocate_private_brand().expect("first brand");
        let b = state.allocate_private_brand().expect("second brand");
        let c = state.allocate_private_brand().expect("third brand");
        assert_eq!(
            a, 1,
            "the first brand is 1 (counter starts at 0, checked_add)"
        );
        assert_eq!(b, 2);
        assert_eq!(c, 3);
        assert_ne!(a, b, "distinct allocations must yield distinct brands");
        assert_ne!(b, c);

        // Exhaustion: drive the counter to u64::MAX and confirm the next
        // allocation is rejected (no wrap-around to 1, which would collide
        // with an already-handed-out brand).
        state.next_private_brand = u64::MAX;
        assert!(
            state.allocate_private_brand().is_err(),
            "brand id space exhaustion must return Err, not wrap"
        );
    }

    /// Realm ids are unique, monotonic, non-zero, and checked: each allocation
    /// mints a fresh id (so two realms in one engine never share an id, which
    /// would merge their per-realm template caches), and saturating the 64-bit
    /// space returns `Err` rather than wrapping (a wrap would forge a duplicate
    /// realm id and silently merge two realms' template caches).
    #[test]
    fn realm_ids_are_unique_nonzero_and_checked() {
        let mut state = PersistentVmState::new();
        let a = state.allocate_realm_id().expect("first realm");
        let b = state.allocate_realm_id().expect("second realm");
        let c = state.allocate_realm_id().expect("third realm");
        assert_ne!(a, b, "distinct allocations must yield distinct realm ids");
        assert_ne!(b, c);
        assert_ne!(a, c);
        // The allocator starts at 1; a zero id must never be produced.
        assert_eq!(
            RealmId::from_raw(0),
            None,
            "from_raw(0) must be None — zero is not a valid realm id"
        );

        // Exhaustion: drive the counter to u64::MAX and confirm the next
        // allocation is rejected (no wrap-around to 1, which would collide
        // with an already-handed-out realm id).
        state.next_realm_id = u64::MAX;
        assert!(
            state.allocate_realm_id().is_err(),
            "realm id space exhaustion must return Err, not wrap"
        );
    }

    /// The template-cache `function_id` slot is `u32`, NOT `u16`: a module with
    /// more than 65 535 functions must not have its ids truncate and collide.
    /// Before Stage 7C the handler built the key with `func_index as u16`, so
    /// function_id 65 536 wrapped to 0 and collided with function 0's template.
    /// Two keys that differ ONLY in function_id (0 vs 65 536) MUST resolve to
    /// distinct cached objects. (A `u16` slot would make both lookups return the
    /// same object — the regression this gate pins.)
    #[test]
    fn template_cache_distinguishes_function_ids_above_u16_range() {
        let mut state = PersistentVmState::new();
        let realm = state.allocate_realm_id().expect("realm");
        // Forge a shared CodeId: the cache keys on it structurally; validity is
        // irrelevant to this key-shape test.
        let code = CodeId::from_raw(7);
        let site = 0u16;

        let v0 = Value::integer(100);
        let v_big = Value::integer(200);
        state.insert_template((realm, code, 0u32, site), v0.clone());
        state.insert_template((realm, code, 65_536u32, site), v_big.clone());

        let got0 = state
            .get_template((realm, code, 0u32, site))
            .expect("function 0 template");
        let got_big = state
            .get_template((realm, code, 65_536u32, site))
            .expect("function 65536 template");
        match (got0.data(), got_big.data()) {
            (ValueData::Integer(a), ValueData::Integer(b)) => {
                assert_eq!(*a, 100, "function 0 → 100");
                assert_eq!(
                    *b, 200,
                    "function 65536 → 200 (NOT 100 from a u16 truncation collision)"
                );
            }
            other => panic!("expected two Integers, got {other:?}"),
        }
    }

    /// Two realms sharing the SAME `CodeId` and call site MUST get distinct
    /// template objects: `RealmId` is part of the cache key precisely so a
    /// template object never leaks across realms (ECMA-262 13.2.8.5 is a
    /// per-realm cache). Drop `RealmId` from the key and both lookups below
    /// return the same object — the cross-realm leak this gate pins.
    #[test]
    fn template_cache_isolates_realms_sharing_code_id() {
        let mut state = PersistentVmState::new();
        let realm_a = state.allocate_realm_id().expect("realm A");
        let realm_b = state.allocate_realm_id().expect("realm B");
        assert_ne!(realm_a, realm_b);
        // Same CodeId, same function_id, same site for both realms — ONLY the
        // realm differs.
        let code = CodeId::from_raw(9);
        let (func, site) = (0u32, 0u16);

        let va = Value::integer(1);
        let vb = Value::integer(2);
        state.insert_template((realm_a, code, func, site), va.clone());
        state.insert_template((realm_b, code, func, site), vb.clone());

        let got_a = state
            .get_template((realm_a, code, func, site))
            .expect("realm A template");
        let got_b = state
            .get_template((realm_b, code, func, site))
            .expect("realm B template");
        match (got_a.data(), got_b.data()) {
            (ValueData::Integer(a), ValueData::Integer(b)) => {
                assert_eq!(*a, 1, "realm A → 1");
                assert_eq!(
                    *b, 2,
                    "realm B → 2 (NOT 1 from a missing-RealmId collision)"
                );
            }
            other => panic!("expected two Integers, got {other:?}"),
        }
    }
}
