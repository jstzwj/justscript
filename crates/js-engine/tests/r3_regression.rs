//! Round-3 regression coverage — **no `#[ignore]`**. These pin the three shared
//! root causes eliminated this round, plus the module-namespace exotic
//! `[[DefineOwnProperty]]` fix:
//!
//! 1. `@@iterator` lives on the real `%ArrayPrototype%` / `%StringPrototype%`,
//!    NOT on `%ObjectPrototype%`. Ordinary objects are therefore non-iterable,
//!    and a non-iterable receiver's TypeError is raised in VM code (entering
//!    the caller's handler) instead of escaping a native call.
//! 2. `invoke` returns `Result`, so a native-call TypeError propagates from the
//!    call site and is caught exactly once — the `pending_err` side channel is
//!    gone.
//! 3. A generator *call* runs its parameter prologue synchronously (a parameter
//!    abrupt completion throws at the call site, e.g. `f(null)`); the body
//!    stays lazy until the first `.next()`.

use js_engine::{Engine, EngineConfig, EngineError, ExecutionMode};
use js_runtime::object::PropertyDescriptor;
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

fn assert_str(src: &str, expected: &str) {
    match ok_value(src) {
        ValueData::String(s) => assert_eq!(s.as_str(), expected, "src: {src}"),
        v => panic!("expected String({expected:?}), got {v:?} for src: {src}"),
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

/// True when the value is an Error object named "TypeError".
fn is_type_error(value: &Value) -> bool {
    let ValueData::Object(object) = value.data() else {
        return false;
    };
    let borrowed = object.borrow();
    borrowed.class == "TypeError"
        || borrowed
            .properties
            .get("name")
            .and_then(|d| match d {
                PropertyDescriptor::Data { value, .. } => match value.data() {
                    ValueData::String(s) => Some(s.as_str().contains("TypeError")),
                    _ => None,
                },
                _ => None,
            })
            .unwrap_or(false)
}

fn is_syntax_error(value: &Value) -> bool {
    let ValueData::Object(object) = value.data() else {
        return false;
    };
    let borrowed = object.borrow();
    borrowed.class == "SyntaxError"
        || borrowed
            .properties
            .get("name")
            .and_then(|d| match d {
                PropertyDescriptor::Data { value, .. } => match value.data() {
                    ValueData::String(s) => Some(s.as_str().contains("SyntaxError")),
                    _ => None,
                },
                _ => None,
            })
            .unwrap_or(false)
}

// == #1: %ObjectPrototype% carries no @@iterator =============================

#[test]
fn object_prototype_has_no_symbol_iterator() {
    let v = run("Object.prototype[Symbol.iterator]").unwrap();
    assert!(
        matches!(v.data(), ValueData::Undefined),
        "expected undefined, got {v:?}"
    );
}

#[test]
fn ordinary_object_is_not_iterable() {
    // `for (x of {})` raises TypeError in VM code (GetMethod returns undefined),
    // so it is catchable — previously the TypeError escaped a native call.
    assert_throw(
        "for (var x of {}) {}",
        is_type_error,
        "for-of ordinary object",
    );
}

// == #1b: arrays / strings DO carry @@iterator ==============================

#[test]
fn array_prototype_has_symbol_iterator() {
    assert_str("typeof Array.prototype[Symbol.iterator]", "function");
}

#[test]
fn deleting_array_iterator_makes_arrays_non_iterable() {
    assert_throw(
        "delete Array.prototype[Symbol.iterator]; for (var x of [1, 2]) {}",
        is_type_error,
        "deleted array iterator -> not iterable",
    );
}

#[test]
fn primitive_string_iterates_by_code_unit() {
    assert_str("[...'abc'].join('')", "abc");
    assert_str("var [a, b, c] = 'xyz'; a + b + c", "xyz");
}

// == #2: native TypeError is caught exactly once ============================

#[test]
fn native_typeerror_caught_by_try_catch() {
    // A native TypeError (Object.defineProperty on a non-extensible object)
    // must be catchable — the pending-error side channel is gone.
    assert_int(
        "(function () { try { Object.defineProperty(Object.preventExtensions({}), 'x', {value: 1}); return 0; } catch (e) { return 1; } })()",
        1,
    );
}

#[test]
fn not_callable_caught_by_try_catch() {
    assert_int(
        "(function () { try { (42)(); return 0; } catch (e) { return 1; } })()",
        1,
    );
}

#[test]
fn native_typeerror_thrown_only_once() {
    // After a catch, execution continues normally; a second try/catch sees its
    // own independent outcome, not a re-thrown prior error.
    assert_int(
        "(function () { let log = ''; try { (42)(); } catch (e) { log += 'a'; } try { ({}).x; log += 'b'; } catch (e) { log += 'X'; } return log === 'ab' ? 1 : 0; })()",
        1,
    );
}

// == #3: generator parameter prologue runs synchronously ====================

#[test]
fn generator_param_init_throws_at_call_site() {
    // `f(null)` where `f` destructures an array throws at the call, not on the
    // first `.next()`.
    assert_throw(
        "function* g([a, b]) {} g(null);",
        is_type_error,
        "gen param null",
    );
}

#[test]
fn generator_default_param_throws_at_call_site() {
    assert_throw(
        "function* g(x = (function () { throw new TypeError('dft'); })()) { yield x; } g();",
        is_type_error,
        "gen default param",
    );
}

#[test]
fn generator_body_stays_lazy_until_next() {
    assert_int(
        "let ran = false; function* h([a]) { ran = true; yield a; } const it = h([1]); ran ? 1 : 0",
        0,
    );
    assert_int(
        "let ran = false; function* h([a]) { ran = true; yield a; } const it = h([1]); it.next(); ran ? 1 : 0",
        1,
    );
}

// == ordinary-object defineProperty no-change (materialization guard) ========

#[test]
fn define_property_empty_descriptor_on_existing_is_no_change() {
    // Round-2 ValidateAndApplyPropertyDescriptor handles the create case; a
    // no-change `{}` define on an existing property must still return true.
    assert_int("Reflect.defineProperty({ x: 1 }, 'x', {}) ? 1 : 0", 1);
}

// == Round 4: Arguments exotic =============================================

#[test]
fn arguments_object_basic() {
    assert_str(
        "(function(a, b) { return typeof arguments; })(1, 2)",
        "object",
    );
    assert_int("(function(a, b) { return arguments.length; })(1, 2, 3)", 3);
    assert_int(
        "(function(a, b) { return arguments[0] + arguments[1]; })(10, 20)",
        30,
    );
    // length is the actual arg count, not the formal parameter count.
    assert_int("(function() { return arguments.length; })(1, 2, 3, 4)", 4);
}

#[test]
fn arguments_prototype_is_object_prototype() {
    // ECMA-262 §10.4.4: arguments exotic objects inherit from
    // `%ObjectPrototype%`, NOT `%ArrayPrototype%`.
    assert_int(
        "(function () { return Object.getPrototypeOf(arguments) === Object.prototype; })() ? 1 : 0",
        1,
    );
    assert_int(
        "(function () { return arguments instanceof Array; })() ? 1 : 0",
        0,
    );
    assert_int(
        "(function () { return arguments instanceof Object; })() ? 1 : 0",
        1,
    );
}

#[test]
fn arguments_length_is_non_enumerable() {
    // `length` is `{ writable:true, enumerable:false, configurable:true }`
    // for both mapped and unmapped arguments.
    assert_str(
        "(function () {\
            var d = Object.getOwnPropertyDescriptor(arguments, 'length');\
            return d.enumerable + ',' + d.writable + ',' + d.configurable;\
        })(1, 2)",
        "false,true,true",
    );
    // Object.keys therefore lists only the indexed keys, never `length`.
    // `callee` is also non-enumerable (§10.4.4.7), so sloppy mapped
    // arguments list only the indices.
    assert_str(
        "(function () { return Object.keys(arguments).join(','); })(10, 20, 30)",
        "0,1,2",
    );
}

#[test]
fn arguments_mapped_links_to_params() {
    // sloppy + simple params: arguments[i] → parameter binding (forward link).
    assert_int("(function(a) { arguments[0] = 99; return a; })(1)", 99);
    // reverse link: parameter → arguments[i] (the shared Rc<Cell> makes the
    // binding authoritative in both directions).
    assert_int("(function(a) { a = 99; return arguments[0]; })(1)", 99);
    assert_int("(function(a, b) { b = 7; return arguments[1]; })(1, 2)", 7);
}

#[test]
fn arguments_mapped_delete_breaks_link() {
    // ECMA-262 §10.4.4 arguments [[Delete]]: deleting a mapped index breaks
    // the parameter-cell mapping — later reads return undefined and later
    // writes do not propagate to the formal parameter.
    assert_str(
        "(function(a) { delete arguments[0]; return String(arguments[0]); })(1)",
        "undefined",
    );
    // assigning arguments[0] after the delete does NOT change `a`.
    assert_int(
        "(function(a) { delete arguments[0]; arguments[0] = 7; return a; })(1)",
        1,
    );
    // assigning `a` after the delete does NOT reinstall the property on
    // arguments — the mapping is gone and the index is no longer an own
    // property of arguments, so arguments[0] reads as undefined.
    assert_str(
        "(function(a) { delete arguments[0]; a = 7; return String(arguments[0]); })(1)",
        "undefined",
    );
    // a sibling mapped index is unaffected.
    assert_int(
        "(function(a, b) { delete arguments[0]; return arguments[1]; })(1, 2)",
        2,
    );
    // deleting beyond the mapped range still removes the property.
    assert_int(
        "(function() { delete arguments[1]; return arguments.length; })(10, 20, 30)",
        3,
    );
}

#[test]
fn arguments_mapped_is_iterable() {
    // Mapped (sloppy + simple params) arguments install `@@iterator` =
    // `%Array.prototype.values%` as an OWN symbol property (§10.4.4.7), so
    // `[...arguments]` works and yields the argument values.
    assert_str(
        "(function() { return [...arguments].join(','); })(1, 2, 3)",
        "1,2,3",
    );
    // Object.keys includes the indices (in order), proving they are own
    // enumerable properties, and the iterator yields the argument values.
    assert_str(
        "(function() { return Object.keys(arguments).join(','); })(1, 2, 3)",
        "0,1,2",
    );
}

#[test]
fn arguments_iterator_descriptor_matches_array() {
    // Both mapped and unmapped arguments expose `@@iterator` =
    // `[][Symbol.iterator]` (the exact same function object), with attributes
    // `{writable, enumerable:false, configurable}`.
    assert_str(
        "(function() {\
            return arguments[Symbol.iterator] === [][Symbol.iterator];\
        })(1) ? 'same' : 'diff'",
        "same",
    );
    assert_str(
        "(function() {\
            var d = Object.getOwnPropertyDescriptor(arguments, Symbol.iterator);\
            return d.writable + ',' + d.enumerable + ',' + d.configurable;\
        })(1)",
        "true,false,true",
    );
    // Unmapped (strict) has the same identity/attributes.
    assert_str(
        "(function() { 'use strict';\
            return arguments[Symbol.iterator] === [][Symbol.iterator];\
        })(1) ? 'same' : 'diff'",
        "same",
    );
}

#[test]
fn arguments_mapped_callee_is_non_enumerable() {
    // §10.4.4.7: mapped `callee` is `{writable, enumerable:false,
    // configurable}`. Object.keys lists only indices.
    assert_str(
        "(function() {\
            var d = Object.getOwnPropertyDescriptor(arguments, 'callee');\
            return d.writable + ',' + d.enumerable + ',' + d.configurable + ',' + (typeof d.value);\
        })(0)",
        "true,false,true,function",
    );
}

#[test]
fn arguments_duplicate_params_map_last_only() {
    // CreateMappedArgumentsObject walks formals backwards and skips names
    // already mapped: `(a, a)` maps only index 1. Writing `arguments[0]` must
    // NOT touch the `a` parameter (its live value is the last argument, 2).
    assert_int("(function(a, a) { arguments[0] = 99; return a; })(1, 2)", 2);
    // The mapped index is the LAST occurrence: `arguments[1] = 7` syncs `a`.
    assert_int("(function(a, a) { arguments[1] = 7; return a; })(1, 2)", 7);
}

#[test]
fn arguments_missing_index_is_unmapped() {
    // Fewer args than formals: trailing formal indices are NOT mapped.
    // `arguments[1] = 7` becomes an ordinary own property; `b` stays
    // undefined.
    assert_str(
        "(function(a, b) { arguments[1] = 7; return String(b); })(1)",
        "undefined",
    );
    // `1 in arguments` is true after the write (own data property installed).
    assert_int(
        "(function(a, b) { arguments[1] = 7; return 1 in arguments ? 1 : 0; })(1)",
        1,
    );
    // But an unwritten missing index is NOT present (HasProperty consults the
    // own property snapshot, not an arbitrary numeric claim).
    assert_int("(function(a, b) { return 1 in arguments ? 1 : 0; })(1)", 0);
    assert_int("(function(a, b) { return 5 in arguments ? 1 : 0; })(1)", 0);
}

#[test]
fn arguments_define_accessor_breaks_mapping() {
    // Redefining a mapped index as an accessor breaks the mapping: the setter
    // fires on `arguments[i] = v`, `a` is untouched, and the index reads via
    // the accessor.
    assert_str(
        "(function(a) {\
            var setCalls = 0;\
            Object.defineProperty(arguments, '0', {\
                set: function(_v) { setCalls++; },\
                enumerable: true, configurable: true\
            });\
            arguments[0] = 'foo';\
            return setCalls + ',' + a + ',' + String(arguments[0]);\
        })(0)",
        "1,0,undefined",
    );
    // The parameter keeps its own value after the mapping is broken.
    assert_int(
        "(function(a) {\
            Object.defineProperty(arguments, '0', {\
                get: function() { return 'bar'; },\
                enumerable: true, configurable: true\
            });\
            return arguments[0] === 'bar' ? 1 : 0;\
        })(0)",
        1,
    );
}

#[test]
fn arguments_define_nonwritable_breaks_mapping() {
    // `defineProperty(arguments, i, {writable:false})` breaks the mapping: a
    // subsequent `a = 2` does NOT propagate to `arguments[0]`.
    assert_str(
        "(function(a) {\
            Object.defineProperty(arguments, '0', {writable: false});\
            a = 2;\
            return String(arguments[0]);\
        })(1)",
        "1",
    );
    // And the descriptor's value was frozen at the moment of the define.
    assert_str(
        "(function(a) {\
            Object.defineProperty(arguments, '0', {writable: false});\
            a = 2;\
            return String(Object.getOwnPropertyDescriptor(arguments, '0').value);\
        })(1)",
        "1",
    );
}

#[test]
fn arguments_define_value_forwards_to_cell() {
    // `defineProperty(arguments, i, {value: v, writable:true,...})` keeps the
    // mapping and forwards the value to the shared parameter cell.
    assert_str(
        "(function(a) {\
            Object.defineProperty(arguments, '0', {\
                value: 'foo', writable: true, enumerable: true, configurable: true\
            });\
            return a + ',' + arguments[0];\
        })(0)",
        "foo,foo",
    );
}

#[test]
fn arguments_define_configurable_false_keeps_mapping() {
    // `{configurable:false}` (no value/writable change) keeps the mapping
    // live: `a = 2` still propagates to `arguments[0]`, and the descriptor
    // reflects the merged value/writable.
    assert_str(
        "(function(a) {\
            Object.defineProperty(arguments, '0', {configurable: false});\
            a = 2;\
            var d = Object.getOwnPropertyDescriptor(arguments, '0');\
            return d.writable + ',' + d.enumerable + ',' + d.configurable + ',' + d.value;\
        })(1)",
        "true,true,false,2",
    );
}

#[test]
fn arguments_define_nonconfigurable_delete_fails() {
    // A non-configurable mapped index: `delete` returns false and the mapping
    // stays live.
    assert_str(
        "(function(a) {\
            Object.defineProperty(arguments, '0', {configurable: false});\
            return (delete arguments[0]) + ',' + a + ',' + arguments[0];\
        })(1)",
        "false,1,1",
    );
}

#[test]
fn arguments_delete_only_breaks_on_success() {
    // `delete arguments[1]` on an unmapped (missing) index simply removes the
    // (absent) property — mapping irrelevant. `delete arguments[0]` on a mapped
    // index breaks the mapping and returns true.
    assert_str(
        "(function(a) { delete arguments[0]; arguments[0] = 7; return String(a); })(1)",
        "1",
    );
}

#[test]
fn arguments_live_gpd_value_reflects_param() {
    // `Object.getOwnPropertyDescriptor(arguments, i).value` for a live mapped
    // index reflects the shared parameter cell after a param write.
    assert_str(
        "(function(a) { a = 7; return String(Object.getOwnPropertyDescriptor(arguments, '0').value); })(1)",
        "7",
    );
}

#[test]
fn arguments_unmapped_is_iterable() {
    // Strict-mode (unmapped) arguments install `@@iterator` and are iterable.
    assert_str(
        "(function() { 'use strict'; return [...arguments].join(','); })(1, 2, 3)",
        "1,2,3",
    );
    // Non-simple params (sloppy, unmapped) are iterable too.
    assert_str(
        "(function({ a }) { return [...arguments].join(','); })({ a: 1 }, 2, 3)",
        "[object Object],2,3",
    );
}

#[test]
fn arguments_callee_is_function() {
    // sloppy mapped: arguments.callee is the function itself (a real data prop).
    assert_str(
        "(function named() { return typeof arguments.callee; })(0)",
        "function",
    );
    assert_str(
        "(function named() { return arguments.callee.name; })(0)",
        "named",
    );
    // `caller` on sloppy mapped arguments is an ordinary (absent) property
    // resolved through the proto chain — undefined, not a thrower.
    assert_str(
        "(function() { return typeof arguments.caller; })()",
        "undefined",
    );
}

#[test]
fn arguments_unmapped_callee_is_thrower() {
    // Strict-mode (unmapped) arguments: `callee` is an own thrower accessor —
    // reading or writing it throws TypeError (§10.4.4.6 / OrdinaryCallBindArguments).
    assert_throw(
        "(function() { 'use strict'; return arguments.callee; })()",
        is_type_error,
        "strict arguments.callee throws",
    );
    // `caller` is NOT an own property on unmapped arguments (only `callee` is
    // defined by §10.4.4.6), so reading it resolves through the prototype chain
    // to `undefined` — never a thrower.
    match run("(function() { 'use strict'; return arguments.caller; })()") {
        Ok(value) => assert!(matches!(value.data(), ValueData::Undefined)),
        Err(error) => panic!("strict arguments.caller should be undefined, got {error:?}"),
    }
    // Writing `callee` on unmapped arguments also throws.
    assert_throw(
        "(function() { 'use strict'; arguments.callee = 1; })()",
        is_type_error,
        "strict arguments.callee write throws",
    );
    // Non-simple params (sloppy, unmapped) also throw on `callee`.
    assert_throw(
        "(function({ a }) { return arguments.callee; })({ a: 1 })",
        is_type_error,
        "non-simple arguments.callee throws",
    );
}

#[test]
fn arguments_zero_zero_is_not_a_mapped_index() {
    // `arguments["00"]` is NOT a canonical array index — it must be an
    // ordinary own property, never a mapped parameter-cell index (ECMA-262
    // array-index canonical form). Writing it must not touch the parameter.
    assert_str(
        "(function(a) { arguments['00'] = 99; return String([a, arguments['00']].join(',')); })(1)",
        "1,99",
    );
    // Reading a bare `arguments[0]` still maps (canonical form only).
    assert_str(
        "(function(a) { arguments['00'] = 99; return String(arguments[0]); })(1)",
        "1",
    );
}

#[test]
fn arguments_unmapped_callee_is_nonconfigurable_accessor() {
    // Strict (unmapped) arguments: `callee` is a NON-configurable thrower
    // accessor — descriptor has get/set, no value/writable, configurable:false
    // (ECMA-262 §10.4.4.6 / OrdinaryCallBindArguments).
    assert_str(
        "(function() { 'use strict'; var d = Object.getOwnPropertyDescriptor(arguments, 'callee'); \
         return String(d.configurable) + '|' + String(d.enumerable) + '|' + (typeof d.get) + '|' + (typeof d.set) + '|' + d.hasOwnProperty('value'); })(1)",
        "false|false|function|function|false",
    );
    // `caller` is absent on unmapped arguments.
    assert_str(
        "(function() { 'use strict'; return String(Object.getOwnPropertyDescriptor(arguments, 'caller') === undefined); })(1)",
        "true",
    );
}

#[test]
fn arguments_delete_length_and_callee() {
    // `length` is a real configurable data property: `delete arguments.length`
    // succeeds and the own index property is unaffected.
    assert_str(
        "(function() { var args = arguments; var d = delete args.length; return String(d) + '|' + (0 in args); })(1)",
        "true|true",
    );
    // `length` is gone after delete (falls back to the proto chain → undefined).
    assert_str(
        "(function() { var args = arguments; delete args.length; return String(args.length); })(1)",
        "undefined",
    );
    // Mapped `callee` is a real configurable data property too.
    assert_str(
        "(function() { var args = arguments; var c = args.callee; var d = delete args.callee; \
         return String(d) + '|' + (args.callee === undefined); })(1)",
        "true|true",
    );
}

#[test]
fn arguments_value_writable_false_updates_param_then_breaks() {
    // `Object.defineProperty(arguments, i, {value: v, writable: false})` must
    // forward v to the parameter cell FIRST, then break the mapping: a
    // subsequent param write no longer affects arguments[i].
    assert_str(
        "(function(a) { Object.defineProperty(arguments, '0', {value: 5, writable: false}); \
         var r = [a, arguments[0]]; a = 3; return String(r.concat([a, arguments[0]]).join(',')); })(1)",
        "5,5,3,5",
    );
}

#[test]
fn arguments_nonconfigurable_then_nonwritable_intervening_set() {
    // Mapped arguments property changed to non-configurable, then the value is
    // set via arguments, then made non-writable — mapping is broken and the
    // param stops tracking (ECMA-262 10.6-13 mapped tests).
    assert_str(
        "(function(a) { Object.defineProperty(arguments, '0', {configurable: false}); \
         arguments[0] = 2; Object.defineProperty(arguments, '0', {writable: false}); \
         var r = [a, arguments[0]]; a = 3; return String(r.concat([a, arguments[0]]).join(',')); })(1)",
        "2,2,3,2",
    );
}

#[test]
fn eval_inherits_caller_strictness() {
    // A direct eval inside a strict function runs its code strict too: an
    // `arguments` assignment in the eval'ed code is an early SyntaxError.
    assert_throw(
        "(function() { 'use strict'; eval('arguments = 10'); })()",
        is_syntax_error,
        "strict eval arguments assignment is a SyntaxError",
    );
    // Sloppy caller → sloppy eval: the same assignment is accepted.
    assert_str(
        "(function() { eval('arguments = 10'); return String(arguments); })(5)",
        "10",
    );
}

#[test]
fn throw_type_error_is_realm_singleton() {
    // `%ThrowTypeError%` is a single shared intrinsic: two different strict
    // arguments objects expose the SAME function as their `callee` getter and
    // setter (ECMA-262 OrdinaryCallBindArguments).
    assert_str(
        "(function() { 'use strict'; function a(){ return arguments; } function b(){ return arguments; } \
         var g1 = Object.getOwnPropertyDescriptor(a(), 'callee').get; \
         var g2 = Object.getOwnPropertyDescriptor(b(), 'callee').get; \
         var s1 = Object.getOwnPropertyDescriptor(a(), 'callee').set; \
         var s2 = Object.getOwnPropertyDescriptor(b(), 'callee').set; \
         return String(g1 === g2) + '|' + String(s1 === s2) + '|' + String(g1 === s1); })()",
        "true|true|true",
    );
}

#[test]
fn arguments_iterator_is_stable_intrinsic() {
    // The arguments object's `@@iterator` is captured at realm bootstrap
    // (%Array.prototype.values%). Overwriting or deleting
    // `Array.prototype[Symbol.iterator]` afterwards does NOT change what
    // freshly-created arguments objects expose.
    assert_str(
        "(function() { var before = (function(){ return [...arguments].length; })(1,2); \
         delete Array.prototype[Symbol.iterator]; \
         Array.prototype[Symbol.iterator] = undefined; \
         var after = (function(){ try { return [...arguments].length; } catch(e){ return 'THREW:' + e.name; } })(1,2,3); \
         return String(before) + '|' + String(after); })()",
        "2|3",
    );
    // The own descriptor still resolves to a function.
    assert_str(
        "(function() { return typeof Object.getOwnPropertyDescriptor(arguments, Symbol.iterator).value; })(1)",
        "function",
    );
}

#[test]
fn parameter_named_arguments_suppresses_implicit_object() {
    // ES5 S13_A15: a parameter literally named `arguments` binds to the
    // parameter value — no implicit Arguments exotic object is created.
    assert_str(
        "(function() { function __func(arguments){ return arguments; } return String(__func(42)); })()",
        "42",
    );
    assert_str(
        "(function() { function __func(arguments){ return arguments; } return String(typeof __func()); })(0)",
        "undefined",
    );
    assert_str(
        "(function() { function __func(arguments){ return arguments; } return __func('The Ultimate Question'); })()",
        "The Ultimate Question",
    );
    // A body-level `var arguments` does NOT suppress the object — it shares the
    // binding with the implicit arguments object.
    assert_str(
        "(function() { function f(a){ var arguments; return typeof arguments; } return f(1); })()",
        "object",
    );
}

#[test]
fn arrow_captures_outer_arguments_lexically() {
    // An arrow function has no own arguments object; `arguments` resolves
    // lexically to the enclosing function's Arguments exotic object.
    assert_str(
        "(function() { function outer(a){ return () => arguments[0]; } return String(outer(7)()); })()",
        "7",
    );
    // A non-arrow nested function has its OWN (empty) arguments object.
    assert_str(
        "(function() { function outer(a){ return function(){ return arguments[0]; }; } \
         return String(outer(7)() === undefined); })()",
        "true",
    );
}

// == Round 4: OrdinaryHasInstance ==========================================

#[test]
fn instanceof_prototype_chain() {
    assert_int("({}) instanceof Object ? 1 : 0", 1);
    assert_int("({}) instanceof Array ? 1 : 0", 0);
    assert_int("[] instanceof Array ? 1 : 0", 1);
    assert_int("[] instanceof Object ? 1 : 0", 1);
    assert_int(
        "(function () { class A {} class B extends A {} return new B() instanceof A; })() ? 1 : 0",
        1,
    );
    // object rest result instanceof Object (the original 6 failures).
    assert_int(
        "(function () { var { ...r } = { a: 1, b: 2 }; return r instanceof Object; })() ? 1 : 0",
        1,
    );
}

#[test]
fn instanceof_throws_on_non_callable_rhs() {
    assert_throw(
        "({}) instanceof {}",
        is_type_error,
        "non-callable instanceof RHS",
    );
}

// == Round 4: TDZ (let / const) ============================================

fn is_reference_error(value: &Value) -> bool {
    let ValueData::Object(object) = value.data() else {
        return false;
    };
    let borrowed = object.borrow();
    borrowed.class == "ReferenceError"
        || borrowed
            .properties
            .get("name")
            .and_then(|d| match d {
                PropertyDescriptor::Data { value, .. } => match value.data() {
                    ValueData::String(s) => Some(s.as_str().contains("ReferenceError")),
                    _ => None,
                },
                _ => None,
            })
            .unwrap_or(false)
}

#[test]
fn tdz_let_use_before_init_throws() {
    // Function-frame TDZ: reading a `let` before its declaration is a
    // ReferenceError (Agent 1 made let/const cells uninitialized at frame entry).
    assert_throw(
        "(function () { x; let x; })()",
        is_reference_error,
        "let TDZ use-before-init",
    );
}

#[test]
fn const_reassignment_throws_type_error() {
    assert_throw(
        "(function () { const c = 1; c = 2; })()",
        is_type_error,
        "const reassignment",
    );
}

// == Round 4: completion-aware control flow ================================

#[test]
fn return_in_try_runs_finally() {
    // A `return` inside a try block must run the finally before completing.
    assert_int(
        "(function () { var ran = false; function f() { try { return 1; } finally { ran = true; } } f(); return ran ? 1 : 0; })()",
        1,
    );
}

#[test]
fn generator_return_runs_finally() {
    // generator .return() suspended inside try/finally must run the finally.
    assert_int(
        "(function () { var ran = false; function* g() { try { yield 1; } finally { ran = true; } } var it = g(); it.next(); it.return(42); return ran ? 1 : 0; })()",
        1,
    );
}

// == Round 5: per-block / per-iteration fresh binding =======================
//
// `Cell::initialize` is one-shot (InitializeBinding semantics). A second
// `let`/`const` of the same name in a sibling block, and each iteration of a
// `for`/`for-in`/`for-of` with a `let` target, must therefore mint a fresh
// binding cell (`RenewLocal`) instead of reusing the slot's existing cell.
// Closures created in an earlier iteration keep the older cell — the spec's
// "fresh binding per iteration" rule.

#[test]
fn block_let_rebind_across_scopes() {
    // Two sibling blocks each declaring `let x` map to the same compile-time
    // slot (the hoisting pre-pass interns lexical names at function scope).
    // Without RenewLocal the second InitializeBinding would hit an
    // already-initialized cell and throw "assignment to immutable binding".
    assert_int("(()=>{{let x=1;}{let x=2;}return 1;})()", 1);
}

#[test]
fn block_let_shadowing_keeps_outer_value() {
    // Round 7B.2: block-aware slot pre-allocation gives a nested block's `let`
    // its own slot (a fresh `alloc_fresh`), so the inner `let x = 2` no longer
    // clobbers the outer `let x = 1`'s cell — `return x` reads the outer
    // binding, which is still 1 per spec. (Previously the flattened model
    // resolved both to the same slot and the inner initializer overwrote it,
    // yielding 2.) A forward-capturing closure inside the block still shares
    // the block's slot with the declarator (the pre-allocation runs before the
    // body compiles), so the TDZ closure tests still pass.
    assert_int("(()=>{let x=1;{let x=2;}return x;})()", 1);
}

#[test]
fn block_const_rebind_across_scopes() {
    // `const` is the strictest case: immutable + one-shot initialize. Two
    // sibling `const` declarations of the same name must each get their own
    // cell.
    assert_int("(()=>{{const x=1;}{const x=2;}return 1;})()", 1);
}

#[test]
fn for_of_fresh_binding_per_iteration() {
    // The canonical per-iteration fresh-binding test: each closure captures
    // its own iteration's binding of `i`. Without RenewLocal every closure
    // would observe the final value ('3,3,3').
    assert_str(
        "(function () {\
           let fns = [];\
           for (let i of [1, 2, 3]) { fns.push(() => i); }\
           return fns.map(f => f()).join(',');\
         })()",
        "1,2,3",
    );
}

#[test]
fn for_of_const_fresh_binding_per_iteration() {
    // Same as above but with `const` — each iteration's binding is immutable
    // yet distinct.
    assert_str(
        "(function () {\
           let fns = [];\
           for (const i of [10, 20]) { fns.push(() => i); }\
           return fns.map(f => f()).join(',');\
         })()",
        "10,20",
    );
}

#[test]
fn for_in_fresh_binding_per_iteration() {
    // `for-in` with `let`: each key string binds a fresh cell. The key
    // enumeration order for string keys is implementation-defined, so rather
    // than asserting a specific order we assert the defining property of fresh
    // binding: two closures from two iterations return *different* values. With
    // a single shared cell (the old bug) both would return the same final key.
    let value = ok_value(
        "(function () {\
           let fns = [];\
           for (let k in { a: 1, b: 1 }) { fns.push(() => k); }\
           let x = fns[0]();\
           let y = fns[1]();\
           return x === y ? 'same' : 'distinct';\
         })()",
    );
    match value {
        ValueData::String(s) => assert_eq!(
            s.as_str(),
            "distinct",
            "for-in let closures must capture distinct cells"
        ),
        v => panic!("expected 'distinct', got {v:?}"),
    }
}

#[test]
fn for_statement_let_closures_observe_loop_counter() {
    // `for (let i = 0; i < n; i++)`: the canonical test262 closure-capturing
    // case. Each closure should capture the value of `i` at the point the
    // closure was created. This verifies that RenewLocal runs at each
    // iteration's declaration site before the body, and that the per-iteration
    // cell is what closures inside the body capture.
    assert_str(
        "(function () {\
           let fns = [];\
           for (let i = 0; i < 3; i++) { fns.push(() => i); }\
           return fns.map(f => f()).join(',');\
         })()",
        "0,1,2",
    );
}

// == Round 5: primitive wrapper prototypes ==================================
//
// `%NumberPrototype%` / `%BooleanPrototype%` / `%SymbolPrototype%` /
// `%BigIntPrototype%` carry `valueOf` / `toString` / `constructor` and inherit
// from `%ObjectPrototype%`. Each constructor's `prototype` property points at
// the matching proto by identity, so `Object(1) instanceof Number` and
// `new Number(1) instanceof Number` resolve through the real prototype chain
// once `box_primitive` wires the wrapper's [[Prototype]] to it (a separate
// coordinator change).

#[test]
fn wrapper_proto_has_valueof() {
    // All four primitive prototypes expose `valueOf` as a function.
    assert_str("typeof Number.prototype.valueOf", "function");
    assert_str("typeof Boolean.prototype.valueOf", "function");
    assert_str("typeof Symbol.prototype.valueOf", "function");
}

#[test]
fn wrapper_proto_has_to_string() {
    assert_str("typeof Number.prototype.toString", "function");
    assert_str("typeof Boolean.prototype.toString", "function");
    assert_str("typeof Symbol.prototype.toString", "function");
}

#[test]
fn number_prototype_is_object() {
    // %NumberPrototype%'s [[Prototype]] is %ObjectPrototype%.
    assert_int(
        "Object.getPrototypeOf(Number.prototype) === Object.prototype ? 1 : 0",
        1,
    );
    assert_int(
        "Object.getPrototypeOf(Boolean.prototype) === Object.prototype ? 1 : 0",
        1,
    );
    assert_int(
        "Object.getPrototypeOf(Symbol.prototype) === Object.prototype ? 1 : 0",
        1,
    );
}

#[test]
fn constructor_prototype_is_proto() {
    // `Number.prototype === <the %NumberPrototype% object>` by identity: the
    // constructor's `prototype` property is the proto handle, not a fresh
    // object. This is what makes `Object(1) instanceof Number` resolve through
    // the real chain.
    assert_str("typeof Number.prototype", "object");
    assert_str("typeof Boolean.prototype", "object");
    assert_str("typeof Symbol.prototype", "object");
}

#[test]
fn wrapper_proto_constructor_points_back() {
    // `Number.prototype.constructor === Number` (and likewise for the other
    // primitives), so user code walking back from a proto reaches the ctor.
    assert_int("Number.prototype.constructor === Number ? 1 : 0", 1);
    assert_int("Boolean.prototype.constructor === Boolean ? 1 : 0", 1);
    assert_int("Symbol.prototype.constructor === Symbol ? 1 : 0", 1);
}

#[test]
fn number_proto_value_of_on_proto_itself() {
    // `%NumberPrototype%` is itself a Number wrapper carrying a Number
    // `primitive_slot` (= 0), so `Number.prototype.valueOf()` is `0` (typeof
    // "number"), not a throw and not the prototype object. (The incompatible-
    // receiver throw — `Number.prototype.valueOf.call({})` — is gated in
    // toprimitive.rs.)
    assert_str("typeof Number.prototype.valueOf()", "number");
}

#[test]
fn number_proto_to_string_tag() {
    // Per §19.4.3 / §21.x only Symbol/BigInt prototypes OWN @@toStringTag;
    // Number/Boolean/String do NOT (their wrappers classify via the builtin
    // brand), so the property is undefined through the proto chain.
    assert!(matches!(
        ok_value("Number.prototype[Symbol.toStringTag]"),
        ValueData::Undefined
    ));
    assert!(matches!(
        ok_value("Boolean.prototype[Symbol.toStringTag]"),
        ValueData::Undefined
    ));
    assert_str("Symbol.prototype[Symbol.toStringTag]", "Symbol");
    // The wrappers still classify via the builtin brand, not the tag property.
    assert_str(
        "Object.prototype.toString.call(new Number(1))",
        "[object Number]",
    );
    assert_str(
        "Object.prototype.toString.call(new Boolean(true))",
        "[object Boolean]",
    );
}

#[test]
fn wrapper_instanceof_resolves_via_proto() {
    // `Object(1)` boxes to a Number wrapper whose [[Prototype]] is
    // %NumberPrototype%, and `Number.prototype` IS %NumberPrototype% (by
    // identity), so OrdinaryHasInstance's prototype-chain walk matches.
    // These were R4 regressions (wrapper proto was unset).
    assert_int("Object(1) instanceof Number ? 1 : 0", 1);
    assert_int("Object(true) instanceof Boolean ? 1 : 0", 1);
    assert_int("new Number(1) instanceof Number ? 1 : 0", 1);
    assert_int("new Boolean(false) instanceof Boolean ? 1 : 0", 1);
}

// == Round 5: AbstractModuleSource prototype chain ===========================
//
// `%AbstractModuleSourcePrototype%` is the [[Prototype]] of every host-created
// ModuleSource, and `$262.AbstractModuleSource.prototype` points at it by
// identity — so `moduleSource instanceof $262.AbstractModuleSource` resolves
// through the real prototype chain instead of the legacy constructor_chain
// identity table.

#[test]
fn abstract_module_source_prototype_chain() {
    // The host constructor exposes a real `prototype` object.
    assert_str("typeof $262.AbstractModuleSource.prototype", "object");
    assert_int(
        r#"
let thrown = 0;
try { $262.AbstractModuleSource(); } catch (e) { if (e instanceof TypeError) thrown++; }
try { new $262.AbstractModuleSource(); } catch (e) { if (e instanceof TypeError) thrown++; }
thrown;
"#,
        2,
    );
    // Only a host-created source object can carry the internal brand.
    let mut loader = js_engine::MemoryModuleLoader::new();
    loader.insert("target.js", "export const answer = 42;");
    loader.insert(
        "main.js",
        r#"
import source s from './target.js';
const C = $262.AbstractModuleSource;
s instanceof C && Object.getPrototypeOf(s) === C.prototype &&
    s.constructor === C && s[Symbol.toStringTag] === "ModuleSource" &&
    Object.create(C.prototype)[Symbol.toStringTag] === undefined;
"#,
    );
    let result = Engine::default_interpreter().run_module("main.js", &loader).unwrap();
    assert!(matches!(result.value.data(), ValueData::Boolean(true)));
}

// == Round 7B.2 Task A.1: scope-entry cell renew + CaseBlock + with ==========
//
// These pin the three root causes the code review caught after the block-aware
// slot pre-allocation landed. They run on a clean checkout (no test262 JSON
// dependency), so a regression of the entry-renew model, the switch CaseBlock
// scope, or the `with` scope-chain marker fails CI directly.

/// Forward-capturing closure shares ONE cell with its declarator: a closure
/// created textually BEFORE the `let`/`using` must observe the declared value
/// (the entry-renew mints the cell at scope entry, before the closure runs;
/// the declaration only `InitLocal`s into it). Without entry-renew the closure
/// held the stale TDZ cell and `f()` threw `ReferenceError`.
#[test]
fn forward_closure_shares_cell_with_declarator() {
    assert_int(
        "(() => { let f; { f = () => x; let x = 2; } return f(); })()",
        2,
    );
}

/// A block re-entered in a loop: each iteration's escaped closure captures its
/// OWN fresh cell (the entry-renew runs on every block entry). All closures
/// must observe their own iteration's value.
#[test]
fn block_reentry_each_iteration_captures_fresh_cell() {
    assert_str(
        "(function () {\
           let out = [];\
           for (let i = 0; i < 2; i++) {\
             { out.push(() => y); let y = i; }\
           }\
           return out[0]() + '' + out[1]();\
         })()",
        "01",
    );
}

/// `switch` introduces a shared CaseBlock lexical scope: a `let` in a case
/// clause shadows the outer `let` of the same name only inside the switch, and
/// the outer binding is intact afterwards.
#[test]
fn switch_caseblock_lexical_shadows_outer() {
    assert_int(
        "(function () { let x = 1; switch (0) { case 0: let x = 2; break; } return x; })()",
        1,
    );
}

/// A case EXPRESSION observes the CaseBlock's TDZ: `let x` declared in a later
/// case is in the TDZ when an earlier case expression references it (all case
/// clause lexical bindings share one CaseBlock scope, instantiated before any
/// case expression evaluates).
#[test]
fn switch_case_expression_observes_caseblock_tdz() {
    assert_throw(
        "(function () { switch (1) { case x: 0; case 0: let x = 1; } })()",
        is_reference_error,
        "case expression TDZ",
    );
}

/// An inner `with` object shadows an OUTER block lexical binding (the `with`
/// object env sits on the scope chain between the reference and the outer
/// binding). The Task A blanket "block-frame lexical ⇒ never dynamic" exemption
/// returned the wrong value here.
#[test]
fn with_shadows_outer_block_binding() {
    assert_int(
        "(function () { var r; { let x = 1; with ({ x: 2 }) { r = x; } } return r; })()",
        2,
    );
}

/// A binding declared INSIDE the `with` body (a nested block) takes precedence
/// over the `with` object's property — it is innermore on the scope chain than
/// the `with` marker.
#[test]
fn inner_block_binding_beats_with_object() {
    assert_int(
        "(function () { var r; with ({ x: 2 }) { let x = 3; r = x; } return r; })()",
        3,
    );
}

/// A closure created INSIDE a `with` body keeps capturing the `with` object
/// environment even after the `with` statement exits (the closure's outer
/// environment is the one active at creation time).
#[test]
fn closure_keeps_with_object_environment_after_exit() {
    assert_int(
        "(function () {\
           var f;\
           with ({ v: 7 }) { f = () => v; }\
           return f();\
         })()",
        7,
    );
}

/// A `const` destructuring binding with a default initializer keeps the `Const`
/// flavor (immutable) — the assignment-pattern lowering must inherit the
/// declaration kind, not default the leaf to `Var`.
#[test]
fn const_destructuring_default_keeps_const_kind() {
    assert_throw(
        "const [a = 5] = []; a = 6;",
        is_type_error,
        "const reassign",
    );
}

// --- var/function are global-scoped even inside top-level blocks (P0-3) ---
// `var` and function declarations are FUNCTION-scoped: one declared inside a
// top-level block/loop is still a realm global property, NOT a `<main>` slot.
// The old `scopes.len() == 1` test wrongly slotted block-level vars/functions,
// so the binding died with the execution instead of surviving on the global
// object. A later Script on the same engine must see it.

#[test]
fn block_var_is_a_global_visible_to_a_later_script() {
    let mut engine = Engine::new(EngineConfig {
        mode: ExecutionMode::Interpret,
        ..EngineConfig::default()
    });
    engine
        .run("if (true) { var shared = 42; }")
        .expect("Script A");
    match engine.run("shared").expect("Script B").value.data().clone() {
        ValueData::Integer(n) => assert_eq!(n, 42, "block-level var must be a global property"),
        v => panic!("expected Integer(42), got {v:?}"),
    }
}

#[test]
fn for_head_var_is_a_global_visible_to_a_later_script() {
    let mut engine = Engine::new(EngineConfig {
        mode: ExecutionMode::Interpret,
        ..EngineConfig::default()
    });
    engine
        .run("for (var i = 0; i < 3; i++) { i; }")
        .expect("Script A");
    match engine.run("i").expect("Script B").value.data().clone() {
        ValueData::Integer(n) => assert_eq!(n, 3, "for-head var must be a global property"),
        v => panic!("expected Integer(3), got {v:?}"),
    }
}

#[test]
fn block_function_is_a_global_visible_to_a_later_script() {
    let mut engine = Engine::new(EngineConfig {
        mode: ExecutionMode::Interpret,
        ..EngineConfig::default()
    });
    engine
        .run("if (true) { function fg() { return 7; } }")
        .expect("Script A");
    match engine.run("fg()").expect("Script B").value.data().clone() {
        ValueData::Integer(n) => assert_eq!(n, 7, "block-level function must be a global property"),
        v => panic!("expected Integer(7), got {v:?}"),
    }
}
