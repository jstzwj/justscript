//! Per-realm and per-invocation execution state.

use crate::code::RealmId;
use crate::realm::Realm;
use crate::value::Value;
use std::cell::RefCell;
use std::rc::Rc;

/// Long-lived per-realm context: owns the [`Realm`] and any realm-wide caches
/// the backends share (e.g. interned strings, compiled functions).
///
/// `Clone` shares the underlying realm (the `Rc<RefCell<Realm>>` is cloned, not
/// the realm's contents), so a cloned `RealmContext` preserves the realm's
/// [`RealmId`] — it is NEVER reallocated. This is what makes a fresh
/// `Interpreter` built from a cloned context resolve per-realm caches (e.g. the
/// template cache) against the SAME realm as its siblings.
#[derive(Clone)]
pub struct RealmContext {
    pub realm: Rc<RefCell<Realm>>,
}

impl RealmContext {
    pub fn new(realm: Realm) -> RealmContext {
        RealmContext {
            realm: Rc::new(RefCell::new(realm)),
        }
    }

    /// Build a context around a freshly-created realm carrying the given
    /// engine-allocated [`RealmId`]. The id MUST come from the engine's
    /// `PersistentVmState` allocator; it is the realm's identity for its entire
    /// lifetime (see [`Realm::new`]).
    pub fn fresh(realm_id: RealmId) -> RealmContext {
        RealmContext::new(Realm::new(realm_id))
    }
}

// NOTE: `RealmContext` deliberately has NO `Default` impl. Constructing one
// requires a `RealmId`, and `Default` cannot allocate one (the allocator lives
// in `js_vm::persistent`). Callers go through `RealmContext::fresh(id)` or
// `RealmContext::new(realm)` with an id minted by the engine.

/// A single stack frame's execution state. The interpreter and the JIT/AOT
/// runtime both maintain a logical [`ExecutionContext`] per in-flight call so
/// that backtraces, error unwind and debugging share one representation.
#[derive(Clone, Debug, Default)]
pub struct ExecutionContext {
    /// The `this` binding for this frame.
    pub this_binding: Value,
    /// The function being executed, if any.
    pub function: Option<Value>,
    /// A user-visible function name for backtraces.
    pub function_name: String,
    /// Depth in the call stack (0 = top-level).
    pub depth: u32,
}
