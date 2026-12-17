//! Permanent gates for Stage 10A: the shared ToPrimitive / numeric-coercion
//! trunk. Every arithmetic / relational / (loose) equality / bitwise / shift /
//! unary-numeric operator and `ToPropertyKey` route through ONE fallible
//! `to_primitive`, which invokes `@@toPrimitive` / `valueOf` / `toString` and
//! propagates abrupt completions. These pin the contracts the runtime-phase
//! conformance tests exercise; each MUST fail if the operators regress to the
//! pre-10A pure-function path (objects → NaN/0/false, Symbol → silent NaN).
//!
//! Covered: hint order (number/string), `@@toPrimitive` (hint passed / not
//! callable / returns object), fallback-returns-object → TypeError, getter &
//! Proxy abrupt propagation, left→right conversion order, valueOf called once,
//! try/catch around conversion, string-concat precedence, relational (string
//! vs numeric, NaN), bitwise ToInt32, compound-assignment through the same
//! opcode, Symbol/BigInt errors, `==` default hint, strict-equality unchanged,
//! and ToPropertyKey converging with the operator path.

use js_engine::{Engine, ExecutionOutcome};

/// Run a (sync) script with the test262 harness; `true` iff it completed with
/// no uncaught throw — an `assert.sameValue` mismatch throws `Test262Error`, so
/// a contract violation surfaces as `Failed`.
fn sync_pass(src: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    matches!(engine.execute(src), ExecutionOutcome::Completed(_))
}

/// Run an async script; `true` iff `$DONE()` was called with no error.
fn async_pass(src: &str) -> bool {
    let mut engine = Engine::default_interpreter();
    engine.install_test262_harness();
    engine.execute(src);
    engine.test262_done_called() && engine.test262_done_error().is_none()
}

/// Assert that `expr` throws a `TypeError`; the wrapper stores the outcome in a
/// variable so the eval-completion quirk for `try/catch` values does not apply.
fn throws_typeerror(expr: &str) -> bool {
    sync_pass(&format!(
        "var t = false;\n\
         try {{ {expr}; }} catch (e) {{ t = e instanceof TypeError; }}\n\
         assert.sameValue(t, true, {expr:?} + ' must throw TypeError');"
    ))
}

// ---- hint order --------------------------------------------------------

#[test]
fn hint_number_prefers_value_of() {
    assert!(sync_pass(
        "assert.sameValue(({valueOf: function(){return 7}, toString: function(){return 9}}) - 0, 7);"
    ));
}

#[test]
fn hint_string_for_computed_field_name() {
    // Computed class field names go through `to_property_key_value`, which uses
    // the shared ToPrimitive with the String hint — so `toString` wins over
    // `valueOf`. (Computed *member access* `o[expr]` still uses the pure
    // `prop_name` path and is a separate, deferred refactor.)
    assert!(sync_pass(
        "var C = class { [{valueOf: function(){return 1}, toString: function(){return 'k'}}] = 1; };\n\
         assert.sameValue(new C().k, 1);"
    ));
}

// ---- @@toPrimitive ----------------------------------------------------

#[test]
fn to_primitive_receives_default_hint_for_plus() {
    assert!(sync_pass(
        "var h;\n\
         var o = { [Symbol.toPrimitive](x) { h = x; return 1; } };\n\
         o + 0;\n\
         assert.sameValue(h, 'default');"
    ));
}

#[test]
fn to_primitive_receives_number_hint_for_arithmetic() {
    assert!(sync_pass(
        "var o = { [Symbol.toPrimitive](x) { return x === 'number' ? 5 : 9; } };\n\
         assert.sameValue(o * 1, 5);"
    ));
}

#[test]
fn to_primitive_string_hint_for_computed_field_name() {
    assert!(sync_pass(
        "var h;\n\
         class C { [{ [Symbol.toPrimitive](x) { h = x; return 's'; } }] = 1; }\n\
         assert.sameValue(h, 'string');"
    ));
}

#[test]
fn to_primitive_not_callable_throws_type_error() {
    assert!(throws_typeerror(
        "var o = {}; o[Symbol.toPrimitive] = 1; o + 0"
    ));
}

#[test]
fn to_primitive_returning_object_throws_type_error() {
    assert!(throws_typeerror(
        "var o = { [Symbol.toPrimitive](){ return {}; } }; o + 0"
    ));
}

// ---- OrdinaryToPrimitive fallback -------------------------------------

#[test]
fn fallback_neither_returns_primitive_throws_type_error() {
    assert!(throws_typeerror(
        "1 + {valueOf: function(){return {}}, toString: function(){return {}}}"
    ));
}

#[test]
fn value_of_getter_abrupt_propagates() {
    assert!(sync_pass(
        "var o = {};\n\
         Object.defineProperty(o, 'valueOf', { get: function(){ throw 'boom'; } });\n\
         var r;\n\
         try { r = o + 0; } catch (e) { r = e; }\n\
         assert.sameValue(r, 'boom');"
    ));
}

#[test]
fn proxy_value_of_trap_invoked() {
    assert!(sync_pass(
        "var p = new Proxy({}, { get: function(t, k){\n\
         \x20\x20if (k === 'valueOf') return function(){return 42;};\n\
         \x20\x20return undefined;\n\
         }});\n\
         assert.sameValue(p + 0, 42);"
    ));
}

#[test]
fn proxy_to_primitive_trap_invoked_async() {
    assert!(async_pass(
        "var p = new Proxy({}, { get: function(t, k){\n\
         \x20\x20if (k === Symbol.toPrimitive) return function(h){ return 'proxy:' + h; };\n\
         \x20\x20return undefined;\n\
         }});\n\
         Promise.resolve().then(function(){\n\
         \x20\x20if (p + '' === 'proxy:default') $DONE(); else $DONE(p + '');\n\
         });"
    ));
}

// ---- observable conversion order --------------------------------------

#[test]
fn left_then_right_conversion_order() {
    assert!(sync_pass(
        "var log = '';\n\
         var L = { [Symbol.toPrimitive](){ log += 'L'; return 1; } };\n\
         var R = { [Symbol.toPrimitive](){ log += 'R'; return 2; } };\n\
         L + R;\n\
         assert.sameValue(log, 'LR');"
    ));
}

#[test]
fn value_of_called_once_per_operand() {
    assert!(sync_pass(
        "var n = 0;\n\
         var o = { valueOf: function(){ n++; return 1; } };\n\
         o + 0;\n\
         assert.sameValue(n, 1);"
    ));
}

#[test]
fn conversion_throw_is_catchable() {
    assert!(sync_pass(
        "var r;\n\
         try { 1 + { valueOf: function(){ throw 'x'; } }; } catch (e) { r = e; }\n\
         assert.sameValue(r, 'x');"
    ));
}

// ---- `+` string-vs-numeric --------------------------------------------

#[test]
fn string_concat_precedence() {
    assert!(sync_pass("assert.sameValue(1 + 2 + '3', '33');"));
}

#[test]
fn template_literal_uses_string_hint_once() {
    assert!(sync_pass(
        "var valueOfCalls = 0; var toStringCalls = 0;\n\
         var value = { valueOf: function(){ valueOfCalls++; return 1; },\n\
                       toString: function(){ toStringCalls++; return 'X'; } };\n\
         assert.sameValue(`${value}`, 'X');\n\
         assert.sameValue(valueOfCalls, 0);\n\
         assert.sameValue(toStringCalls, 1);"
    ));
}

#[test]
fn string_numeric_subtraction_parses() {
    assert!(sync_pass(
        "assert.sameValue('5' - 2, 3); assert.sameValue('3' * 2, 6);"
    ));
}

#[test]
fn unary_minus_preserves_negative_zero() {
    assert!(sync_pass(
        "assert.sameValue(-0, -0); assert.sameValue(1 / -0, -Infinity);"
    ));
}

#[test]
fn number_static_constants_have_standard_values_and_attributes() {
    assert!(sync_pass(
        r#"
        assert.sameValue(Number.POSITIVE_INFINITY, Infinity);
        assert.sameValue(Number.NEGATIVE_INFINITY, -Infinity);
        assert.sameValue(Number.NaN !== Number.NaN, true);
        assert.sameValue(Number.MIN_VALUE > 0, true);
        var d = Object.getOwnPropertyDescriptor(Number, 'MAX_VALUE');
        assert.sameValue(d.writable, false);
        assert.sameValue(d.enumerable, false);
        assert.sameValue(d.configurable, false);
        "#,
    ));
}

// ---- relational comparison --------------------------------------------

#[test]
fn relational_both_string_lexicographic() {
    assert!(sync_pass(
        "assert.sameValue('10' < '9', true);\n\
         assert.sameValue('abc' < 'abd', true);"
    ));
}

