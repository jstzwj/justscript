//! `Number` global / prototype / constructor.
//!
//! TODO: spec-conformant builtins for the `number` family.

use crate::realm::Realm;

/// Install the number built-ins into `realm`.
///
/// The `%NumberPrototype%` methods (valueOf/toString/constructor) and the
/// `Number.prototype` constructor wiring are installed in
/// `js_vm::builtins::install_wrapper_prototype_methods`, not here: those
/// methods resolve to js-vm native ids (WRAPPER_PROTO_VALUE_OF etc.), and
/// js-runtime cannot depend on js-vm (the dependency is one-way:
/// js-vm → js-runtime). The proto handles themselves are created in
/// `js_vm::interp::Interpreter::new`.
pub fn install(_realm: &mut Realm) {}
