//! A *realm*: the global environment, the global object, and the root
//! prototypes that every script in that realm shares.
//!
//! Mirrors the spec's *Record* of the same name. The interpreter, JIT and AOT
//! backends all execute against a [`Realm`].

use crate::builtins;
use crate::object::JsObject;
use crate::value::{Cell, Value};
use std::cell::RefCell;
use std::collections::HashMap;

pub struct Realm {
    /// The global object (`globalThis`).
    pub global_object: JsObject,
    /// Named globals cached for fast lookup during startup.
    pub globals: HashMap<String, Value>,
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
    /// `%ObjectPrototype%`.
    pub object_proto: Option<JsObject>,
    /// `%FunctionPrototype%`.
    pub function_proto: Option<JsObject>,
    /// `%ArrayPrototype%`.
    pub array_proto: Option<JsObject>,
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
    /// `%AbstractModuleSourcePrototype%`: the prototype of every host-created
    /// ModuleSource object, so `moduleSource instanceof $262.AbstractModuleSource`
    /// resolves through the real prototype chain (not the legacy
    /// `constructor_chain` identity table). Bootstrapped in the interpreter
    /// intrinsics block alongside the other wrapper prototypes.
    pub abstract_module_source_proto: Option<JsObject>,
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
    /// Create a fresh realm with all built-ins installed.
    pub fn new() -> Realm {
        let mut realm = Realm {
            global_object: crate::object::ObjectData::new_handle(),
            globals: HashMap::new(),
            global_lexical: RefCell::new(GlobalLexicalRecord::default()),
            object_proto: None,
            function_proto: None,
            array_proto: None,
            string_proto: None,
            number_proto: None,
            boolean_proto: None,
            symbol_proto: None,
            bigint_proto: None,
            abstract_module_source_proto: None,
            throw_type_error: None,
            array_iterator_fn: None,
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
    bindings: HashMap<String, Cell>,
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

impl Default for Realm {
    fn default() -> Realm {
        Realm::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn realm_constructs() {
        let _r = Realm::new();
    }
}