#[test]
fn relational_numeric() {
    assert!(sync_pass(
        "assert.sameValue('10' < 9, false); assert.sameValue(2 < 3, true);"
    ));
}

#[test]
fn nan_relational_is_false() {
    assert!(sync_pass(
        "assert.sameValue(NaN < 1, false);\n\
         assert.sameValue(NaN > 1, false);\n\
         assert.sameValue(NaN <= 0, false);\n\
         assert.sameValue(NaN >= 0, false);"
    ));
}

// ---- bitwise / shift ---------------------------------------------------

#[test]
fn bitwise_to_int32() {
    assert!(sync_pass(
        "assert.sameValue(5.9 | 0, 5); assert.sameValue(7.3 & 6, 6);"
    ));
}

#[test]
fn unsigned_right_shift() {
    assert!(sync_pass("assert.sameValue((-1) >>> 0, 4294967295);"));
}

#[test]
fn bitwise_on_object_with_value_of() {
    assert!(sync_pass(
        "assert.sameValue(({valueOf: function(){return 6;}} | 2), 6);\n\
         assert.sameValue(({valueOf: function(){return 9;}} >> 1), 4);"
    ));
}

// ---- compound assignment (reuses the binary opcode) -------------------

#[test]
fn compound_add_reuses_op_add() {
    assert!(sync_pass(
        "var y = 1; y += 3; assert.sameValue(y, 4);\n\
         var x = 1; x += {valueOf: function(){return 5;}}; assert.sameValue(x, 6);"
    ));
}

// ---- Symbol / BigInt ---------------------------------------------------

#[test]
fn symbol_plus_number_throws_type_error() {
    assert!(throws_typeerror("Symbol() + 1"));
}

#[test]
fn symbol_plus_string_throws_type_error() {
    assert!(throws_typeerror("Symbol() + 'x'"));
}

#[test]
fn symbol_loose_equals_never_throws() {
    assert!(sync_pass(
        "assert.sameValue(Symbol() == 1, false);\n\
         assert.sameValue(Symbol() == 'x', false);\n\
         assert.sameValue(Symbol() == Symbol(), false);"
    ));
}

// ---- `==` default hint & strict-equality unchanged --------------------

#[test]
fn loose_equals_uses_default_hint() {
    assert!(sync_pass(
        "var o = { [Symbol.toPrimitive](h){ return h === 'default' ? 1 : 0; } };\n\
         assert.sameValue(o == 1, true);"
    ));
}

#[test]
fn loose_equals_null_and_undefined() {
    assert!(sync_pass(
        "assert.sameValue(null == undefined, true);\n\
         assert.sameValue(undefined == null, true);\n\
         assert.sameValue(null == 0, false);"
    ));
}

#[test]
fn strict_equals_unchanged() {
    assert!(sync_pass(
        "assert.sameValue(1 === 1, true);\n\
         assert.sameValue('1' === 1, false);\n\
         var o = {}; assert.sameValue(o === o, true);\n\
         assert.sameValue(o === {}, false);"
    ));
}

// ---- ToPropertyKey converges with the operator path -------------------

#[test]
fn plain_object_key_is_object_object() {
    assert!(sync_pass(
        "var o = {};\n\
         o['[object Object]'] = 1;\n\
         assert.sameValue(o[{}], 1);"
    ));
}

// =====================================================================
// Stage 10A.1 gates: real Object.prototype methods, ToPropertyKey at every
// member-access site, Number()/String() via the shared trunk, StringToNumber
// radix prefixes, and BigInt arithmetic/compare/equality/bitwise.
// =====================================================================

// ---- Object.prototype fallback (D.1 net removed) ----

#[test]
fn object_proto_overwrite_then_plus_throws_type_error() {
    // With valueOf/toString overwritten to non-callables, an ordinary object
    // has NO primitive conversion → TypeError (not the old "[object Object]").
    assert!(throws_typeerror(
        "Object.prototype.valueOf = 1; Object.prototype.toString = 2; ({}) + 0"
    ));
}

#[test]
fn object_proto_to_string_tags() {
    assert!(sync_pass(
        "var ts = ({}).toString;\n\
         assert.sameValue(ts.call([]), '[object Array]');\n\
         assert.sameValue(ts.call(function(){}), '[object Function]');\n\
         assert.sameValue(ts.call(1), '[object Number]');\n\
         assert.sameValue(ts.call('s'), '[object String]');\n\
         assert.sameValue(ts.call(true), '[object Boolean]');\n\
         assert.sameValue(ts.call(null), '[object Null]');\n\
         assert.sameValue(ts.call(undefined), '[object Undefined]');\n\
         assert.sameValue(ts.call({}), '[object Object]');"
    ));
}

#[test]
fn array_and_error_to_string_real_methods() {
    assert!(sync_pass(
        "assert.sameValue([1,2,3].toString(), '1,2,3');\n\
         assert.sameValue(String(new TypeError('boom')), 'TypeError: boom');\n\
         assert.sameValue(String(new Error()), 'Error');"
    ));
}

// ---- ToPropertyKey at every member-access site ----

#[test]
fn computed_get_runs_to_string_key() {
    assert!(sync_pass(
        "var o = {x: 7};\n\
         assert.sameValue(o[{valueOf:function(){return 1}, toString:function(){return 'x'}}], 7);"
    ));
}

#[test]
fn computed_get_runs_conversion_once() {
    // The reviewer's exact case: `o[k] + ':' + n` must be "7:1".
    assert!(sync_pass(
        "var n = 0;\n\
         var k = { toString(){ n++; return 'x'; } };\n\
         var o = {x: 7};\n\
         assert.sameValue(o[k] + ':' + n, '7:1');"
    ));
}

#[test]
fn computed_get_symbol_to_primitive_string_hint() {
    assert!(sync_pass(
        "var h;\n\
         var k = { [Symbol.toPrimitive](x){ h = x; return 'p'; } };\n\
         var o = {p: 9};\n\
         o[k];\n\
         assert.sameValue(h, 'string');"
    ));
}

#[test]
fn computed_set_property_key() {
    assert!(sync_pass(
        "var o = {};\n\
         o[{toString:function(){return 'k'}}] = 5;\n\
         assert.sameValue(o.k, 5);\n\
         assert.sameValue(o['k'], 5);"
    ));
}

#[test]
fn in_operator_property_key() {
    assert!(sync_pass(
        "var o = {x: 1};\n\
         assert.sameValue({toString:function(){return 'x'}} in o, true);\n\
         assert.sameValue({toString:function(){return 'y'}} in o, false);"
    ));
}

#[test]
fn delete_property_key() {
    assert!(sync_pass(
        "var o = {x: 1};\n\
         delete o[{toString:function(){return 'x'}}];\n\
         assert.sameValue('x' in o, false);"
    ));
}

#[test]
fn object_define_property_uses_to_property_key() {
    assert!(sync_pass(
        "var o = {};\n\
         Object.defineProperty(o, {toString:function(){return 'm'}}, {value: 8, configurable: true});\n\
         assert.sameValue(o.m, 8);"
    ));
}

#[test]
fn computed_key_getter_abrupt_propagates() {
    assert!(sync_pass(
        "var o = {};\n\
         Object.defineProperty(o, 'toString', {get(){throw 'boom'}});\n\
         var r;\n\
         try { ({})[o]; } catch (e) { r = e; }\n\
         assert.sameValue(r, 'boom');"
    ));
}

// ---- Number() / String() through shared ToPrimitive ----

#[test]
fn number_builtin_runs_conversion() {
    assert!(sync_pass(
        "assert.sameValue(Number({valueOf:function(){return 7}}), 7);\n\
         assert.sameValue(Number({toString:function(){return '3'}}), 3);\n\
         assert.sameValue(Number(), 0);\n\
         assert.sameValue(Number(undefined), NaN);"
    ));
}

#[test]
fn new_number_runs_conversion() {
    assert!(sync_pass(
        "assert.sameValue((new Number({valueOf:function(){return 7}})).valueOf(), 7);"
    ));
}

#[test]
fn string_builtin_runs_conversion() {
    assert!(sync_pass(
        "assert.sameValue(String({toString:function(){return 'X'}}), 'X');\n\
         assert.sameValue(String([1,2,3]), '1,2,3');\n\
         assert.sameValue(String(new TypeError('boom')), 'TypeError: boom');\n\
         assert.sameValue(String(), '');"
    ));
}

#[test]
fn string_builtin_symbol_does_not_throw() {
    // String(Symbol()) returns the descriptive string; ToString(Symbol) throws.
    assert!(sync_pass(
        "assert.sameValue(String(Symbol('s')), 'Symbol(s)');"
    ));
}

