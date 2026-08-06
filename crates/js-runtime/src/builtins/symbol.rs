//! `Symbol` global / prototype / constructor.
//!
//! TODO: spec-conformant builtins for the `symbol` family.

use crate::realm::Realm;

/// Install the symbol built-ins into `realm`.
///
/// See `number::install` for why the `%SymbolPrototype%` methods and the
/// `Symbol.prototype` constructor wiring live in
/// `js_vm::builtins::install_wrapper_prototype_methods` rather than here
/// (js-vm → js-runtime dependency is one-way; the method natives are js-vm
/// ids).
pub fn install(_realm: &mut Realm) {}
