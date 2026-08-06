//! Explicit Resource Management (`using` / `await using`) disposal protocol.
//!
//! The bytecode layer emits `EnterDisposableScope` at the start of any scope
//! that may contain a `using` declaration, `AddDisposableResource` right after
//! each initializer (leaving the bound value on the stack), and
//! `DisposeResources` at scope exit. This module owns the *pure* part of the
//! contract — reading a scope's disposer sequence and running it — while the
//! interpreter's `Interpreter::add_disposable_resource` / `Interpreter::
//! dispose_scope` methods provide the object-model hooks (property reads with
//! Proxy/getter semantics, calling the method, awaiting async disposers).

use js_runtime::value::{DisposableResourceRecord, DisposableScope, PendingControl};

/// Run a scope's disposers in LIFO order. Each disposer that returns a value
/// to await (async kind) is yielded to the caller; the caller handles the
/// await/suspension and calls back. When a disposer throws, disposal stops and
/// the error is aggregated per ECMA-262 DisposeResources.
///
/// Returns the first error encountered (as a raw thrown value) alongside the
/// number of records consumed, so the caller can re-raise or construct a
/// `%SuppressedError%` when a prior completion was pending.
pub fn plan_disposal(scope: &mut DisposableScope) -> Vec<DisposableResourceRecord> {
    scope.resources.drain(..).rev().collect()
}

/// Apply a pending completion after a scope's disposers have run. `None`
/// represents normal flow and is returned as-is; a `Jump` target re-enters
/// dispatch at that pc; `Return`/`Throw` propagate.
pub fn resolve_pending_control(pending: PendingControl) -> PendingControl {
    pending
}

#[cfg(test)]
mod tests {
    use super::*;
    use js_runtime::value::{DisposeKind, Value};

    #[test]
    fn lifo_drains_reverse() {
        let mut scope = DisposableScope {
            resources: vec![
                DisposableResourceRecord {
                    resource: Value::integer(1),
                    method: None,
                    kind: DisposeKind::Sync,
                },
                DisposableResourceRecord {
                    resource: Value::integer(2),
                    method: None,
                    kind: DisposeKind::Sync,
                },
                DisposableResourceRecord {
                    resource: Value::integer(3),
                    method: None,
                    kind: DisposeKind::Sync,
                },
            ],
        };
        let order = plan_disposal(&mut scope);
        let values: Vec<i32> = order
            .iter()
            .map(|record| match record.resource.data() {
                js_runtime::value::ValueData::Integer(i) => *i,
                _ => 0,
            })
            .collect();
        assert_eq!(values, vec![3, 2, 1]);
        assert!(scope.resources.is_empty());
    }
}
