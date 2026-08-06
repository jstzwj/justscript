//! `Boolean` global / prototype / constructor.
//!
//! TODO: spec-conformant builtins for the `boolean` family.

use crate::realm::Realm;

/// Install the boolean built-ins into `realm`.
///
/// See `number::install` for why the `%BooleanPrototype%` methods and the
/// `Boolean.prototype` constructor wiring live in
/// `js_vm::builtins::install_wrapper_prototype_methods` rather than here
/// (js-vm → js-runtime dependency is one-way; the method natives are js-vm
/// ids).
pub fn install(_realm: &mut Realm) {}