#[test]
fn compound_member_to_property_key_runs_once() {
    // `base[p] op= v` converts the key exactly once across the get+set.
    assert!(sync_pass(
        "var n = 0;\n\
         var base = {};\n\
         var p = { toString(){ n++; return 'k'; } };\n\
         base[p] ^= 0;\n\
         assert.sameValue(n, 1);\n\
         base.k = 5;\n\
         base[p] += 3;\n\
         assert.sameValue(base.k, 8);\n\
         assert.sameValue(n, 2);"
    ));
}

#[test]
fn compound_member_null_base_throws_before_key_conversion() {
    // A null base raises TypeError BEFORE ToPropertyKey, even for `+=`/`++`.
    assert!(throws_typeerror("null[{ toString(){ throw 'x'; } }] += 0"));
    assert!(throws_typeerror("null[{ toString(){ throw 'x'; } }]++"));
}

#[test]
fn increment_member_to_property_key_runs_once() {
    assert!(sync_pass(
        "var n = 0;\n\
         var o = {k: 5};\n\
         var p = { toString(){ n++; return 'k'; } };\n\
         o[p]++;\n\
         assert.sameValue(o.k, 6);\n\
         assert.sameValue(n, 1);"
    ));
}

// ---- StringToNumber radix prefixes ----

#[test]
fn string_to_number_radix_prefixes() {
    assert!(sync_pass(
        "assert.sameValue('0x10' - 0, 16);\n\
         assert.sameValue('0b101' - 0, 5);\n\
         assert.sameValue('0o17' - 0, 15);\n\
         assert.sameValue(' 0xff ' - 0, 255);\n\
         assert.sameValue('-0x10' - 0, NaN);\n\
         assert.sameValue('+0b1' - 0, NaN);\n\
         assert.sameValue(Number('0b1'), 1);\n\
         assert.sameValue(Number('not-a-number'), NaN);"
    ));
}

// ---- BigInt ----

#[test]
fn bigint_typeof_and_string() {
    assert!(sync_pass(
        "assert.sameValue(typeof 1n, 'bigint');\n\
         assert.sameValue(typeof (-1n), 'bigint');\n\
         assert.sameValue(String(-1n), '-1');\n\
         assert.sameValue(String(1n), '1');\n\
         assert.sameValue(String(0x10n), '16');\n\
         assert.sameValue(`${1n}`, '1');"
    ));
}

#[test]
fn bigint_arithmetic() {
    assert!(sync_pass(
        "assert.sameValue(1n + 2n, 3n);\n\
         assert.sameValue(5n * 3n, 15n);\n\
         assert.sameValue(7n / 2n, 3n);\n\
         assert.sameValue(7n % 3n, 1n);\n\
         assert.sameValue(10n - 3n, 7n);\n\
         assert.sameValue(2n ** 10n, 1024n);\n\
         assert.sameValue(-(-5n), 5n);\n\
         assert.sameValue((-7n) % 3n, -1n);"
    ));
}

#[test]
fn bigint_relational() {
    assert!(sync_pass(
        "assert.sameValue(1n < 2n, true);\n\
         assert.sameValue(6n > 5n, true);\n\
         assert.sameValue(0n < 2n, true);\n\
         assert.sameValue(2n > 2n, false);\n\
         assert.sameValue(NaN < 1n, false);\n\
         assert.sameValue(1n > NaN, false);\n\
         assert.sameValue(1n > '0e0', false);\n\
         assert.sameValue(-8n >> 1n, -4n);\n\
         assert.sameValue(1n < 2, true);\n\
         assert.sameValue(1n < '2', true);\n\
         assert.sameValue(1n < 2.5, true);\n\
         assert.sameValue(0n < '1n', false);\n\
         assert.sameValue(1n > 'Infinity', false);\n\
         assert.sameValue((2n**53n + 1n) < 2**53, false);\n\
         assert.sameValue((2n**53n + 1n) > 2**53, true);"
    ));
}

#[test]
fn bigint_loose_equality() {
    assert!(sync_pass(
        "assert.sameValue(1n == 1, true);\n\
         assert.sameValue(6n == '6', true);\n\
         assert.sameValue(6n == true, false);\n\
         assert.sameValue(0n == 0, true);\n\
         assert.sameValue(1n == 1.0, true);\n\
         assert.sameValue(1n == 1.5, false);\n\
         assert.sameValue((2n**53n + 1n) == 2**53, false);\n\
         assert.sameValue(1n == '1e0', false);\n\
         assert.sameValue(1n == '1', true);\n\
         assert.sameValue(0n == '-0', true);\n\
         assert.sameValue(-1n == '-1', true);\n\
         assert.sameValue(1n == 'foo', false);\n\
         assert.sameValue(0n == '', true);"
    ));
}

#[test]
fn bigint_strict_equality() {
    assert!(sync_pass(
        "assert.sameValue(1n === 1n, true);\n\
         assert.sameValue(1n === 1, false);\n\
         assert.sameValue(1n === '1', false);"
    ));
}

#[test]
fn bigint_bitwise_and_shift() {
    assert!(sync_pass(
        "assert.sameValue(5n & 3n, 1n);\n\
         assert.sameValue(5n | 2n, 7n);\n\
         assert.sameValue(5n ^ 1n, 4n);\n\
         assert.sameValue(~0n, -1n);\n\
         assert.sameValue(~5n, -6n);\n\
         assert.sameValue(1n << 4n, 16n);\n\
         assert.sameValue(256n >> 4n, 16n);\n\
         assert.sameValue(1n << -1n, 0n);\n\
         assert.sameValue(8n >> -1n, 16n);\n\
         assert.sameValue((-1n) & 3n, 3n);"
    ));
}

#[test]
fn bigint_string_concat() {
    assert!(sync_pass(
        "assert.sameValue(1n + 'x', '1x');\n\
         assert.sameValue('a' + 2n, 'a2');"
    ));
}

#[test]
fn bigint_property_key_is_decimal_string() {
    assert!(sync_pass(
        "var o = {};\n\
         o[1n] = 'a';\n\
         assert.sameValue(o['1'], 'a');\n\
         assert.sameValue(o[1n], 'a');"
    ));
}

#[test]
fn bigint_mixed_throws_type_error() {
    assert!(throws_typeerror("1n + 2"));
    assert!(throws_typeerror("1n * 2"));
}

#[test]
fn bigint_unary_plus_throws_type_error() {
    assert!(throws_typeerror("+1n"));
}

#[test]
fn bigint_unsigned_shift_throws_type_error() {
    assert!(throws_typeerror("1n >>> 0"));
}

#[test]
fn bigint_div_zero_range_error() {
    assert!(sync_pass(
        "var t = false;\n\
         try { 1n / 0n; } catch (e) { t = e instanceof RangeError; }\n\
         assert.sameValue(t, true);"
    ));
}

#[test]
fn bigint_negative_exponent_range_error() {
    assert!(sync_pass(
        "var t = false;\n\
         try { 2n ** -1n; } catch (e) { t = e instanceof RangeError; }\n\
         assert.sameValue(t, true);"
    ));
}

// ---- Stage 10A.2: reviewer blocking-item regressions ----

#[test]
fn reflect_property_key_is_converted_once() {
    assert!(sync_pass(
        "assert.sameValue(Reflect.get({x: 7}, {toString(){ return 'x'; }}), 7);\n\
         var o = {k: 9};\n\
         Reflect.set(o, {toString(){ return 'k'; }}, 11);\n\
         assert.sameValue(o.k, 11);\n\
         assert.sameValue(Reflect.has({y: 1}, {toString(){ return 'y'; }}), true);\n\
         var d = {z: 1};\n\
         Reflect.deleteProperty(d, {toString(){ return 'z'; }});\n\
         assert.sameValue('z' in d, false);"
    ));
}

#[test]
fn reflect_target_must_be_object() {
    assert!(throws_typeerror("Reflect.get(1, 'x')"));
    assert!(throws_typeerror("Reflect.set(null, 'x', 1)"));
    assert!(throws_typeerror("Reflect.has(undefined, 'x')"));
    assert!(throws_typeerror("Reflect.deleteProperty('s', 'x')"));
}

#[test]
fn reflect_target_check_precedes_property_key() {
    // The TypeError for a bad target fires BEFORE ToPropertyKey, so the
    // throwing key conversion is never observed (it would throw 'x').
    assert!(throws_typeerror(
        "Reflect.get(1, {toString(){ throw 'x'; }})"
    ));
}

