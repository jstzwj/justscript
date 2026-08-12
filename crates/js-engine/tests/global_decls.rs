//! Permanent regression tests for the global-declaration model (reviewer
//! Task 2 P0 fixes):
//! 1. Restricted globals (NaN/Infinity/undefined) are real global_object own
//!    properties with `{writable:false, enumerable:false, configurable:false}`.
//! 2. Strict PutValue on a non-writable global property throws TypeError;
//!    sloppy PutValue silently no-ops.
//! 3. `CreateGlobalFunctionBinding` preserves a pre-existing non-configurable
//!    writable+enumerable data property instead of forcing `configurable:D`.
//! 4. A sloppy direct eval whose caller is the Script global environment
//!    (frame `runs_in_global_scope`) leaks its `var` to the global object.

use js_engine::{Engine, EngineConfig, ExecutionMode};
use js_runtime::value::{Value, ValueData};

fn engine() -> Engine {
    Engine::new(EngineConfig {
        mode: ExecutionMode::Interpret,
        ..EngineConfig::default()
    })
}

fn data(value: &Value) -> ValueData {
    value.data().clone()
}

/// Run a Script with the test262 harness installed and return its completion
/// value rendered as a string, panicking on any thrown exception.
fn run(src: &str) -> String {
    let mut e = engine();
    e.install_test262_harness();
    let result = e.run(src).expect("script should complete without error");
    match data(&result.value) {
        ValueData::String(s) => s.to_string(),
        v => format!("{v:?}"),
    }
}

/// ECMA-262 18.1.1: NaN/Infinity/undefined are own properties of the global
/// object with `{writable:false, enumerable:false, configurable:false}`. They
/// MUST be real global_object properties (not just the intrinsics cache) so
/// `CanDeclareGlobalFunction` sees a non-configurable, non-writable, non-
/// enumerable data descriptor and rejects `function NaN(){}`.
#[test]
fn restricted_global_descriptors_are_readonly() {
    for name in ["NaN", "Infinity", "undefined"] {
        let src = format!(
            "var d = Object.getOwnPropertyDescriptor(globalThis, '{name}'); \
             String(d.writable) + ',' + String(d.enumerable) + ',' + String(d.configurable)"
        );
        assert_eq!(run(&src), "false,false,false", "descriptor for {name}");
    }
}

/// Sloppy assignment to a restricted global silently no-ops (ECMA-262 PutValue
/// on a non-writable data property returns false; sloppy mode ignores it), so
/// NaN stays NaN and Infinity stays Infinity.
#[test]
fn assign_restricted_global_sloppy_is_noop() {
    assert_eq!(run("NaN = 1; String(Number.isNaN(NaN))"), "true");
    assert_eq!(run("Infinity = 0; String(Infinity)"), "Infinity");
}

/// Strict assignment to a non-writable global property throws TypeError
/// (PutValue: `[[Set]]` returns false and a strict reference throws).
#[test]
fn assign_restricted_global_strict_throws() {
    let src = "'use strict'; var threw = false; try { NaN = 1; } catch(e) { threw = true; } String(threw)";
    assert_eq!(run(src), "true");
}

