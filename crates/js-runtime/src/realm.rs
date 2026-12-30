//! A *realm*: the global environment, the global object, and the root
//! prototypes that every script in that realm shares.
//!
//! Mirrors the spec's *Record* of the same name. The interpreter, JIT and AOT
//! backends all execute against a [`Realm`].

use crate::builtins;
use crate::code::RealmId;
use crate::object::JsObject;
use crate::value::{Cell, Value};
use rustc_hash::{FxHashMap, FxHashSet};
use std::cell::RefCell;
use std::collections::HashMap;

pub struct Realm {
    /// The stable, engine-scoped identity of this realm (allocated once by the
    /// engine's `PersistentVmState` when the realm is created). Per-realm caches
    /// that must NOT leak across realms key on this — most importantly the
    /// GetTemplateObject cache, whose key is
    /// `(RealmId, CodeId, function_id, site)`: two realms running the SAME
    /// bytecode at the SAME call site MUST still produce distinct frozen
    /// template objects (ECMA-262 13.2.8.5). The id is immutable for the
    /// realm's lifetime; cloning a `RealmContext` shares the realm (via `Rc`)
    /// and therefore preserves the id — it is never reallocated.
    pub realm_id: RealmId,
    /// The global object (`globalThis`).
    pub global_object: JsObject,
    /// Named globals cached for fast lookup during startup.
    pub globals: FxHashMap<String, Value>,
    /// The GlobalEnvironmentRecord's Declarative sub-record: top-level
    /// `let`/`const`/`class` bindings established by classic Scripts in this
    /// realm. Persistent across Script executions (a later Script observes —
    /// and is redeclaration-checked against — bindings an earlier Script
    /// created). Each binding is a [`Cell`] so TDZ (pre-initializer) and
    /// `const` immutability are enforced by the cell itself. These NEVER
    /// surface as `globalThis` properties (that is the Object sub-record's
    /// job, backed by [`global_object`](Self::global_object)); together the two
    /// sub-records form the spec's GlobalEnvironmentRecord.
    pub global_lexical: RefCell<GlobalLexicalRecord>,
    /// Names recorded by the Object Environment Record's
    /// `CreateGlobalVarBinding` / `CreateGlobalFunctionBinding`. This is
    /// distinct from the global object's own-property set: an arbitrary
    /// configurable property is not a var declaration, while a declared name
    /// remains a declaration even if its property descriptor alone cannot
    /// reveal how it was created. GlobalDeclarationInstantiation consults this
    /// record for `HasVarDeclaration` before admitting a later lexical binding.
    pub global_var_names: RefCell<FxHashSet<String>>,
    /// Per-realm native Error prototype registry. The VM's legacy free error
    /// constructors consult an active thread-local view, but ownership lives
    /// here and the interpreter swaps that view whenever execution crosses a
    /// function `[[Realm]]` boundary.
    pub error_prototypes: HashMap<String, Value>,
    /// `%ObjectPrototype%`.
    pub object_proto: Option<JsObject>,
    /// `%FunctionPrototype%`.
    pub function_proto: Option<Value>,
    /// Stable intrinsics, independent of changes to global properties.
    pub intrinsic_eval: Option<Value>,
    pub abstract_module_source: Option<Value>,
    /// `%GeneratorFunctionPrototype%`, shared by synchronous generator
    /// functions in this realm and inheriting from FunctionPrototype.
    pub generator_function_proto: Option<JsObject>,
    /// `%GeneratorPrototype%`, the intrinsic fallback prototype for generator
    /// instances and the parent of each generator function's `.prototype`.
    pub generator_proto: Option<JsObject>,
    /// `%AsyncFunctionPrototype%`, the `[[Prototype]]` of async functions
    /// (ordinary, non-generator). In the spec it is an ordinary object whose
    /// `[[Prototype]]` is `%FunctionPrototype%` and which owns a non-writable,
    /// non-enumerable, configurable `@@toStringTag = "AsyncFunction"` data
    /// property. Without it async functions would classify as plain
    /// `[object Function]` and `async function(){}.constructor` would not
    /// expose an `AsyncFunction` global.
    pub async_function_proto: Option<JsObject>,
    /// `%AsyncGeneratorFunctionPrototype%`, the `[[Prototype]]` of async
    /// generator functions in this realm.
    pub async_generator_function_proto: Option<JsObject>,
    /// `%AsyncGeneratorPrototype%`, inheriting from `%AsyncIteratorPrototype%`.
    pub async_generator_proto: Option<JsObject>,
    /// `%ArrayPrototype%`.
    pub array_proto: Option<JsObject>,
    /// `%RegExpPrototype%`.
    pub regexp_proto: Option<JsObject>,
    /// `%DatePrototype%`, used by GetPrototypeFromConstructor when a Date
    /// construction supplies a non-object `newTarget.prototype`.
    pub date_proto: Option<JsObject>,
    /// ECMA-402 intrinsic prototypes remain live if JS replaces globalThis.Intl.
    pub intl_fallback: std::cell::OnceCell<crate::value::JsSymbol>,
    pub intl_prototypes: FxHashMap<&'static str, JsObject>,
    /// `%Temporal.PlainDate.prototype%`. Temporal values carry their data in a
    /// non-reflectable `ObjectData::temporal` slot; this handle supplies the
    /// realm-local prototype identity and methods.
    pub temporal_plain_date_proto: Option<JsObject>,
    /// `%Temporal.PlainMonthDay.prototype%`.
    pub temporal_plain_month_day_proto: Option<JsObject>,
    /// `%Temporal.PlainYearMonth.prototype%`.
    pub temporal_plain_year_month_proto: Option<JsObject>,
    /// `%Temporal.PlainDateTime.prototype%`.
    pub temporal_plain_date_time_proto: Option<JsObject>,
    /// `%Temporal.PlainTime.prototype%`.
    pub temporal_plain_time_proto: Option<JsObject>,
    /// `%Temporal.Instant.prototype%`.
    pub temporal_instant_proto: Option<JsObject>,
    /// `%Temporal.Duration.prototype%`.
    pub temporal_duration_proto: Option<JsObject>,
    /// `%Temporal.ZonedDateTime.prototype%`.
    pub temporal_zoned_date_time_proto: Option<JsObject>,
    /// `%WeakRefPrototype%`, used by GetPrototypeFromConstructor for WeakRef
    /// allocations whose `newTarget.prototype` is not an object.
    pub weak_ref_proto: Option<JsObject>,
    /// `%FinalizationRegistryPrototype%`.
    pub finalization_registry_proto: Option<JsObject>,
    /// `%IteratorPrototype%` and concrete iterator prototypes.
    pub iterator_proto: Option<JsObject>,
    pub iterator_helper_proto: Option<JsObject>,
    pub iterator_wrapper_proto: Option<JsObject>,
    pub array_iterator_proto: Option<JsObject>,
    pub string_iterator_proto: Option<JsObject>,
    pub regexp_string_iterator_proto: Option<JsObject>,
    pub map_iterator_proto: Option<JsObject>,
    pub set_iterator_proto: Option<JsObject>,
    /// `%MapPrototype%` / `%SetPrototype%`.
    pub map_proto: Option<JsObject>,
    pub set_proto: Option<JsObject>,
    pub weak_map_proto: Option<JsObject>,
    pub weak_set_proto: Option<JsObject>,
    /// Shared `%TypedArrayPrototype%`, concrete typed-array prototypes, and
    /// `%ArrayBufferPrototype%`.
    pub typed_array_proto: Option<JsObject>,
    pub typed_array_protos: HashMap<&'static str, JsObject>,
    pub array_buffer_proto: Option<JsObject>,
    pub shared_array_buffer_proto: Option<JsObject>,
    pub data_view_proto: Option<JsObject>,
    /// `%StringPrototype%`.
    pub string_proto: Option<JsObject>,
    /// `%NumberPrototype%`.
    pub number_proto: Option<JsObject>,
    /// `%BooleanPrototype%`.
    pub boolean_proto: Option<JsObject>,
    /// `%SymbolPrototype%`.
    pub symbol_proto: Option<JsObject>,
    /// `%BigIntPrototype%`.
    pub bigint_proto: Option<JsObject>,
    /// `%Promise%`: the realm's Promise constructor, cached so
    /// `PromiseResolve(%Promise%, x)` can do the spec's `SameValue(Get(x,
    /// "constructor"), %Promise%)` identity check (ECMA-262 27.5.4.7.1 step 2)
    /// without a global-object lookup on every `await`. `None` until
    /// `install_globals` registers `Promise` and the interpreter bootstrap wires
    /// `Promise.prototype.constructor` to this same handle.
    pub promise_ctor: Option<Value>,
    /// `%PromisePrototype%`: a PER-REALM ordinary object (proto
    /// `%ObjectPrototype%`) whose `constructor` is this realm's `%Promise%`. It
    /// is the `[[Prototype]]` of every promise created in this realm and the
    /// value of the Promise constructor's `prototype` property. PER-REALM (not a
    /// thread-local) so two realms on one thread keep independent prototypes —
    /// realm B wiring its `%Promise%` as `constructor` never rewrites realm A's,
    /// which would otherwise corrupt `PromiseResolve`'s species check across
    /// realms. `None` until `wire_promise_constructor` mints it.
    pub promise_proto: Option<JsObject>,
    /// `%AsyncIteratorPrototype%`: the `[[Prototype]]` of
    /// `%AsyncFromSyncIteratorPrototype%` (ECMA-262 27.1.4), itself with proto
    /// `%ObjectPrototype%` and an `%Symbol.asyncIterator%` identity method. Per-
    /// realm so the async-from-sync wrapper's prototype chain is correct.
    /// `None` until the interpreter bootstrap mints it.
    pub async_iterator_proto: Option<JsObject>,
    /// `%AsyncFromSyncIteratorPrototype%`: the `[[Prototype]]` of every
    /// async-from-sync iterator wrapper, carrying the intrinsic
    /// `next`/`return`/`throw` that build the `AsyncFromSyncIteratorContinuation`
    /// promise. `None` until the interpreter bootstrap mints it.
    pub async_from_sync_proto: Option<JsObject>,
    /// `%AbstractModuleSourcePrototype%`: the prototype of every host-created
    /// ModuleSource object, so `moduleSource instanceof $262.AbstractModuleSource`
    /// resolves through the real prototype chain (not the legacy
    /// `constructor_chain` identity table). Bootstrapped in the interpreter
    /// intrinsics block alongside the other wrapper prototypes.
    pub abstract_module_source_proto: Option<JsObject>,
    /// `%DisposableStackPrototype%` (Explicit Resource Management §27.3.3):
    /// per-realm ordinary object whose `[[Prototype]]` is `%ObjectPrototype%`.
    pub disposable_stack_proto: Option<JsObject>,
    /// `%AsyncDisposableStackPrototype%` (§27.4.3): per-realm ordinary object.
    pub async_disposable_stack_proto: Option<JsObject>,
    /// `%ShadowRealmPrototype%` (§29.8.3): per-realm ordinary object whose
    /// `[[Prototype]]` is `%ObjectPrototype%`.
    pub shadow_realm_proto: Option<JsObject>,
    /// `%ThrowTypeError%`: the single shared intrinsic accessor function used
    /// as the getter AND setter of every unmapped arguments object's own
    /// `callee` accessor (ECMA-262 §10.4.4.6 / OrdinaryCallBindArguments). It
    /// is minted exactly once per realm so `args1.callee.get ===
    /// args2.callee.get` holds across all arguments objects. `None` until the
    /// interpreter bootstrap runs (installed with the other intrinsics).
    pub throw_type_error: Option<Value>,
    /// `%Array.prototype.values%`: the stable intrinsic function object that
    /// arguments objects use as their `@@iterator` (ECMA-262 §10.4.4.7/8 step 7
    /// installs `%Array.prototype.values%` verbatim). Captured once at bootstrap
    /// so a user overwriting `Array.prototype[Symbol.iterator]` afterwards does
    /// NOT change the iterator freshly-created arguments objects expose. `None`
    /// until `install_iterator_builtins` runs.
    pub array_iterator_fn: Option<Value>,
    /// Host-observable completion signal used by Test262's async protocol.
    /// `test262_done_called` is set by `$DONE`; `test262_done_error` records the
    /// argument when `$DONE` is called with a value (an async failure). The
    /// runner must treat a non-`None` error as a test failure even if the
    /// top-level script completed normally — the throw inside a Promise
    /// reaction would otherwise be swallowed.
    pub test262_done_called: bool,
    pub test262_done_error: Option<Value>,
    /// Annex B legacy RegExp statics (§22.2.10): the per-realm "last match"
    /// record written on every `RegExpBuiltinExec` success and read by the
    /// `RegExp` constructor's legacy accessor properties (`$1`…`$9`,
    /// `input`/`$_`, `lastMatch`/`$&`, `lastParen`/`$+`,
    /// `leftContext`/`` $` ``, `rightContext`/`$'`).
    pub legacy_regexp_statics: RefCell<LegacyRegExpStatics>,
    /// Whether the VM-level intrinsics have been installed for this realm.
    /// `install_globals`, `globalThis`, the per-realm intrinsic prototypes and
    /// the `Array.prototype` wiring run exactly once per realm (on the first
    /// `Interpreter::new`), so a realm reused across several
    /// executes/interpreters keeps stable prototype identity and preserves user
    /// modifications to built-ins. A realm is long-lived; intrinsics must not be
    /// re-created per interpreter.
    pub intrinsics_initialized: bool,
}

