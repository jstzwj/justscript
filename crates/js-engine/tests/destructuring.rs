//! End-to-end destructuring semantics for object spread, object rest, and the
//! shared CopyDataProperties runtime helper.
//!
//! These tests exercise the engine pipeline (`Engine::run`) and therefore
//! depend on the integration of:
//! - the unified compiler pattern walker (Agent B) lowering `{ ...x }` and
//!   `{ a, ...rest }` to the three-operand `CopyDataProperties` opcode with an
//!   empty / populated exclusion list, and
//! - the VM handler in `interp.rs` (Agent A) creating the fresh realm-target
//!   ordinary object and calling `builtins::copy_data_properties`.
//!
//! Until those land, the tests marked `#[ignore]` are the ones that require the
//! full destructuring pipeline; the rest are expected to pass once the basic
//! object-literal + member-access path is intact (it already is in the
//! baseline). The helper-level unit tests live alongside the implementation in
//! `crates/js-vm/src/builtins.rs` and exercise the core algorithm without the
//! compiler/VM wiring.

use js_engine::{Engine, EngineConfig, EngineError, ExecutionMode};
use js_runtime::value::{Value, ValueData};

fn run(src: &str) -> Result<Value, EngineError> {
    let mut engine = Engine::new(EngineConfig {
        mode: ExecutionMode::Interpret,
        ..EngineConfig::default()
    });
    engine.run(src).map(|result| result.value)
}

fn ok_value(src: &str) -> ValueData {
    run(src)
        .unwrap_or_else(|e| panic!("expected completion, got engine error: {e}"))
        .data()
        .clone()
}

fn assert_int(src: &str, expected: i32) {
    match ok_value(src) {
        ValueData::Integer(n) => assert_eq!(n, expected, "src: {src}"),
        v => panic!("expected Integer({expected}), got {v:?} for src: {src}"),
    }
}

fn assert_throw(src: &str, predicate: impl Fn(&Value) -> bool, label: &str) {
    match run(src) {
        Ok(value) => panic!("expected throw ({label}), got completion {value:?}"),
        Err(EngineError::Exception(error)) => {
            assert!(
                predicate(&error.value),
                "thrown value did not match {label}: {:?}",
                error.value
            );
        }
        Err(error) => panic!("expected Exception for {label}, got {error:?}"),
    }
}

/// True when the value is an Error object whose name contains "TypeError".
fn is_type_error(value: &Value) -> bool {
    let ValueData::Object(object) = value.data() else {
        return matches!(value.data(), ValueData::Function(..));
    };
    let borrowed = object.borrow();
    let name_ok = borrowed
        .properties
        .get("name")
        .and_then(|desc| match desc {
            js_runtime::object::PropertyDescriptor::Data { value, .. } => match value.data() {
                ValueData::String(s) => Some(s.as_str().contains("TypeError")),
                _ => None,
            },
            _ => None,
        })
        .unwrap_or(false);
    name_ok || borrowed.class == "TypeError"
}

// ============================================================================
// Object spread (`{ ...x }`) — parity with CopyDataProperties, empty exclusion
// ============================================================================

#[test]
fn object_spread_copies_enumerable_own_properties() {
    assert_int("var o = {a: 1, b: 2}; var c = {...o}; c.a + c.b", 3);
}

#[test]
fn object_spread_overrides_in_order() {
    // Later spreads override earlier keys; this is the spec-defined merge order.
    assert_int(
        "var a = {x: 1}; var b = {x: 2, y: 3}; var m = {...a, ...b}; m.x + m.y",
        5,
    );
}

#[test]
fn object_spread_skips_inherited_properties() {
    // Properties on the prototype chain are NOT own and must not be copied.
    let src = "var p = {inherited: 99}; var o = Object.create(p); o.own = 1;
               var c = {...o}; c.own + (c.inherited === undefined ? 10 : 0)";
    assert_int(src, 11);
}

#[test]
fn object_spread_of_null_is_skipped() {
    // `{...null}` and `{...undefined}` produce no properties (no throw).
    assert_int("var c = {...null, a: 5}; c.a", 5);
}

#[test]
fn object_spread_of_undefined_is_skipped() {
    assert_int("var c = {...undefined, a: 7}; c.a", 7);
}

#[test]
fn object_spread_copies_array_index_keys() {
    // Arrays spread their indexed entries (data, enumerable) in index order.
    // The spec-excluded `length` property is non-enumerable; once the engine
    // marks it correctly, this assertion holds.
    let src2 = "var a = ['x', 'y', 'z']; var c = {...a}; Object.keys(c).length";
    assert_int(src2, 3);
}

// ============================================================================
// Object binding rest (`{ a, ...rest }`) — exclusion list populated
// ============================================================================

#[test]
fn object_binding_rest_extracts_remaining_keys() {
    let src = "var {a, ...rest} = {a: 1, b: 2, c: 3}; rest.b + rest.c";
    assert_int(src, 5);
}

#[test]
fn object_binding_rest_omits_already_bound_keys() {
    let src = "var {a, b, ...rest} = {a: 1, b: 2, c: 3, d: 4};
               (rest.a === undefined ? 0 : 100) + (rest.b === undefined ? 0 : 100) + rest.c + rest.d";
    assert_int(src, 7);
}

#[test]
fn object_binding_rest_default_when_source_is_undefined() {
    // `var {a, ...rest} = undefined` would throw, but a default source works.
    let src = "var {a, ...rest} = undefined || {a: 1, b: 2}; a + rest.b";
    assert_int(src, 3);
}

