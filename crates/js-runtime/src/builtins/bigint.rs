//! `Bigint` global / prototype / constructor.
//!
//! TODO: spec-conformant builtins for the `bigint` family.

use crate::realm::Realm;

/// Install the bigint built-ins into `realm`.
///
/// See `number::install` for why the `%BigIntPrototype%` methods live in
/// `js_vm::builtins::install_wrapper_prototype_methods`. Note BigInt has no
/// global constructor yet (only primitive literals exist), so the
/// constructor `prototype` wiring is skipped for BigInt; the proto still
/// receives valueOf/toString/@@toStringTag.
pub fn install(_realm: &mut Realm) {}