impl Realm {
    /// Create a fresh realm with all built-ins installed, carrying the given
    /// engine-allocated [`RealmId`]. The id is the realm's stable identity for
    /// its entire lifetime and MUST come from the engine's `PersistentVmState`
    /// allocator (so two realms in one engine get distinct ids); it is not
    /// forged here.
    pub fn new(realm_id: RealmId) -> Realm {
        let mut realm = Realm {
            realm_id,
            global_object: crate::object::ObjectData::new_handle(),
            globals: FxHashMap::default(),
            global_lexical: RefCell::new(GlobalLexicalRecord::default()),
            global_var_names: RefCell::new(FxHashSet::default()),
            error_prototypes: HashMap::new(),
            object_proto: None,
            function_proto: None,
            intrinsic_eval: None,
            abstract_module_source: None,
            generator_function_proto: None,
            generator_proto: None,
            async_function_proto: None,
            async_generator_function_proto: None,
            async_generator_proto: None,
            array_proto: None,
            regexp_proto: None,
            date_proto: None,
            intl_fallback: std::cell::OnceCell::new(),
            intl_prototypes: FxHashMap::default(),
            temporal_plain_date_proto: None,
            temporal_plain_month_day_proto: None,
            temporal_plain_year_month_proto: None,
            temporal_plain_date_time_proto: None,
            temporal_plain_time_proto: None,
            temporal_instant_proto: None,
            temporal_duration_proto: None,
            temporal_zoned_date_time_proto: None,
            weak_ref_proto: None,
            finalization_registry_proto: None,
            iterator_proto: None,
            iterator_helper_proto: None,
            iterator_wrapper_proto: None,
            array_iterator_proto: None,
            string_iterator_proto: None,
            regexp_string_iterator_proto: None,
            map_iterator_proto: None,
            set_iterator_proto: None,
            map_proto: None,
            set_proto: None,
            weak_map_proto: None,
            weak_set_proto: None,
            typed_array_proto: None,
            typed_array_protos: HashMap::new(),
            array_buffer_proto: None,
            shared_array_buffer_proto: None,
            data_view_proto: None,
            string_proto: None,
            number_proto: None,
            boolean_proto: None,
            symbol_proto: None,
            bigint_proto: None,
            abstract_module_source_proto: None,
            disposable_stack_proto: None,
            async_disposable_stack_proto: None,
            shadow_realm_proto: None,
            promise_ctor: None,
            promise_proto: None,
            async_iterator_proto: None,
            async_from_sync_proto: None,
            throw_type_error: None,
            array_iterator_fn: None,
            legacy_regexp_statics: RefCell::new(LegacyRegExpStatics::default()),
            test262_done_called: false,
            test262_done_error: None,
            intrinsics_initialized: false,
        };
        builtins::install_all(&mut realm);
        realm
    }