#[test]
fn object_proto_value_of_boxes_primitive() {
    assert!(sync_pass(
        "assert.sameValue(typeof Object.prototype.valueOf.call(1), 'object');\n\
         assert.sameValue(typeof Object.prototype.valueOf.call('s'), 'object');\n\
         assert.sameValue(typeof Object.prototype.valueOf.call(true), 'object');\n\
         assert.sameValue(typeof ({}).valueOf(), 'object');"
    ));
}

#[test]
fn object_proto_to_string_tag_via_get() {
    assert!(sync_pass(
        "var o = {};\n\
         o[Symbol.toStringTag] = 'Foo';\n\
         assert.sameValue(Object.prototype.toString.call(o), '[object Foo]');\n\
         var p = Object.create(null);\n\
         p[Symbol.toStringTag] = 'Bar';\n\
         assert.sameValue(Object.prototype.toString.call(p), '[object Bar]');"
    ));
}

#[test]
fn object_proto_to_string_tag_getter_throws() {
    assert!(sync_pass(
        "var o = {};\n\
         Object.defineProperty(o, Symbol.toStringTag, {get(){ throw new TypeError('tag'); }});\n\
         var t = false;\n\
         try { Object.prototype.toString.call(o); } catch (e) { t = e instanceof TypeError; }\n\
         assert.sameValue(t, true);"
    ));
}

#[test]
fn array_to_string_honours_join_override_and_fallback() {
    // §23.1.3.30 Array.prototype.toString: Get("join"); if callable, Call it;
    // otherwise fall back to Object.prototype.toString ("[object Array]"). A
    // USER-installed join IS honoured (the shared get_property_value resolves
    // the real property), and a NON-callable join triggers the spec fallback.
    // (A bare `delete Array.prototype.join` with no override installed is a
    // no-op here — array builtins are resolved by receiver type via the virtual
    // dispatch table, not as deletable prototype properties — so the spec's
    // "[object Array]" outcome is reached via the non-callable-join path that
    // exercises the same fallback.)
    assert!(sync_pass(
        "assert.sameValue([1,2,3].toString(), '1,2,3');\n\
         Array.prototype.join = function(){ return 'X'; };\n\
         assert.sameValue([1,2,3].toString(), 'X', 'override honoured');\n\
         Array.prototype.join = null;\n\
         assert.sameValue([1,2,3].toString(), '[object Array]', 'non-callable join falls back');"
    ));
}

#[test]
fn error_proto_to_string_is_shared() {
    assert!(sync_pass(
        "assert.sameValue(Error.prototype.toString === TypeError.prototype.toString, true);\n\
         assert.sameValue(Error.prototype.toString === RangeError.prototype.toString, true);\n\
         assert.sameValue(TypeError.prototype.toString.call({name: 'T', message: 'm'}), 'T: m');\n\
         assert.sameValue(Object.getPrototypeOf(TypeError.prototype) === Error.prototype, true);"
    ));
}

#[test]
fn nullish_member_set_and_delete_throw() {
    assert!(throws_typeerror("null.x = 1"));
    assert!(throws_typeerror("undefined.y = 2"));
    assert!(throws_typeerror("delete null.z"));
    assert!(throws_typeerror("delete undefined.w"));
}

#[test]
fn nullish_member_check_precedes_key_conversion() {
    // The TypeError fires before the key's toString is observed (else 'x').
    assert!(throws_typeerror("null[{toString(){ throw 'x'; }}] = 1"));
    assert!(throws_typeerror("delete null[{toString(){ throw 'x'; }}]"));
}

// ---- §9.2.1.2 OrdinaryCallBindThis (sloppy `this`) --------------------
//
// A sloppy (non-strict) non-arrow ordinary function wraps a null/undefined
// `this` to the realm global object and a primitive via ToObject; strict
// functions and arrows keep their own `this`; native calls and `new` bind
// through their own path. These pin the contract the regression in
// statements/try/12.14-13.js [sloppy] exercises (`this.x = v` must NOT throw).

#[test]
fn sloppy_undefined_this_binds_to_global() {
    assert!(sync_pass(
        "function f() { this.installed = 7; }\n\
         f();\n\
         assert.sameValue(installed, 7);"
    ));
}

#[test]
fn sloppy_null_this_binds_to_global() {
    assert!(sync_pass(
        "function f() { this.seen = true; }\n\
         f.call(null);\n\
         assert.sameValue(seen, true);"
    ));
}

#[test]
fn sloppy_primitive_this_wraps_to_object() {
    assert!(sync_pass(
        "function f() { return typeof this; }\n\
         assert.sameValue(f.call(5), 'object');"
    ));
}

#[test]
fn strict_primitive_this_stays_primitive() {
    assert!(sync_pass(
        "function f() { 'use strict'; return typeof this; }\n\
         assert.sameValue(f.call(5), 'number');"
    ));
}

#[test]
fn strict_undefined_this_stays_undefined() {
    assert!(sync_pass(
        "function f() { 'use strict'; return this; }\n\
         assert.sameValue(f(), undefined);"
    ));
}

#[test]
fn arrow_uses_lexical_this() {
    // The arrow captures the enclosing strict function's `this` (undefined),
    // independent of how the arrow itself is invoked.
    assert!(sync_pass(
        "function outer() {\n\
         \x20   'use strict';\n\
         \x20   var arrow = () => this;\n\
         \x20   return arrow.call(99);\n\
         }\n\
         assert.sameValue(outer(), undefined);"
    ));
}

#[test]
fn bound_sloppy_target_rebinds_this() {
    // [[BoundThis]] flows into the target's OrdinaryCallBindThis: a sloppy
    // target wraps the bound primitive, so `this` is a Number object.
    assert!(sync_pass(
        "function sloppy() { return typeof this; }\n\
         var bound = sloppy.bind(5);\n\
         assert.sameValue(bound(), 'object');"
    ));
}

#[test]
fn bound_strict_target_keeps_primitive_this() {
    assert!(sync_pass(
        "function strict() { 'use strict'; return typeof this; }\n\
         var bound = strict.bind(5);\n\
         assert.sameValue(bound(), 'number');"
    ));
}

#[test]
fn sloppy_generator_this_binds_to_global() {
    assert!(sync_pass(
        "function* g() { this.genprop = 9; }\n\
         g().next();\n\
         assert.sameValue(genprop, 9);"
    ));
}

#[test]
fn method_call_receiver_is_the_object() {
    assert!(sync_pass(
        "var obj = { m() { return this === obj; } };\n\
         assert.sameValue(obj.m(), true);"
    ));
}

#[test]
fn class_constructor_call_without_new_throws_type_error() {
    // §9.2.1 [[Call]] step 1: a class constructor is only invocable via `new`.
    // `Derived()` must throw BEFORE reaching `super()` / the Base body, so a
    // stray call never leaks into the superclass constructor.
    assert!(sync_pass(
        "var calls = 0;\n\
         class Base { constructor() { calls++; } }\n\
         class Derived extends Base {}\n\
         assert.sameValue(new Derived() && calls, 1);\n\
         calls = 0;\n\
         assert.throws(TypeError, function() { Derived(); });\n\
         assert.sameValue(calls, 0);\n\
         // A base class constructor called without `new` also throws, even with
         // a trivial body that would not otherwise trip a downstream check.\n\
         class Plain { constructor() {} }\n\
         assert.throws(TypeError, function() { Plain(); });"
    ));
}

#[test]
fn indirect_eval_this_is_global() {
    // Indirect eval runs in the global scope, so its `this` is the global
    // object regardless of any `"use strict"` directive in the eval text. With
    // sloppy OrdinaryCallBindThis the caller's `this` is also the global
    // object, so the two are the same value.
    assert!(sync_pass(
        "var global = this;\n\
         function testcase() {\n\
         \x20   var my_eval = eval;\n\
         \x20   assert.sameValue(my_eval('\"use strict\";\\nthis'), this);\n\
         \x20   assert.sameValue(my_eval('\"use strict\";\\nthis'), global);\n\
         }\n\
         testcase();"
    ));
}

// ---- class-body strict context (Stage 10A.3-P0.1) -----------------------
//
// A class is always strict-mode code: its constructor, methods/accessors and
// field/static initializers compile with `is_strict = true`. An extracted method
// keeps a primitive/undefined `this` (no OrdinaryCallBindThis) and an undeclared
// assignment throws ReferenceError.

#[test]
fn extracted_class_method_keeps_undefined_this() {
    assert!(sync_pass(
        "class C { m() { return this; } }\n\
         var extracted = C.prototype.m;\n\
         assert.sameValue(extracted(), undefined, 'strict extracted method this');"
    ));
}