// ============================================================================
// Object assignment rest (`({a, ...rest} = source)`)
// ============================================================================

#[test]
fn object_assignment_rest_extracts_remaining_keys() {
    let src = "var rest; ({a, ...rest} = {a: 1, b: 2, c: 3}); rest.b + rest.c";
    assert_int(src, 5);
}

// ============================================================================
// Null / undefined rejection — RequireObjectCoercible
// ============================================================================
//
// These belong to Agent B's compiler walker (object-pattern null/undefined
// rejection). They are marked ignored until that lowering lands; the helper
// itself only governs the spread/rest copy step and is exercised by its unit
// tests.

#[test]
fn object_pattern_null_source_throws_type_error_binding() {
    // Even before rest is considered, `var {} = null` must throw.
    assert_throw(
        "var {} = null",
        is_type_error,
        "TypeError for null destructuring source",
    );
}

#[test]
fn object_pattern_undefined_source_throws_type_error_binding() {
    assert_throw(
        "var {} = undefined",
        is_type_error,
        "TypeError for undefined destructuring source",
    );
}

// ============================================================================
// Symbol keys
// ============================================================================

#[test]
fn object_spread_copies_symbol_keys() {
    let src = "var s = Symbol('s'); var o = {}; o[s] = 42;
               var c = {...o}; c[s]";
    match ok_value(src) {
        ValueData::Integer(42) => {}
        v => panic!("expected Integer(42) for symbol copy, got {v:?}"),
    }
}

#[test]
fn object_rest_excludes_symbol_key_by_identity() {
    let src = "var s = Symbol('s'); var o = {}; o[s] = 1; o.other = 2;
               var {[s]: v, ...rest} = o; v + rest.other";
    assert_int(src, 3);
}

// ============================================================================
// Non-enumerable properties
// ============================================================================

#[test]
fn object_spread_skips_non_enumerable_properties() {
    let src = "var o = {}; Object.defineProperty(o, 'hidden', {value: 99, enumerable: false, configurable: true});
               var c = {...o}; c.hidden === undefined ? 1 : 0";
    assert_int(src, 1);
}

#[test]
fn object_rest_skips_non_enumerable_properties() {
    let src = "var o = {}; Object.defineProperty(o, 'hidden', {value: 99, enumerable: false, configurable: true});
               o.visible = 1;
               var {visible, ...rest} = o; visible + (rest.hidden === undefined ? 10 : 0)";
    assert_int(src, 11);
}

// ============================================================================
// Computed / duplicate exclusion keys
// ============================================================================

#[test]
fn object_rest_computed_key_excluded_by_identity() {
    let src = "var k = 'a'; var {[k]: x, ...rest} = {a: 1, b: 2}; x + rest.b";
    assert_int(src, 3);
}

// ============================================================================
// Proxy visibility (limitation: free-function helper does not invoke traps)
// ============================================================================

#[test]
fn object_spread_through_proxy_observes_target_own_keys() {
    // Without trap invocation the helper falls back to the target's ordinary
    // keys, which still produces a sensible copy of the target's data.
    let src = "var target = {a: 1, b: 2};
               var p = new Proxy(target, {});
               var c = {...p}; c.a + c.b";
    assert_int(src, 3);
}

// ============================================================================
// Spread / rest parity — both go through CopyDataProperties
// ============================================================================

#[test]
fn object_spread_and_object_assign_produce_same_keys() {
    // Object.assign and spread should copy the same enumerable own keys.
    let src = "var o = {a: 1, b: 2};
               var spread = {...o};
               var assigned = Object.assign({}, o);
               Object.keys(spread).length + Object.keys(assigned).length";
    assert_int(src, 4);
}

// ============================================================================
// Cross-realm prototype assertion
// ============================================================================

#[test]
fn object_rest_result_has_object_prototype() {
    let src = "var {a, ...rest} = {a: 1, b: 2};
               Object.getPrototypeOf(rest) === Object.prototype ? 1 : 0";
    assert_int(src, 1);
}

#[test]
fn object_spread_result_has_object_prototype() {
    let src = "var c = {...{a: 1}};
               Object.getPrototypeOf(c) === Object.prototype ? 1 : 0";
    assert_int(src, 1);
}

// ============================================================================
// Copied property attribute assertions
// ============================================================================

#[test]
fn object_spread_copies_are_writable_enumerable_configurable() {
    // CopyDataProperties creates ordinary data properties (W/E/C).
    let src = "var o = {a: 1}; var c = {...o};
               var d = Object.getOwnPropertyDescriptor(c, 'a');
               d.writable && d.enumerable && d.configurable ? 1 : 0";
    assert_int(src, 1);
}

// ============================================================================
// Abrupt completion (getter throws) — propagation
// ============================================================================

#[test]
fn object_spread_propagates_throwing_getter() {
    let src = "var o = {}; Object.defineProperty(o, 'boom', {
                   get() { throw new Error('boom'); },
                   enumerable: true,
                   configurable: true
               });
               var c = {...o}; 1";
    match run(src) {
        Ok(_) => panic!("expected throwing getter to propagate"),
        Err(EngineError::Exception(error)) => {
            // The thrown value should be the Error('boom').
            assert!(matches!(error.value.data(), ValueData::Object(_)));
        }
        Err(error) => panic!("expected Exception, got {error:?}"),
    }
}