    /// Define a global binding on the global object (and the fast cache).
    pub fn define_global(&mut self, name: impl Into<String>, value: Value) {
        self.globals.insert(name.into(), value);
    }
}

/// Legacy RegExp accessors use the last successful match. Assigning
/// RegExp.input changes that property independently of the match subject.
#[derive(Default)]
pub struct LegacyRegExpStatics {
    pub input: crate::value::JsString,
    pub match_record: Option<LegacyRegExpMatch>,
}

/// UTF-16 ranges into the immutable match subject. Keep the original
/// subject alive even when RegExp.input is reassigned, and materialize the
/// legacy substrings only when script reads them.
#[derive(Clone)]
pub struct LegacyRegExpMatch {
    pub subject: crate::value::JsString,
    pub index: usize,
    pub end: usize,
    /// Captures 1..n. A non-participating capture has no range.
    pub groups: Vec<Option<(usize, usize)>>,
}

/// The Declarative Environment Record of a realm's GlobalEnvironmentRecord:
/// the home of every classic Script's top-level `let`/`const`/`class`
/// bindings. Name-keyed (not slot-indexed) because the bindings are realm-
/// global and must persist — and stay conflict-checked — across independently
/// compiled Scripts, which cannot share a slot-index space. Each entry is a
/// [`Cell`] so the TDZ (uninitialized) and `const` (immutable) rules are
/// enforced uniformly with function/block lexical bindings.
///
/// Encapsulation: the inner map is private so that all mutation flows through
/// GlobalDeclarationInstantiation (`insert` at GDI) and the runtime opcodes
/// (`get` for reads), matching the spec's CreateMutableBinding/
/// CreateImmutableBinding/InitializeBinding entry points.
#[derive(Default)]
pub struct GlobalLexicalRecord {
    bindings: FxHashMap<String, Cell>,
}

