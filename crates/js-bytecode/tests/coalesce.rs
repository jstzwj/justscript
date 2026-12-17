//! Regression tests for nullish coalescing. Both branches must leave the
//! result in the same register without disturbing computed class keys.

use js_bytecode::{compile_program, verify_module, Opcode};
use js_runtime::{Value, ValueData};
use js_vm::Interpreter;
use std::rc::Rc;

/// Parse, compile, verify, and execute a script, returning the completion value.
fn run(src: &str) -> Value {
    let prog = js_parser::parse(src).expect("parse");
    let module = compile_program(&prog).expect("compile");
    verify_module(&module).expect("bytecode must verify");
    Interpreter::fresh()
        .run_module(Rc::new(module))
        .unwrap_or_else(|e| panic!("run failed: {:?}", e))
}

fn as_i64(v: &Value) -> i64 {
    match v.data() {
        ValueData::Integer(i) => *i as i64,
        ValueData::Number(n) => *n as i64,
        other => panic!("expected number, got {:?}", other),
    }
}

#[test]
fn nullish_bytecode_shape_matches_canonical_lowering() {
    let prog = js_parser::parse("null ?? 7").expect("parse");
    let module = compile_program(&prog).expect("compile");
    verify_module(&module).expect("valid control flow");
    let code = &module.main.code;
    let pc = code
        .iter()
        .position(|ins| ins.op == Opcode::JumpIfNullish)
        .unwrap();
    let branch = code[pc];
    let skip = code[pc + 1];
    assert_eq!(code[pc - 1].op, Opcode::LdaNull);
    assert_eq!(code[pc - 1].a, branch.b);
    assert_eq!(skip.op, Opcode::Jump);
    assert_eq!(branch.a as usize, pc + 2);
    let rhs = code[branch.a as usize];
    assert_eq!(rhs.op, Opcode::LdaConst);
    assert_eq!(rhs.a, branch.b);
    assert!(skip.a > branch.a);
    let join = code[skip.a as usize];
    assert_eq!(join.op, Opcode::SetCompletionValue);
    assert_eq!(join.a, branch.b);
}

// ---------------------------------------------------------------------------
// Task 2b: non-nullish LHS must NOT evaluate the RHS (short-circuit).
// ---------------------------------------------------------------------------

#[test]
fn non_nullish_lhs_does_not_evaluate_rhs() {
    // LHS is a truthy number; the RHS is a side-effecting call. The body
    // returns the call counter so we can prove the RHS never ran.
    let src = "var calls = 0; function f() { calls = calls + 1; return 9; } 5 ?? f(); calls";
    assert_eq!(
        as_i64(&run(src)),
        0,
        "RHS must not run when LHS is non-nullish"
    );

    // Also cover `0`, `""`, `false`, and `NaN` — these are falsy but NOT
    // nullish, so `??` must still short-circuit and keep them.
    for lhs in ["0", "\"\"", "false", "NaN"] {
        let src = format!(
            "var calls = 0; function f() {{ calls = calls + 1; return 9; }} ({}) ?? f(); calls",
            lhs
        );
        assert_eq!(
            as_i64(&run(&src)),
            0,
            "RHS must not run for falsy-but-non-nullish LHS ({:?})",
            lhs
        );
    }
}

// ---------------------------------------------------------------------------
// Task 2c: null / undefined LHS evaluates the RHS exactly once.
// ---------------------------------------------------------------------------

#[test]
fn null_lhs_evaluates_rhs_exactly_once() {
    for lhs in ["null", "undefined"] {
        let src = format!(
            "var calls = 0; function f() {{ calls = calls + 1; return 42; }} ({}) ?? f(); calls",
            lhs
        );
        assert_eq!(
            as_i64(&run(&src)),
            1,
            "RHS must run exactly once for nullish LHS ({:?})",
            lhs
        );
    }
}

#[test]
fn nullish_completion_is_lhs_when_non_nullish_rhs_when_nullish() {
    // Non-nullish: completion is the LHS value (5), not the RHS.
    assert_eq!(as_i64(&run("5 ?? 9")), 5);
    // Null LHS: completion is the RHS.
    assert_eq!(as_i64(&run("null ?? 9")), 9);
    // Undefined LHS: completion is the RHS.
    assert_eq!(as_i64(&run("undefined ?? 9")), 9);
}

// ---------------------------------------------------------------------------
// Task 2d: nested `??` preserves the result register (a ?? b ?? c).
// ---------------------------------------------------------------------------

#[test]
fn nested_coalesce_preserves_result() {
    // First non-nullish wins: undefined -> null -> 9.
    assert_eq!(as_i64(&run("undefined ?? null ?? 9")), 9);
    // The first operand is the result when non-nullish.
    assert_eq!(as_i64(&run("1 ?? 2 ?? 3")), 1);
    // A null in the middle falls through to the last operand.
    assert_eq!(as_i64(&run("null ?? null ?? 7")), 7);

    // Side-effect accounting across a nested chain: each RHS that runs must run
    // at most once, and the chain must stop at the first non-nullish value.
    let src = "var log = 0; \
               function mark(n) { log = log * 10 + n; return n === 2 ? null : n; } \
               mark(1) ?? mark(2) ?? mark(3); \
               log";
    // mark(1)=1 (non-nullish) -> short-circuit, log == 1.
    assert_eq!(as_i64(&run(src)), 1);

    let src2 = "var log = 0; \
                function mark(n) { log = log * 10 + n; return n <= 2 ? null : n; } \
                mark(1) ?? mark(2) ?? mark(3); \
                log";
    // mark(1)=null, mark(2)=null, mark(3)=3 -> log == 123.
    assert_eq!(as_i64(&run(src2)), 123);
}

// ---------------------------------------------------------------------------
// Task 2e: a computed class key using `??` evaluates the key once and leaves
// the class constructor intact.
// ---------------------------------------------------------------------------

#[test]
fn computed_class_key_with_coalesce_evaluates_once_and_keeps_constructor() {
    // The key expression is `base ?? "computed"`. The key is computed exactly
    // once, the resulting method is installed, and `new C()` still works.
    let src = r#"
        var keyCalls = 0;
        function recordKey() { keyCalls = keyCalls + 1; return "k"; }
        var base = null;
        class C {
            [base ?? recordKey()]() { return 42; }
            constructor() { this.field = 7; }
        }
        var c = new C();
        var result = c.k();
        result + c.field + keyCalls
    "#;
    assert_eq!(as_i64(&run(src)), 42 + 7 + 1);

    // Non-nullish base: the RHS of `??` must not run, and the base string is
    // used as the key.
    let src2 = r#"
        var calls = 0;
        function boom() { calls = calls + 1; return "never"; }
        class C { ["m" ?? boom()]() { return 5; } }
        var r = new C().m();
        r + "_" + calls
    "#;
    let v = run(src2);
    match v.data() {
        ValueData::String(s) => assert_eq!(s.as_str(), "5_0"),
        other => panic!("expected \"5_0\", got {:?}", other),
    }
}

#[test]
fn class_with_coalesce_key_is_callable_and_constructible() {
    // A class whose only member uses a `??` computed key must still produce a
    // working constructor and a callable method.
    let src = r#"
        class C {
            [null ?? "compute"]() { return 99; }
        }
        new C().compute()
    "#;
    assert_eq!(as_i64(&run(src)), 99);
}