#[test]
fn class_body_undeclared_assignment_throws_reference_error() {
    assert!(sync_pass(
        "var threw = null;\n\
         class D { n() { notDeclared = 1; } }\n\
         try { new D().n(); } catch (e) { threw = e; }\n\
         assert(threw instanceof ReferenceError, 'method undeclared assign');\n\
         // Field initializers are strict too.\n\
         var threw2 = null;\n\
         class E { f = (undeclaredField = 2); }\n\
         try { new E(); } catch (e) { threw2 = e; }\n\
         assert(threw2 instanceof ReferenceError, 'field init undeclared assign');"
    ));
}

#[test]
fn async_function_sloppy_this_is_global() {
    // An async function is an ordinary (non-arrow) function for `this`
    // binding, so a sloppy call binds `this` to the global object too.
    assert!(async_pass(
        "var top = this;\n\
         async function af() { return this === top; }\n\
         af().then(function (v) {\n\
         \x20   assert.sameValue(v, true);\n\
         \x20   $DONE();\n\
         });"
    ));
}

#[test]
fn null_base_assignment_runs_rhs_before_type_error() {
    // `null[key] = rhs()`: the Reference's null base raises TypeError at
    // PutValue, AFTER the RHS has been evaluated but BEFORE the key's
    // ToPropertyKey (so the key's toString is never observed).
    assert!(sync_pass(
        "var log = [];\n\
         var key = { toString() { log.push('key.ts'); return 'k'; } };\n\
         function rhs() { log.push('rhs'); return 1; }\n\
         var caught = false;\n\
         try { null[key] = rhs(); } catch (e) { caught = e instanceof TypeError; }\n\
         assert.sameValue(caught, true);\n\
         assert.sameValue(log.join(','), 'rhs');"
    ));
}

// ---- §13.15 / §13.2.5 member Reference evaluation order --------------------
//
// A member assignment evaluates base → key(-expr) → RHS, then PutValue (which
// is where the base null-check and the key's ToPropertyKey actually fire). A
// computed object-literal name evaluates + ToPropertyKeys the key BEFORE the
// value. These pin the side-effect order node confirms:
//   a()[b()] = c()        ⇒ a, b, c, b.toString
//   { [k]: v }            ⇒ k.toString, v
// and that a destructuring `[target[key]] = iter` actually calls key.toString
// and writes the property (the Stage 10A.2 regression left target.x undefined).

#[test]
fn member_assign_evaluates_base_key_then_rhs() {
    assert!(sync_pass(
        "var log = [];\n\
         var keyObj = { toString() { log.push('b.ts'); return 'k'; } };\n\
         function a() { log.push('a'); return {}; }\n\
         function b() { log.push('b'); return keyObj; }\n\
         function c() { log.push('c'); return 7; }\n\
         a()[b()] = c();\n\
         assert.sameValue(log.join(','), 'a,b,c,b.ts');"
    ));
}

#[test]
fn member_assign_result_is_the_rhs_value() {
    assert!(sync_pass(
        "var o = {};\n\
         var r = (o.k = 7);\n\
         assert.sameValue(r, 7);\n\
         assert.sameValue(o.k, 7);"
    ));
}

#[test]
fn member_assign_null_base_throws_before_rhs_key_conversion() {
    // null[k] = v throws TypeError; the key's toString is not observed.
    assert!(throws_typeerror("null[{ toString() { throw 'x'; } }] = 1"));
}

#[test]
fn computed_property_name_to_property_key_precedes_value() {
    assert!(sync_pass(
        "var log = [];\n\
         var keyObj = { toString() { log.push('k.ts'); return 'k'; } };\n\
         var val = { valueOf() { log.push('val'); return 9; } };\n\
         // A `valueOf` is never called when the value is stored verbatim, so
         // observe value-side effects via an explicit function call instead.
         function v() { log.push('v'); return 9; }\n\
         var o = { [keyObj]: v() };\n\
         assert.sameValue(log.join(','), 'k.ts,v');\n\
         assert.sameValue(o.k, 9);"
    ));
}

#[test]
fn destructuring_member_target_calls_key_to_string_and_sets() {
    assert!(sync_pass(
        "var log = [];\n\
         var target = {};\n\
         var key = { toString() { log.push('key.ts'); return 'x'; } };\n\
         function* gen() { log.push('iter'); yield 5; }\n\
         [target[key]] = gen();\n\
         assert.sameValue(target.x, 5);\n\
         assert.sameValue(log.join(','), 'iter,key.ts');"
    ));
}

#[test]
fn destructuring_member_target_evaluates_reference_before_iterator() {
    // target() and key() run before the iterator body, key.toString after.
    assert!(sync_pass(
        "var log = [];\n\
         function target() { log.push('t'); return {}; }\n\
         var keyObj = { toString() { log.push('k.ts'); return 'x'; } };\n\
         function key() { log.push('k'); return keyObj; }\n\
         function* gen() { log.push('iter'); yield 5; }\n\
         [target()[key()]] = gen();\n\
         assert.sameValue(log.join(','), 't,k,iter,k.ts');"
    ));
}

#[test]
fn plain_object_property_key_still_object_string() {
    // D.1 safety net: a plain object used as a key keeps resolving to
    // "[object Object]" (no regression from the member-Reference rework).
    assert!(sync_pass(
        "var o = {};\n\
         o[{}] = 1;\n\
         assert.sameValue(o['[object Object]'], 1);"
    ));
}

// ---- Stage 10A.3 conversion layer --------------------------------------
//
// P0#3 Number/String constructor semantics, P1#4 StringToBigInt signed radix,
// P1#5 prototype-method deviations, P1#6 NumberToString / BOM / huge shift.

#[test]
fn number_ctor_accepts_bigint() {
    assert!(sync_pass(
        "assert.sameValue(Number(1n), 1);\n\
         assert.sameValue(Number(-1n), -1);\n\
         assert.sameValue(new Number(7n).valueOf(), 7);"
    ));
}

#[test]
fn new_string_symbol_throws_type_error() {
    assert!(throws_typeerror("new String(Symbol('x'))"));
}

#[test]
fn string_of_symbol_wrapper_throws_type_error() {
    // `String(Object(Symbol()))`: ToPrimitive consults
    // Symbol.prototype[@@toPrimitive], whose `ThisSymbolValue` RETURNS the
    // symbol for a wrapper (it does not throw); the throw then happens at the
    // subsequent ToString(symbol). The bare `String(Symbol())` descriptive
    // special case stays allowed.
    assert!(throws_typeerror("String(Object(Symbol('x')))"));
    assert!(sync_pass(
        "assert.sameValue(String(Symbol('x')).slice(0, 6), 'Symbol')"
    ));
    assert!(sync_pass(
        "assert.sameValue(Object(Symbol('x')).toString(), 'Symbol(x)')"
    ));
}

#[test]
fn string_to_bigint_rejects_signed_radix() {
    // StringToBigInt (reached via `==`, which coerces the String side): a
    // leading sign is valid ONLY on a decimal literal, never on 0x/0o/0b.
    assert!(sync_pass(
        "assert.sameValue(1n == '+0x1', false);\n\
         assert.sameValue(1n == '-0xff', false);\n\
         assert.sameValue(1n == '-0o17', false);\n\
         assert.sameValue(1n == '+0b11', false);\n\
         assert.sameValue(255n == '0xff', true);\n\
         assert.sameValue(15n == '0o17', true);\n\
         assert.sameValue(1n == '1', true);\n\
         assert.sameValue(-123n == '-123', true);\n\
         assert.sameValue(123n == '+123', true);"
    ));
}

#[test]
fn number_to_string_large_integer_no_saturation() {
    assert!(sync_pass(
        "assert.sameValue(String(1e20), '100000000000000000000');\n\
         assert.sameValue(String(1e21), '1e+21');\n\
         assert.sameValue(String(-0), '0');\n\
         assert.sameValue(String(123456789012345), '123456789012345');"
    ));
}

#[test]
fn number_string_trims_bom_whitespace() {
    // StringToNumber trims U+FEFF (BOM); a whitespace-only string is +0.
    assert!(sync_pass(
        "assert.sameValue(Number('\\uFEFF'), 0);\n\
         assert.sameValue(Number('  1\\uFEFF  '), 1);\n\
         assert.sameValue(Number('\\uFEFF\\t\\n'), 0);"
    ));
}

#[test]
fn huge_bigint_shift_raises_range_error() {
    // A runaway shift must not allocate gigabytes; it raises RangeError.
    assert!(sync_pass(
        "var threw = null;\n\
         try { 1n << (1n << 100n); } catch (e) { threw = e; }\n\
         assert(threw instanceof RangeError);\n\
         // A normal shift still works.
         assert.sameValue(1n << 10n, 1024n);"
    ));
}