#[test]
fn delete_preserves_reference_semantics_and_global_descriptors() {
    assert_eq!(
        run("var a = delete missingName;
             var b = delete (parenthesizedMissingName);
             var c = delete NaN;
             globalThis.configurableGlobal = 1;
             var d = delete configurableGlobal;
             [a, b, c, d, Number.isNaN(NaN),
              Object.prototype.hasOwnProperty.call(globalThis, 'configurableGlobal')].join(',')"),
        "true,true,false,true,true,false"
    );
}

#[test]
fn typeof_global_performs_observable_get_before_intrinsic_fallback() {
    assert_eq!(
        run("var calls = 0;
             Object.defineProperty(globalThis, 'observed', {
               get: function() { calls++; return 7; }, configurable: true
             });
             var observedType = typeof observed;
             Object.defineProperty(globalThis, 'eval', {
               value: 5, writable: true, configurable: true
             });
             observedType + ',' + calls + ',' + (typeof eval) + ',' + (typeof missingName)"),
        "number,1,number,undefined"
    );
}

/// `CreateGlobalFunctionBinding` (ECMA-262 9.1.1.2): when a name already has a
/// non-configurable writable+enumerable data property, the function binding
/// reuses it PRESERVING `configurable:false` (the spec's descriptor omits
/// `[[Configurable]]). Forcing `configurable:deletable` would trip
/// `define_own_property`'s non-configurable→configurable rejection and silently
/// drop the function — a global eval (`deletable=true`) regressed here.
#[test]
fn global_eval_function_preserves_non_configurable_binding() {
    let src = "Object.defineProperty(globalThis, 'g', {value: 1, writable: true, enumerable: true, configurable: false}); \
               eval('function g() { return 2; }'); \
               var d = Object.getOwnPropertyDescriptor(globalThis, 'g'); \
               String(typeof g) + ',' + String(d.configurable) + ',' + String(g())";
    assert_eq!(run(src), "function,false,2");
}

/// A sloppy direct eval whose caller IS the global environment leaks its
/// top-level `var` to the global object. The caller (`<main>` Script frame) has
/// `runs_in_global_scope = true`, so `caller_is_global` is true and the eval
/// body's `is_global_body` routes the `var` into GlobalDeclarationInstantiation.
#[test]
fn direct_eval_in_script_global_leaks_var_to_global() {
    let src = "var before = (typeof globalThis.leaked); eval('var leaked = 5'); \
               String(before) + ',' + String(typeof globalThis.leaked)";
    assert_eq!(run(src), "undefined,number");
}

/// Strict PutValue timing (ECMA-262 13.15.2): `undeclared = (this.undeclared = 5)`
/// must throw ReferenceError. The LHS reference is resolved BEFORE the RHS; even
/// though the RHS creates a global property named `undeclared`, the LHS reference
/// was unresolvable at resolution time, so PutValue on a strict unresolvable
/// reference throws. The prepared BindingReference fixes resolvability before
/// the RHS runs and is NOT re-resolved afterwards.
#[test]
fn strict_assignment_unresolvable_lhs_throws_after_rhs_creates_name() {
    let src = "'use strict'; var threw = false; \
               try { undeclared = (this.undeclared = 5); } catch (e) { threw = true; } \
               String(threw)";
    assert_eq!(run(src), "true");
}

/// Sloppy equivalent does NOT throw — the unresolvable LHS creates a legacy
/// implicit global property.
#[test]
fn sloppy_assignment_unresolvable_lhs_creates_global() {
    let src = "undeclared2 = (this.undeclared2 = 5); String(globalThis.undeclared2)";
    assert_eq!(run(src), "5");
}

/// A strict assignment to a DECLARED global `var` resolves (resolvable) and
/// writes normally — the pre-resolve path must not regress ordinary strict
/// global writes (the prepared reference sees the GDI-created object binding).
#[test]
fn strict_assignment_to_declared_global_var_writes() {
    let src = "'use strict'; var gv = 1; gv = 2; String(gv)";
    assert_eq!(run(src), "2");
}

#[test]
fn declared_global_object_fast_path_preserves_descriptor_semantics() {
    assert_eq!(
        run_two(
            r#"
            var gets = 0;
            var sets = 0;
            Object.defineProperty(globalThis, "value", {
                get: function() { gets++; return 10; },
                set: function(v) { sets += v; },
                configurable: true
            });
            "#,
            r#"
            var value = 1;
            var read = value;
            value = 7;
            [read, gets, sets, globalThis.gets, globalThis.sets].join(",")
            "#,
        ),
        "10,1,8,1,8"
    );
}

#[test]
fn declared_global_object_fast_path_preserves_global_identity() {
    assert_eq!(
        run("var counter = 1; counter++; globalThis.counter += 3; String(counter)"),
        "5"
    );
}

#[test]
fn declared_global_update_recreates_property_deleted_during_coercion() {
    assert_eq!(
        run_two(
            r#"
            globalThis.value = { valueOf: function() {
                delete globalThis.value;
                return 4;
            } };
            "#,
            r#"
            var value;
            var old = value++;
            [old, value, globalThis.value,
             Object.prototype.hasOwnProperty.call(globalThis, "value")].join(",")
            "#,
        ),
        "4,5,5,true"
    );
}

#[test]
fn declared_global_update_preserves_accessor_get_and_set() {
    assert_eq!(
        run_two(
            r#"
            var storage = 10;
            var gets = 0;
            var sets = 0;
            Object.defineProperty(globalThis, "value", {
                get: function() { gets++; return storage; },
                set: function(next) { sets++; storage = next; },
                configurable: true
            });
            "#,
            r#"
            var value;
            var old = value++;
            [old, storage, gets, sets].join(",")
            "#,
        ),
        "10,11,1,1"
    );
}

/// Run TWO Scripts on the same engine — the second Script cannot see the
/// first's compile-time bindings, so a top-level `let`/`const`/`class` from the
/// first Script resolves to `Global` in the second and must be found at runtime
/// in the Global Environment Record's Declarative sub-record (`global_lexical`).
fn run_two(first: &str, second: &str) -> String {
    let mut e = engine();
    e.install_test262_harness();
    e.run(first)
        .expect("first script should complete without error");
    let result = e
        .run(second)
        .expect("second script should complete without error");
    match data(&result.value) {
        ValueData::String(s) => s.to_string(),
        v => format!("{v:?}"),
    }
}

/// ECMA-262 18.2.1.2 EvalDeclarationInstantiation: `CanDeclareGlobalFunction`
/// is an ATOMIC pre-check — if ANY top-level function declaration in the eval
/// body names a restricted global (NaN/Infinity/undefined: non-configurable,
/// non-writable, non-enumerable), the eval throws TypeError and NO function/var
/// binding is created (the check precedes CreateGlobalFunctionBinding/
/// CreateGlobalVarBinding). The caller here has a `catch (e)` binding, so the
/// direct eval's synthetic outer scope is non-empty and its `<main>` sits at a
/// non-zero scope index — the eval must STILL route top-level functions through
/// the global Object sub-record so the pre-check runs (`is_main`, not
/// `scope_idx == 0`).
#[test]
fn eval_non_definable_function_throws_and_creates_no_binding() {
    let src = r#"
        var threw = false;
        try { eval("function shouldNotBeDefined(){} function NaN(){}"); }
        catch (e) { threw = true; }
        String(threw) + ',' + String(Object.getOwnPropertyDescriptor(this, "shouldNotBeDefined"));
    "#;
    assert_eq!(run(src), "true,undefined");
}

/// Same atomicity for a `var` sharing the eval body with the offending
/// function: `var shouldNotBeDefined` must NOT be created when `function NaN`
/// trips `CanDeclareGlobalFunction`.
#[test]
fn eval_non_definable_var_throws_and_creates_no_binding() {
    let src = r#"
        var threw = false;
        try { eval("var shouldNotBeDefined; function NaN(){}"); }
        catch (e) { threw = true; }
        String(threw) + ',' + String(Object.getOwnPropertyDescriptor(this, "shouldNotBeDefined"));
    "#;
    assert_eq!(run(src), "true,undefined");
}

/// Cross-Script global lexical write: a `let` declared at the top level of one
/// Script lives in `global_lexical`; a STRICT assignment to it in a later
/// Script (which resolves the name to `Global` at compile time) must route
/// through the Declarative sub-record, not throw ReferenceError.
#[test]
fn cross_script_global_lexical_strict_write() {
    assert_eq!(
        run_two(
            "let cross_lex = 1;",
            "'use strict'; cross_lex = 2; String(cross_lex)"
        ),
        "2"
    );
}

/// Cross-Script `const` is immutable: a strict write rejects with TypeError
/// (the cell's own rule), not ReferenceError.
#[test]
fn cross_script_global_const_strict_write_rejects() {
    let second = "'use strict'; var threw = false; try { cross_c = 2; } catch(e) { threw = true; } String(threw)";
    assert_eq!(run_two("const cross_c = 1;", second), "true");
}

/// Cross-Script global lexical read: `GetGlobal` already consults
/// `global_lexical`; this pins the read path alongside the write.
#[test]
fn cross_script_global_lexical_read() {
    assert_eq!(
        run_two("let cross_read = 42;", "'use strict'; String(cross_read)"),
        "42"
    );
}

/// Cross-Script `class` (a lexical, `let`-like) is mutable.
#[test]
fn cross_script_global_class_strict_write() {
    let second = "'use strict'; var before = typeof CrossCls; CrossCls = 5; String(before) + ',' + String(CrossCls)";
    assert_eq!(run_two("class CrossCls {};", second), "function,5");
}