impl GlobalLexicalRecord {
    /// Look up a binding's cell. Reads (`GetGlobalLexical`, `GetGlobal`,
    /// `GetName`'s static fallback) all go through here; a returned cell in the
    /// TDZ surfaces `ReferenceError` via [`Cell::get`].
    pub fn get(&self, name: &str) -> Option<&Cell> {
        self.bindings.get(name)
    }

    /// Whether a top-level lexical binding of this name already exists — used
    /// by GlobalDeclarationInstantiation's redeclaration checks.
    pub fn contains(&self, name: &str) -> bool {
        self.bindings.contains_key(name)
    }

    /// Install (or replace) the cell for a top-level lexical binding. Used by
    /// GlobalDeclarationInstantiation to mint a fresh TDZ cell for each
    /// `let`/`const`/`class` of the Script about to execute.
    pub fn insert(&mut self, name: String, cell: Cell) {
        self.bindings.insert(name, cell);
    }

    /// Iterate `(name, cell)` pairs; used by the redeclaration and conflict
    /// checks that must scan existing bindings.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Cell)> {
        self.bindings.iter().map(|(k, v)| (k.as_str(), v))
    }
}

// NOTE: `Realm` deliberately has NO `Default` impl. A realm always carries a
// real, engine-allocated `RealmId`, and `Default` cannot allocate one (the
// allocator lives in `js_vm::persistent`, a different crate). Callers build a
// realm through `Realm::new(id)` with an id minted by the engine, or through
// `RealmContext::fresh(id)`.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn realm_constructs() {
        // A realm always carries a real, non-zero engine id; forge one for the
        // unit test (the value is irrelevant here — `Realm::new` only stores it).
        let id = RealmId::from_raw(1).expect("non-zero test id");
        let _r = Realm::new(id);
    }
}