#[test]
fn error_to_string_propagates_throwing_name_getter() {
    // The pure get_property swallowed accessor exceptions; the observable
    // get_property_value propagates a throwing `name` getter.
    assert!(sync_pass(
        "var e = Object.create(Error.prototype);\n\
         Object.defineProperty(e, 'name', { get() { throw new TypeError('boom'); }, configurable: true });\n\
         var threw = null;\n\
         try { Error.prototype.toString.call(e); } catch (err) { threw = err; }\n\
         assert(threw instanceof TypeError);"
    ));
}

#[test]
fn wrapper_value_of_rejects_incompatible_receiver() {
    assert!(sync_pass(
        "var threw = null;\n\
         try { Number.prototype.valueOf.call({}); } catch (e) { threw = e; }\n\
         assert(threw instanceof TypeError);\n\
         // A genuine wrapper / primitive still works.
         assert.sameValue(Number.prototype.valueOf.call(new Number(5)), 5);\n\
         assert.sameValue(Number.prototype.valueOf.call(5), 5);"
    ));
}

// ---- Stage 10A.4 internal-slot model & family brands -------------------
//
// Reviewer-driven rework: wrapper primitive data lives in a NON-REFLECTABLE
// `primitive_slot` internal slot (not an own `[[PrimitiveValue]]` property),
// and each family's valueOf/toString perform the brand-checked `ThisXxxValue`.
// Pins: ToNumeric unwrapping, non-reflectability, cross-family TypeError
// matrix, primitive valueOf across all families, ThisSymbolValue on a wrapper,
// Error.prototype.toString receiver check + Get/ToString interleaving, precise
// StrWhiteSpace (NEL rejection), and huge arithmetic right-shift sign-extension.

#[test]
fn number_ctor_unwraps_bigint_and_value_of_objects() {
    // `Number(value)` runs ToNumeric, so a BigInt produced by an object's
    // valueOf (or unwrapped from a BigInt wrapper) becomes its Number.
    assert!(sync_pass(
        "assert.sameValue(Number(Object(1n)), 1);\n\
         assert.sameValue(new Number(Object(1n)).valueOf(), 1);\n\
         assert.sameValue(Number({valueOf(){return 9}}), 9);\n\
         assert.sameValue(Number(Object(7)), 7);"
    ));
}

#[test]
fn wrapper_internal_slot_is_not_reflectable() {
    // The [[XxxData]] slot is an internal slot, NOT a property: invisible to
    // [[OwnPropertyKeys]] and `in`/`[]` access by its spec name. A Number /
    // Boolean wrapper therefore has NO own property names; ToObject-boxed
    // String exposes its real indexed+length own props but still not the slot.
    assert!(sync_pass(
        "assert.sameValue(Object.getOwnPropertyNames(new Number(1)).length, 0);\n\
         assert.sameValue(Object.getOwnPropertyNames(new Boolean(true)).length, 0);\n\
         assert.sameValue('[[PrimitiveValue]]' in new Number(1), false);\n\
         assert.sameValue((0 in new Number(1)), false);\n\
         var s = Object('ab');\n\
         assert.sameValue(Object.getOwnPropertyNames(s).indexOf('[[PrimitiveValue]]'), -1);\n\
         assert.sameValue(Object.getOwnPropertyNames(s).indexOf('length'), 2);"
    ));
}

#[test]
fn cross_family_wrapper_methods_throw_type_error() {
    // valueOf/toString are brand-checked: same family works, every other family
    // throws (Number-on-Boolean, Boolean-on-Number, String-on-Number, ...).
    assert!(sync_pass(
        "function throws(f){ try { f(); return false; } catch(e){ return e instanceof TypeError; } }\n\
         assert.sameValue(throws(() => Number.prototype.valueOf.call(new Boolean(true))), true);\n\
         assert.sameValue(throws(() => Number.prototype.toString.call(new Boolean(true))), true);\n\
         assert.sameValue(throws(() => Boolean.prototype.valueOf.call(new Number(1))), true);\n\
         assert.sameValue(throws(() => Boolean.prototype.toString.call(new Number(1))), true);\n\
         assert.sameValue(throws(() => String.prototype.valueOf.call(new Number(1))), true);\n\
         // Same family still succeeds.
         assert.sameValue(Number.prototype.valueOf.call(new Number(5)), 5);\n\
         assert.sameValue(Boolean.prototype.toString.call(new Boolean(true)), 'true');"
    ));
}

#[test]
fn primitive_value_of_works_across_all_families() {
    assert!(sync_pass(
        "var s = Symbol('z');\n\
         assert.sameValue((5).valueOf(), 5);\n\
         assert.sameValue((true).valueOf(), true);\n\
         assert.sameValue('ab'.valueOf(), 'ab');\n\
         assert.sameValue(s.valueOf(), s);\n\
         assert.sameValue((1n).valueOf(), 1n);\n\
         // toString, too.
         assert.sameValue((5).toString(), '5');\n\
         assert.sameValue((true).toString(), 'true');\n\
         assert.sameValue((1n).toString(), '1');"
    ));
}

#[test]
fn symbol_wrapper_to_primitive_and_value_of_return_symbol() {
    // ThisSymbolValue accepts a Symbol primitive OR a Symbol wrapper.
    assert!(sync_pass(
        "var s = Symbol('x');\n\
         assert.sameValue(Object(s)[Symbol.toPrimitive](), s);\n\
         assert.sameValue(Object(s).valueOf(), s);\n\
         assert.sameValue(Symbol.prototype.valueOf.call(Object(s)), s);\n\
         // The bare primitive still routes through the same native.
         assert.sameValue(Symbol.prototype.valueOf.call(s), s);"
    ));
}

#[test]
fn error_to_string_requires_object_receiver() {
    // §20.5.3.1 step 2: Type(this) must be Object (no ToObject coercion).
    assert!(sync_pass(
        "function throws(v){ try { Error.prototype.toString.call(v); return false; } catch(e){ return e instanceof TypeError; } }\n\
         assert.sameValue(throws(1), true);\n\
         assert.sameValue(throws('x'), true);\n\
         assert.sameValue(throws(null), true);\n\
         assert.sameValue(throws(undefined), true);\n\
         // An object receiver with no name/message yields 'Error'.
         assert.sameValue(Error.prototype.toString.call({}), 'Error');"
    ));
}

#[test]
fn error_to_string_name_tostring_precedes_message_get() {
    // The spec interleaves Get(name)→ToString(name)→Get(message): a throwing
    // ToString(name) aborts BEFORE the message getter is observed.
    assert!(sync_pass(
        "var order = [];\n\
         var e = Object.create(Error.prototype);\n\
         Object.defineProperty(e, 'name', { configurable: true, get(){ order.push('n'); return { toString(){ order.push('nt'); throw new TypeError('boom'); } }; } });\n\
         Object.defineProperty(e, 'message', { configurable: true, get(){ order.push('m'); return 'm'; } });\n\
         var threw = false;\n\
         try { Error.prototype.toString.call(e); } catch (x) { threw = x instanceof TypeError; }\n\
         assert(threw);\n\
         assert.sameValue(order.join(','), 'n,nt');"
    ));
}

#[test]
fn error_to_string_interleaves_name_and_message_tostring() {
    // A non-throwing conversion still observes name then message in order.
    assert!(sync_pass(
        "var order = [];\n\
         var e = Object.create(Error.prototype);\n\
         Object.defineProperty(e, 'name', { configurable: true, get(){ order.push('n'); return { toString(){ order.push('N'); return 'N'; } }; } });\n\
         Object.defineProperty(e, 'message', { configurable: true, get(){ order.push('m'); return { toString(){ order.push('M'); return 'M'; } }; } });\n\
         assert.sameValue(Error.prototype.toString.call(e), 'N: M');\n\
         assert.sameValue(order.join(','), 'n,N,m,M');"
    ));
}

#[test]
fn string_to_number_rejects_next_line_keeps_str_whitespace() {
    // U+0085 (NEL) is Unicode White_Space but NOT ECMAScript StrWhiteSpace.
    // U+2028 (LS), U+00A0 (NBSP), U+FEFF (BOM) ARE StrWhiteSpace.
    assert!(sync_pass(
        "assert.sameValue(isNaN(Number('\\u0085')), true);\n\
         assert.sameValue(Number('\\u2028'), 0);\n\
         assert.sameValue(Number('\\u00A0'), 0);\n\
         assert.sameValue(Number('\\uFEFF'), 0);\n\
         assert.sameValue(isNaN(Number('\\u0085' + '5')), true);\n\
         assert.sameValue(Number('5\\u00A0'), 5);"
    ));
}

#[test]
fn huge_bigint_right_shift_sign_extends() {
    // An arithmetic right shift by a count beyond the value's width (including
    // a count too large for usize) sign-extends: 0 for non-negative, -1 for
    // negative — never a RangeError.
    assert!(sync_pass(
        "var huge = 999999999999999999999999999999999999n;\n\
         assert.sameValue(1n >> huge, 0n);\n\
         assert.sameValue(-1n >> huge, -1n);\n\
         assert.sameValue(256n >> huge, 0n);\n\
         assert.sameValue(-256n >> huge, -1n);"
    ));
}

// ---- Stage 10A.5 wrapper prototype surface contract --------------------
//
// Reviewer P1#1: the primitive wrapper prototypes must expose the spec-correct
// surface — NOT a uniform @@toStringTag. Number / Boolean / String.prototype
// carry NO own @@toStringTag: their wrappers classify as "[object X]" via the
// builtin brand (so a wrapper has no @@toStringTag property at all). Only
// Symbol / BigInt.prototype own @@toStringTag ("Symbol" / "BigInt",
// {writable:false, enumerable:false, configurable:true}). Number.prototype
// .toString.length is 1 (the `radix` argument); every other family's
// toString/valueOf is length 0. Symbol.prototype[@@toPrimitive].length is 1
// (the `hint`) and is configurable.
//
// These are RED until the prototype-contract rework lands: the bootstrap
// currently installs @@toStringTag on all five protos (writable:true), gives
// every method length 0, and makes @@toPrimitive configurable:false.

#[test]
fn wrapper_prototype_to_string_tag_contract() {
    assert!(sync_pass(
        "function hasOwn(o, p){ return Object.prototype.hasOwnProperty.call(o, p); }\n\
         function desc(o, p){ return Object.getOwnPropertyDescriptor(o, p); }\n\
         // Number / Boolean / String: NO own @@toStringTag.\n\
         assert.sameValue(hasOwn(Number.prototype, Symbol.toStringTag), false);\n\
         assert.sameValue(hasOwn(Boolean.prototype, Symbol.toStringTag), false);\n\
         assert.sameValue(hasOwn(String.prototype, Symbol.toStringTag), false);\n\
         // A wrapper therefore has no @@toStringTag property (undefined via the\n\
         // proto chain) yet still classifies via the builtin brand.\n\
         assert.sameValue((new Number(1))[Symbol.toStringTag], undefined);\n\
         assert.sameValue((new Boolean(true))[Symbol.toStringTag], undefined);\n\
         assert.sameValue((new String('ab'))[Symbol.toStringTag], undefined);\n\
         assert.sameValue(Object.prototype.toString.call(new Number(1)), '[object Number]');\n\
         assert.sameValue(Object.prototype.toString.call(new Boolean(true)), '[object Boolean]');\n\
         assert.sameValue(Object.prototype.toString.call(new String('ab')), '[object String]');\n\
         // Symbol: own @@toStringTag with the canonical descriptor.\n\
         var sd = desc(Symbol.prototype, Symbol.toStringTag);\n\
         assert.sameValue(sd.value, 'Symbol');\n\
         assert.sameValue(sd.writable, false);\n\
         assert.sameValue(sd.enumerable, false);\n\
         assert.sameValue(sd.configurable, true);\n\
         assert.sameValue(Object.prototype.toString.call(Object(Symbol('z'))), '[object Symbol]');\n\
         // BigInt has no global ctor, so reach its proto via a wrapper's\n\
         // [[Prototype]]; it owns @@toStringTag 'BigInt' with the same posture.\n\
         var bp = Object.getPrototypeOf(Object(1n));\n\
         var bd = desc(bp, Symbol.toStringTag);\n\
         assert.sameValue(bd.value, 'BigInt');\n\
         assert.sameValue(bd.writable, false);\n\
         assert.sameValue(bd.enumerable, false);\n\
         assert.sameValue(bd.configurable, true);\n\
         assert.sameValue(Object.prototype.toString.call(Object(1n)), '[object BigInt]');"
    ));
}

#[test]
fn wrapper_method_length_and_to_primitive_descriptor() {
    assert!(sync_pass(
        "function desc(o, p){ return Object.getOwnPropertyDescriptor(o, p); }\n\
         // §20.1.3.6: Number.prototype.toString.length is 1 (radix); every other\n\
         // family's toString/valueOf is 0.\n\
         assert.sameValue(Number.prototype.toString.length, 1);\n\
         assert.sameValue(Boolean.prototype.toString.length, 0);\n\
         assert.sameValue(String.prototype.toString.length, 0);\n\
         assert.sameValue(Symbol.prototype.toString.length, 0);\n\
         assert.sameValue(Number.prototype.valueOf.length, 0);\n\
         // §19.4.3.4.1: Symbol.prototype[@@toPrimitive].length is 1 (hint),\n\
         // installed non-writable, non-enumerable, CONFIGURABLE.\n\
         var tp = desc(Symbol.prototype, Symbol.toPrimitive);\n\
         assert.sameValue(Symbol.prototype[Symbol.toPrimitive].length, 1);\n\
         assert.sameValue(tp.writable, false);\n\
         assert.sameValue(tp.enumerable, false);\n\
         assert.sameValue(tp.configurable, true);"
    ));
}

// ---- `++`/`--` update: ToNumeric once, postfix old = converted primitive --
// §13.4.3 (prefix) / §13.4.4 (postfix): the operand is ToNumeric'd exactly
// once (valueOf runs once), and the postfix expression value is the CONVERTED
// primitive, NOT the raw object. A regression that copies the raw object before
// the delta — or reconstructs `old` by subtracting 1 from the new value, which
// breaks Infinity / precision / BigInt — fails these.

#[test]
fn update_identifier_object_valueof_once_and_old_is_primitive() {
    assert!(sync_pass(
        // Postfix: old === 1n (the ToNumeric result), x === 2n, valueOf once.
        "var calls = 0;\n\
         var x = { valueOf: function(){ calls++; return 1n; } };\n\
         var old = x++;\n\
         assert.sameValue(old, 1n, 'postfix old must be the converted primitive');\n\
         assert.sameValue(x, 2n, 'x must be incremented');\n\
         assert.sameValue(calls, 1, 'valueOf called exactly once');\n\
         // Prefix: ++x yields the NEW value; valueOf still once for this op.\n\
         calls = 0;\n\
         x = { valueOf: function(){ calls++; return 1n; } };\n\
         var pre = ++x;\n\
         assert.sameValue(pre, 2n, 'prefix yields the new value');\n\
         assert.sameValue(x, 2n);\n\
         assert.sameValue(calls, 1, 'prefix valueOf called exactly once');\n\
         // Number flavour (not only BigInt): valueOf → 5.\n\
         calls = 0;\n\
         x = { valueOf: function(){ calls++; return 5; } };\n\
         old = x++;\n\
         assert.sameValue(old, 5, 'number postfix old is the converted number');\n\
         assert.sameValue(x, 6);\n\
         assert.sameValue(calls, 1);"
    ));
}

#[test]
fn update_member_object_valueof_once_and_old_is_primitive() {
    assert!(sync_pass(
        "var calls = 0;\n\
         var o = { p: { valueOf: function(){ calls++; return 1n; } } };\n\
         var old = o.p++;\n\
         assert.sameValue(old, 1n, 'member postfix old is the converted primitive');\n\
         assert.sameValue(o.p, 2n, 'member target stored the new value');\n\
         assert.sameValue(calls, 1, 'member valueOf called exactly once');\n\
         // Prefix on a member.\n\
         calls = 0;\n\
         o.p = { valueOf: function(){ calls++; return 1n; } };\n\
         var pre = ++o.p;\n\
         assert.sameValue(pre, 2n);\n\
         assert.sameValue(o.p, 2n);\n\
         assert.sameValue(calls, 1);"
    ));
}

#[test]
fn update_direct_bigint_prefix_and_postfix() {
    assert!(sync_pass(
        // Direct BigInt operand (no valueOf): postfix yields the pre-value,
        // prefix yields the new value. Also pins that `++`/`--` use the 1n unit
        // (a plain +1 would throw "cannot mix BigInt and other types").
        "var b = 10n;\n\
         var old = b--;\n\
         assert.sameValue(old, 10n, 'postfix old is the pre-decrement value');\n\
         assert.sameValue(b, 9n);\n\
         var pre = ++b;\n\
         assert.sameValue(pre, 10n, 'prefix yields the new value');\n\
         assert.sameValue(b, 10n);"
    ));
}

#[test]
fn update_postfix_old_not_reconstructed_by_subtraction() {
    assert!(sync_pass(
        // Pins the reviewer's warning: `old` MUST be the ToNumeric result, NOT
        // `newval - 1`. At 2^53 a +1 may round (or stay, by Integer fast-path),
        // but the pre-increment value must round-trip exactly — reconstructing
        // via subtraction would diverge on the precision boundary.
        "var M = 9007199254740992;\n\
         var x = M;\n\
         var old = x++;\n\
         assert.sameValue(old, M, 'old is exactly the pre-increment value');\n\
         var y = M;\n\
         var pre = ++y;\n\
         assert.sameValue(pre, y, 'prefix result equals the stored value');"
    ));
}

// ---- super[key] compound/update: ToPropertyKey once (2026 Reference Record) -
// §2026 Reference Record: GetValue caches the ToPropertyKey'd [[ReferencedName]]
// so the following PutValue reuses it. For `super[p]++` / `+=` / `&&=` the
// computed key's toString must run exactly ONCE across the super get+set — the
// ordinary `o[p]` path honors this via `GetMemberRef`'s write-back; the super
// path now mirrors it with `GetSuperMemberRef`. (Node 22 returns 2 here and is
// NOT a spec oracle for the 2026 contract.)

#[test]
fn super_computed_key_postfix_increment_converts_once() {
    assert!(sync_pass(
        "var calls = 0;\n\
         var key = { toString: function(){ calls++; return 'x'; } };\n\
         class A {}\n\
         A.prototype.x = 1;\n\
         class B extends A {\n\
           m() { super[key]++;\n\
                 assert.sameValue(calls, 1, 'toString exactly once for super[p]++');\n\
                 assert.sameValue(this.x, 2, 'super[p]++ wrote through to this'); }\n\
         }\n\
         new B().m();"
    ));
}

#[test]
fn super_computed_key_compound_assign_converts_once() {
    assert!(sync_pass(
        "var calls = 0;\n\
         var key = { toString: function(){ calls++; return 'x'; } };\n\
         class A {}\n\
         A.prototype.x = 10;\n\
         class B extends A {\n\
           m() { super[key] += 5;\n\
                 assert.sameValue(calls, 1, 'toString exactly once for super[p] +=');\n\
                 assert.sameValue(this.x, 15); }\n\
         }\n\
         new B().m();"
    ));
}

#[test]
fn super_computed_key_logical_and_assign_converts_once() {
    assert!(sync_pass(
        // Write occurs (super[key] is truthy 1), so both the get and the set
        // run — yet toString runs exactly once.
        "var calls = 0;\n\
         var key = { toString: function(){ calls++; return 'x'; } };\n\
         class A {}\n\
         A.prototype.x = 1;\n\
         class B extends A {\n\
           m() { super[key] &&= 7;\n\
                 assert.sameValue(calls, 1, 'toString exactly once when &&= writes');\n\
                 assert.sameValue(this.x, 7); }\n\
         }\n\
         new B().m();"
    ));
}

#[test]
fn super_reference_orders_this_key_expression_base_then_key_conversion() {
    assert!(sync_pass(
        // The key expression runs before GetSuperBase, so changing the home
        // object's prototype in the expression changes the captured base.
        "var first = { x: 1 }, second = { x: 2 };\n\
         var obj = { __proto__: first,\n\
           readAfterKeyChange() {\n\
             return super[(Object.setPrototypeOf(obj, second), 'x')];\n\
           }\n\
         };\n\
         assert.sameValue(obj.readAfterKeyChange(), 2);\n\
         // GetSuperBase then precedes ToPropertyKey: mutating the home\n\
         // object's prototype inside toString cannot change this read's base.\n\
         Object.setPrototypeOf(obj, first);\n\
         var key = { toString: function(){\n\
           Object.setPrototypeOf(obj, second); return 'x';\n\
         } };\n\
         obj.readBeforeKeyConversion = function(){};\n\
         var holder = { __proto__: first,\n\
           read() { return super[key]; }\n\
         };\n\
         key.toString = function(){\n\
           Object.setPrototypeOf(holder, second); return 'x';\n\
         };\n\
         assert.sameValue(holder.read(), 1);"
    ));
}

#[test]
fn super_reference_checks_this_before_computed_key_expression() {
    assert!(sync_pass(
        "var keyCalls = 0;\n\
         class Base {}\n\
         class Derived extends Base {\n\
           constructor() {\n\
             super[(keyCalls++, 'x')];\n\
           }\n\
         }\n\
         assert.throws(ReferenceError, function(){ new Derived(); });\n\
         assert.sameValue(keyCalls, 0, 'key expression must not run before this TDZ check');"
    ));
}

#[test]
fn object_literal_proto_setter_is_not_a_data_property() {
    assert!(sync_pass(
        "var proto = { marker: 1 };\n\
         var object = { __proto__: proto };\n\
         assert.sameValue(Object.getPrototypeOf(object), proto);\n\
         assert.sameValue(Object.getOwnPropertyDescriptor(object, '__proto__'), undefined);\n\
         // A primitive ProtoSetter RHS is ignored. A computed spelling is an\n\
         // ordinary own data property, not a ProtoSetterDefinition.\n\
         var ignored = { __proto__: 1 };\n\
         assert.sameValue(Object.getPrototypeOf(ignored), Object.prototype);\n\
         var computed = { ['__proto__']: proto };\n\
         assert.sameValue(Object.getPrototypeOf(computed), Object.prototype);\n\
         assert.sameValue(computed.__proto__, proto);\n\
         var __proto__ = 2;\n\
         var shorthand = { __proto__, __proto__ };\n\
         assert.sameValue(Object.getPrototypeOf(shorthand), Object.prototype);\n\
         assert.sameValue(shorthand.__proto__, 2);\n\
         var assigned;\n\
         assigned = { __proto__: function() {} };\n\
         assert.notSameValue(Object.getPrototypeOf(assigned).name, '__proto__');"
    ));
}

#[test]
fn object_literal_method_has_home_object_and_is_enumerable() {
    assert!(sync_pass(
        "var proto = { value: 7 };\n\
         var object = { __proto__: proto, method() { return super.value; } };\n\
         assert.sameValue(object.method(), 7);\n\
         var descriptor = Object.getOwnPropertyDescriptor(object, 'method');\n\
         assert.sameValue(descriptor.enumerable, true);\n\
         assert.sameValue(descriptor.writable, true);\n\
         assert.sameValue(descriptor.configurable, true);"
    ));
}

#[test]
fn super_put_respects_reference_strictness() {
    assert!(sync_pass(
        "var sloppy = {\n\
           method() {\n\
             super.x = 1;\n\
             Object.freeze(this);\n\
             super.y = 2;\n\
             return Object.getOwnPropertyDescriptor(this, 'y');\n\
           }\n\
         };\n\
         assert.sameValue(sloppy.method(), undefined, 'sloppy failed set is silent');\n\
         class Strict {\n\
           method() { Object.freeze(this); super.y = 2; }\n\
         }\n\
         assert.throws(TypeError, function(){ new Strict().method(); });"
    ));
}

#[test]
fn relational_string_comparison_uses_utf16_code_units() {
    assert!(sync_pass(
        r#"
        assert.sameValue("\u{10000}" > "\uD7FF", true);
        assert.sameValue("\u{10000}" > "\uFFFF", false);
        assert.sameValue("\u{12345}" > "\u{10000}", true);
        assert.sameValue("\uDC00" > "\uD800", true);
        assert.sameValue("\u{104A0}".length, 2);
        assert.sameValue("\u{104A0}".charCodeAt(0), 0xD801);
        assert.sameValue("\u{104A0}".charCodeAt(1), 0xDCA0);
        var lone = String.fromCharCode(0xD800);
        assert.sameValue(lone.length, 1);
        assert.sameValue(lone.charCodeAt(0), 0xD800);
        "#,
    ));
}

#[test]
fn super_calls_read_the_base_after_the_computed_key() {
    assert!(sync_pass(r#"
        var first = { f() { return 0; } }, second = { f() { return this.id; } };
        var obj = {
            __proto__: first,
            id: 42,
            call() { return super[(Object.setPrototypeOf(obj, second), "f")](); },
            optional() { return super[(Object.setPrototypeOf(obj, second), "f")]?.(); },
            tag() { return super[(Object.setPrototypeOf(obj, second), "f")]`ok`; }
        };
        assert.sameValue(obj.call(), 42);
        Object.setPrototypeOf(obj, first);
        assert.sameValue(obj.optional(), 42);
        Object.setPrototypeOf(obj, first);
        assert.sameValue(obj.tag(), 42);
    "#));
}
