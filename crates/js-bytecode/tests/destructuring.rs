//! Bytecode-level tests for the unified destructuring pattern lowering.
//!
//! This file pins the *compiler* invariants required by PLAN.md Agent B:
//!
//! - One shared recursive walker (`lower_pattern`) services every destructuring
//!   entry point (var/let/const, function/arrow/generator/async-generator and
//!   class-method params, catch, assignment expressions, classic `for` and
//!   `for-of` heads). There is no per-entry-point duplication.
//! - Every array pattern drives the **iterator protocol**: it emits
//!   `GetIterator` + `IterStep`/`IterValue`/`IterCollect`/`IterClose`, never
//!   the old `GetProp` integer-index shortcut.
//! - Array rest uses `IterCollect` (a real iterator-to-list), not a
//!   placeholder `NewArray 0`.
//! - A close scope covers both the normal and the abrupt path of every array
//!   pattern and every `for-of` body (the iterator is closed via `IterClose`
//!   on `break`/`continue`/`return`/throw, not only on the happy path).
//! - Object rest lowers through the frozen 3-input `CopyDataProperties`
//!   contract `[target, source, excluded] -> [target]`, with the excluded
//!   list built from the keys destructured so far.
//! - Object spread also passes the 3-input shape (with an empty exclusion).
//!
//! These are structural assertions over the compiled `BytecodeModule`. They do
//! not execute the program (the VM is owned by Agent A and exercises the same
//! opcodes elsewhere); a change to the *lowering shape* is exactly what these
//! tests guard, independently of runtime correctness.

use js_bytecode::{compile_program, verify_module, BytecodeModule, Instruction, Opcode};
use js_runtime::ValueData;

/// Compile a script and verify it; panic with context on failure.
fn compile(src: &str) -> BytecodeModule {
    let prog = js_parser::parse(src).expect("parse");
    let module = compile_program(&prog).expect("compile");
    verify_module(&module).expect("bytecode must verify");
    module
}

/// Flatten the instruction stream of the module entry function (id 0).
fn main_ops(module: &BytecodeModule) -> Vec<Opcode> {
    module.main.code.iter().map(|i| i.op).collect()
}

/// True when the main function contains at least one `op`.
fn main_has(module: &BytecodeModule, op: Opcode) -> bool {
    module.main.code.iter().any(|i| i.op == op)
}

/// True when *any* function (main or nested) contains `op`. Destructuring in
/// function parameters, generators and class methods lives in nested
/// functions, so the multi-function scan is the right default for context
/// matrix tests.
fn any_has(module: &BytecodeModule, op: Opcode) -> bool {
    if module.main.code.iter().any(|i| i.op == op) {
        return true;
    }
    module
        .functions
        .iter()
        .any(|f| f.code.iter().any(|i| i.op == op))
}

/// Count occurrences of `op` across every function in the module.
fn count_op(module: &BytecodeModule, op: Opcode) -> usize {
    let mut n = 0;
    n += module.main.code.iter().filter(|i| i.op == op).count();
    for f in &module.functions {
        n += f.code.iter().filter(|i| i.op == op).count();
    }
    n
}

/// Find the first program instruction matching `pred` and return its index.
#[allow(dead_code)]
fn find_first(module: &BytecodeModule, pred: impl Fn(&Instruction) -> bool) -> Option<usize> {
    module.main.code.iter().position(|i| pred(i))
}

// ===========================================================================
// Task 1 + 7: array pattern uses the iterator protocol, never GetProp index.
// ===========================================================================

/// `[a, b] = arr` must obtain an iterator and step it twice. The legacy
/// lowering indexed `arr[0]` / `arr[1]` via `GetProp`; this test pins that the
/// shortcut is gone for assignment destructuring too.
#[test]
fn array_assignment_pattern_uses_iterator_protocol() {
    let module = compile("var a, b; [a, b] = [1, 2];");
    assert!(main_has(&module, Opcode::GetIterator));
    assert!(main_has(&module, Opcode::IterStep));
    assert!(main_has(&module, Opcode::IterValue));
    assert!(main_has(&module, Opcode::IterClose));
}

/// `var [a, b] = arr` (binding form) must also drive the iterator protocol.
/// This is the regression that originally shipped: binding used `GetProp`
/// integer indices while assignment used iterators. Both paths now share one
/// walker, so both must step the iterator.
#[test]
fn array_binding_pattern_uses_iterator_protocol() {
    let module = compile("var [a, b] = [1, 2];");
    assert!(main_has(&module, Opcode::GetIterator));
    assert!(main_has(&module, Opcode::IterStep));
    assert!(main_has(&module, Opcode::IterValue));
    // The old shortcut would have produced GetProp with an integer constant
    // key. We do still emit GetProp elsewhere (default value reads, etc.) so
    // we cannot assert zero GetProp; we assert the iterator opcodes are
    // present instead.
}

/// `[a, b] = arr` must NOT index with `GetProp` using an integer constant
/// operand immediately after a `LdaLocal <destr-arr>`. The legacy lowering
/// emitted exactly that sequence; assert it is gone by checking that no
/// `LdaConst(int)` is immediately followed by `GetProp` within the function.
#[test]
fn no_integer_index_shortcut_in_array_pattern() {
    let module = compile("var a, b; [a, b] = [1, 2];");
    // Pre-collect the integer constant indices so we don't fight borrowck
    // while iterating functions.
    let int_consts: Vec<u16> = (0..module.constants.len() as u16)
        .filter(|&i| matches!(module.constants.get(i).data(), ValueData::Integer(_)))
        .collect();
    let check_fn = |f: &js_bytecode::BytecodeFunction| {
        for w in f.code.windows(2) {
            // The legacy bug was: LdaConst <int index>; GetProp. The new
            // lowering never pairs these for an array element.
            let is_int_const =
                matches!(w[0].op, Opcode::LdaConst) && int_consts.contains(&w[0].operand);
            let bad = is_int_const && w[1].op == Opcode::GetProp;
            assert!(
                !bad,
                "array pattern still lowers via integer GetProp index; \
                 must use IterStep/IterValue"
            );
        }
    };
    check_fn(&module.main);
    for f in &module.functions {
        check_fn(f);
    }
}

// ===========================================================================
// Task 3: array rest uses IterCollect (real iterator-to-list).
// ===========================================================================

/// `[...rest] = g()` must emit `IterCollect`, not a placeholder `NewArray 0`.
/// The old `bind_array_rest` produced an empty array; this asserts the real
/// collector is wired. The RHS is a generator call (not an array literal) so
/// the only NewArray that could appear here would be the rest placeholder.
#[test]
fn array_rest_uses_iter_collect_not_placeholder() {
    let module = compile("function* g() { yield 1; } var rest; [...rest] = g();");
    assert!(
        any_has(&module, Opcode::IterCollect),
        "array rest must lower to IterCollect"
    );
    // The rest lowering must not leave a `NewArray 0` placeholder. We scan the
    // function that contains the IterCollect (the rest lowering site).
    let rest_fn = module
        .functions
        .iter()
        .chain(std::iter::once(&module.main))
        .find(|f| f.code.iter().any(|i| i.op == Opcode::IterCollect))
        .expect("a function contains IterCollect");
    assert!(
        !rest_fn.code.iter().any(|i| i.op == Opcode::NewArray),
        "array rest must not leave a placeholder NewArray"
    );
}

/// Binding form `var [...rest] = g()` also uses IterCollect.
#[test]
fn array_rest_binding_uses_iter_collect() {
    let module = compile("function* g() { yield 1; } var [...rest] = g();");
    assert!(any_has(&module, Opcode::IterCollect));
    let rest_fn = module
        .functions
        .iter()
        .chain(std::iter::once(&module.main))
        .find(|f| f.code.iter().any(|i| i.op == Opcode::IterCollect))
        .expect("a function contains IterCollect");
    assert!(!rest_fn.code.iter().any(|i| i.op == Opcode::NewArray));
}

// ===========================================================================
// Task 4: a close scope covers normal AND abrupt paths.
// ===========================================================================

/// `[a, b] = arr` emits an `IterClose` for the normal-exit path, and registers
/// a *finally* handler (not a plain catch) so that an abrupt throw during binding
/// closes the iterator with the pending throw visible — `IterClose` then
/// suppresses any error from `return()` and `FinallyEnd` re-raises the original,
/// matching IteratorClose completion precedence.
#[test]
fn array_pattern_has_close_scope_with_finally_handler() {
    let module = compile("var a, b; [a, b] = [1, 2];");
    assert!(
        module.main.handlers.iter().any(|h| h.finally_pc.is_some()),
        "array pattern must register a finally handler for IteratorClose"
    );
    // At least two IterClose sites: normal-completion close + abrupt (finally)
    // close. The exhaustion tail adds another; rest paths add more.
    let closes = count_op(&module, Opcode::IterClose);
    assert!(
        closes >= 2,
        "expected at least 2 IterClose sites (normal + abrupt), got {closes}"
    );
}

/// `for (const x of it) { break; }` must close the iterator on break. The
/// continue target and the break target both land on a sequence that performs
/// `IterClose`. We assert the lowering contains IterClose in the for-of
/// lowering region (the function has no other iterator source).
#[test]
fn for_of_body_close_scope_present() {
    let module = compile("for (const x of [1,2,3]) { if (x === 2) break; }");
    assert!(
        main_has(&module, Opcode::IterStep),
        "for-of must step via IterStep"
    );
    assert!(
        main_has(&module, Opcode::IterValue),
        "for-of must read value via IterValue"
    );
    assert!(
        main_has(&module, Opcode::IterClose),
        "for-of must close the iterator on break/continue/throw"
    );
}

// ===========================================================================
// Task 2: every entry point routes through the shared walker.
// ===========================================================================

/// Function parameters with an array pattern must use the iterator protocol
/// inside the compiled function (the param-destructuring prologue).
#[test]
fn function_param_array_pattern_uses_walker() {
    let module = compile("function f([a, b]) { return a; }");
    assert!(
        any_has(&module, Opcode::GetIterator),
        "function array-param must use GetIterator"
    );
    assert!(any_has(&module, Opcode::IterStep));
}

/// Arrow function parameters with array destructuring.
#[test]
fn arrow_param_array_pattern_uses_walker() {
    let module = compile("var f = ([a, b]) => a;");
    assert!(any_has(&module, Opcode::GetIterator));
    assert!(any_has(&module, Opcode::IterStep));
}

/// Generator function parameters (the destructuring prologue runs at first
/// `.next()`, inside the generator function body).
#[test]
fn generator_param_array_pattern_uses_walker() {
    let module = compile("function* g([a, b]) { yield a; }");
    assert!(any_has(&module, Opcode::GetIterator));
    assert!(any_has(&module, Opcode::IterStep));
}

/// Async-generator function parameters.
#[test]
fn async_generator_param_array_pattern_uses_walker() {
    let module = compile("async function* g([a, b]) { yield a; }");
    assert!(any_has(&module, Opcode::GetIterator));
    assert!(any_has(&module, Opcode::IterStep));
}

/// Object method parameters.
#[test]
fn object_method_param_array_pattern_uses_walker() {
    let module = compile("var o = { m([a, b]) { return a; } };");
    assert!(any_has(&module, Opcode::GetIterator));
    assert!(any_has(&module, Opcode::IterStep));
}

/// Class method parameters.
#[test]
fn class_method_param_array_pattern_uses_walker() {
    let module = compile("class C { m([a, b]) { return a; } }");
    assert!(any_has(&module, Opcode::GetIterator));
    assert!(any_has(&module, Opcode::IterStep));
}

/// Constructor parameters.
#[test]
fn constructor_param_array_pattern_uses_walker() {
    let module = compile("class C { constructor([a, b]) { this.a = a; } }");
    assert!(any_has(&module, Opcode::GetIterator));
    assert!(any_has(&module, Opcode::IterStep));
}

/// Setter parameters with destructuring.
#[test]
fn setter_param_array_pattern_uses_walker() {
    let module = compile("class C { set x([a, b]) { this.a = a; } }");
    assert!(any_has(&module, Opcode::GetIterator));
    assert!(any_has(&module, Opcode::IterStep));
}

/// Catch parameter destructuring.
#[test]
fn catch_param_array_pattern_uses_walker() {
    let module = compile("try { } catch ([a, b]) { a; }");
    assert!(main_has(&module, Opcode::GetIterator));
    assert!(main_has(&module, Opcode::IterStep));
}

/// Classic `for` initializer with destructuring.
#[test]
fn for_init_array_pattern_uses_walker() {
    let module = compile("for (var [a, b] = [1, 2];;) { break; }");
    assert!(main_has(&module, Opcode::GetIterator));
    assert!(main_has(&module, Opcode::IterStep));
}

/// for-of head with destructuring.
#[test]
fn for_of_head_array_pattern_uses_walker() {
    let module = compile("for (var [a, b] of [[1,2],[3,4]]) { a; }");
    assert!(main_has(&module, Opcode::GetIterator));
    assert!(main_has(&module, Opcode::IterStep));
}

// ===========================================================================
// Task 7 + object-rest: CopyDataProperties 3-input contract.
// ===========================================================================

/// Object rest `{ a, ...rest } = src` must:
///   - build an excluded Array containing the key `"a"`,
///   - call CopyDataProperties with [target, source, excluded].
/// We assert CopyDataProperties is present and preceded by an ArrayPush that
/// records the key.
#[test]
fn object_rest_uses_copy_data_properties_with_excluded_list() {
    let module = compile("var rest; ({ a, ...rest } = { a: 1, b: 2, c: 3 });");
    assert!(
        main_has(&module, Opcode::CopyDataProperties),
        "object rest must lower through CopyDataProperties"
    );
    // The excluded list is built with ArrayPush (one per previously-selected
    // key). At least one ArrayPush for key "a".
    assert!(
        main_has(&module, Opcode::ArrayPush),
        "object rest must build an excluded-key list via ArrayPush"
    );
    assert!(
        main_has(&module, Opcode::NewObject),
        "object rest target is a fresh ordinary object"
    );
}

/// Object spread `{ ...src }` must use the SAME CopyDataProperties opcode with
/// an empty exclusion array (NewArray 0).
#[test]
fn object_spread_uses_copy_data_properties_with_empty_excluded() {
    let module = compile("var o = { ...{ a: 1, b: 2 } };");
    assert!(main_has(&module, Opcode::CopyDataProperties));
    // The empty exclusion list is a NewArray 0 immediately before the opcode.
    let ops = main_ops(&module);
    let idx = ops
        .iter()
        .position(|&o| o == Opcode::CopyDataProperties)
        .expect("CopyDataProperties present");
    assert!(
        idx >= 1 && ops[idx - 1] == Opcode::NewArray,
        "object spread must push an empty exclusion array before CopyDataProperties"
    );
}

/// Computed object keys are evaluated once and excluded from rest. We use a
/// binding form (the parser accepts computed keys in declarations) and assert
/// the computed-key expression is compiled exactly once per property by
/// counting `Call` opcodes for the uniquely-named helper.
#[test]
fn computed_object_key_evaluated_once_and_excluded() {
    let module = compile(
        "function k() { return 'x'; }\n\
         var { [k()]: a, ...rest } = { x: 1, y: 2 };",
    );
    // Exactly one Call (for k()) in the main function — the key is evaluated
    // once and reused for both the property read and the exclusion list.
    let calls = module
        .main
        .code
        .iter()
        .filter(|i| i.op == Opcode::Call)
        .count();
    assert_eq!(
        calls, 1,
        "computed object key must be evaluated exactly once, found {calls} Call opcodes"
    );
    // CopyDataProperties (for the rest) must be present, and the excluded list
    // is built via ArrayPush — at least one for key "x".
    assert!(main_has(&module, Opcode::CopyDataProperties));
    assert!(main_has(&module, Opcode::ArrayPush));
}

// ===========================================================================
// Task 8: sloppy duplicate parameter slot behavior preserved.
// ===========================================================================

/// The verifier invariant `param_count <= slot_count` must hold for every
/// compiled function, including those with destructuring parameters.
/// (Duplicate sloppy params with a destructuring param is a parser early
/// error — non-simple parameter lists disallow duplicates — so it is excluded
/// here; the duplicate-only case is covered by params.rs.)
#[test]
fn destructuring_params_satisfy_param_count_invariant() {
    let module = compile(
        "function f([a, b], c) { return a + c; }\n\
         function g({ x, y }, [p, q]) { return x + p; }\n\
         function h([a], { b }) { return a; }\n\
         var arrow = ([a, b]) => a;\n\
         class C { constructor([a], { b }) { this.a = a; } }",
    );
    for (i, f) in module.functions.iter().enumerate() {
        assert!(
            f.param_count <= f.locals.slot_count(),
            "function {}: param_count {} > slot_count {}",
            i + 1,
            f.param_count,
            f.locals.slot_count(),
        );
    }
    verify_module(&module).expect("verify");
}

// ===========================================================================
// Task 5: evaluation order — default initializer receives inferred name.
// ===========================================================================

/// `[a = function() {}] = []` must apply NamedEvaluation so the anonymous
/// function gets the name `a`. compile_named_evaluation routes anonymous
/// function defaults through compile_function_value with the inferred name,
/// which embeds the name statically; we assert the compiled function table
/// contains a function named "a".
#[test]
fn anonymous_default_initializer_uses_named_evaluation() {
    let module = compile("var a; [a = function() {}] = [];");
    let has_named_a = module.functions.iter().any(|f| f.name == "a");
    assert!(
        has_named_a,
        "anonymous default initializer must receive the inferred name 'a' \
         via NamedEvaluation; functions: {:?}",
        module.functions.iter().map(|f| &f.name).collect::<Vec<_>>()
    );
}

/// Object-pattern anonymous default initializer also receives the inferred
/// name from its key (`x` for `{ x: a = () => 0 }`).
#[test]
fn object_anonymous_default_uses_named_evaluation() {
    let module = compile("var a; ({ x: a = () => 0 } = {});");
    let has_named_x = module.functions.iter().any(|f| f.name == "x");
    assert!(
        has_named_x,
        "object-pattern anonymous default must receive the inferred name 'x' \
         via NamedEvaluation; functions: {:?}",
        module.functions.iter().map(|f| &f.name).collect::<Vec<_>>()
    );
}

// ===========================================================================
// Task 3: elision steps the iterator but does not read value.
// ===========================================================================

/// `[a, , b] = arr` performs an IterStep for the hole but does NOT emit an
/// IterValue for it. We verify the sequence contains IterStep (for the hole)
/// and that the number of IterValue opcodes is strictly less than the number
/// of IterStep opcodes (one step has no value read).
#[test]
fn elision_steps_without_reading_value() {
    let module = compile("var a, b; [a, , b] = [1, 2, 3];");
    let steps = module
        .main
        .code
        .iter()
        .filter(|i| i.op == Opcode::IterStep)
        .count();
    let values = module
        .main
        .code
        .iter()
        .filter(|i| i.op == Opcode::IterValue)
        .count();
    // Three IterStep (a, hole, b); two IterValue (a, b). The hole steps but
    // never reads value.
    assert!(steps >= 3, "elision must still IterStep; got {steps}");
    assert!(
        values < steps,
        "elision must not emit IterValue; values={values} steps={steps}"
    );
}

// ===========================================================================
// IterValue new contract: [iterRecord, result] -> [value].
// ===========================================================================

/// Every `IterValue` must be preceded by two `LdaLocal` instructions loading
/// the iterator record (below) and the step result (above). The frozen opcode
/// contract is `[iterRecord, result] -> [value]` so the handler can mark
/// `[[Done]]` on a value-getter abrupt. The two locals must be distinct
/// (iterator vs. step result); assert that for every IterValue site across
/// every function in the module.
#[test]
fn iter_value_emits_iter_record_below_result() {
    let module = compile(
        "var a, b; [a, b] = [1, 2];\n\
         for (const x of [3, 4]) { a; }\n\
         function f([p, q]) { return p; }\n\
         function g(...args) { return f(args); }",
    );
    let check_fn = |f: &js_bytecode::BytecodeFunction| {
        for w in f.code.windows(3) {
            if w[2].op == Opcode::IterValue {
                assert_eq!(
                    w[0].op,
                    Opcode::LdaLocal,
                    "IterValue must be preceded by LdaLocal <iterRecord> (below)"
                );
                assert_eq!(
                    w[1].op,
                    Opcode::LdaLocal,
                    "IterValue must be preceded by LdaLocal <result> (above)"
                );
                assert_ne!(
                    w[0].operand, w[1].operand,
                    "IterValue's iterRecord and result locals must be distinct slots"
                );
            }
        }
    };
    check_fn(&module.main);
    for f in &module.functions {
        check_fn(f);
    }
}

/// The legacy lowering emitted only `LdaLocal step; IterValue`. Pin that no
/// `IterValue` is preceded by exactly one `LdaLocal` (the old shape) — there
/// must always be two consecutive `LdaLocal` immediately before it.
#[test]
fn no_legacy_single_ldalocal_before_iter_value() {
    let module = compile("var a; [a] = [1];");
    let check_fn = |f: &js_bytecode::BytecodeFunction| {
        for (i, ins) in f.code.iter().enumerate() {
            if ins.op == Opcode::IterValue {
                let prev1 = i.checked_sub(1).map(|j| f.code[j].op);
                let prev2 = i.checked_sub(2).map(|j| f.code[j].op);
                let legacy = prev1 == Some(Opcode::LdaLocal) && prev2 != Some(Opcode::LdaLocal);
                assert!(
                    !legacy,
                    "IterValue at index {i} uses the legacy single-LdaLocal shape; \
                     must use [LdaLocal iter, LdaLocal step, IterValue]"
                );
            }
        }
    };
    check_fn(&module.main);
    for f in &module.functions {
        check_fn(f);
    }
}

// ===========================================================================
// Task 4: empty array pattern still closes a non-exhausted iterator.
// ===========================================================================

/// `[] = arr` binds nothing but must still close the iterator on the normal
/// path. This is the spec's "empty pattern closes a non-exhausted iterator".
#[test]
fn empty_array_pattern_closes_iterator() {
    let module = compile("[] = [1, 2, 3];");
    assert!(
        main_has(&module, Opcode::GetIterator),
        "empty array pattern must still obtain an iterator"
    );
    assert!(
        main_has(&module, Opcode::IterClose),
        "empty array pattern must close the iterator on normal completion"
    );
    // No IterValue should be emitted (nothing is read).
    assert!(
        !main_has(&module, Opcode::IterValue),
        "empty array pattern must not read any value"
    );
}

// ===========================================================================
// Verifier strictness: the new pattern shapes produce verifiable bytecode.
// ===========================================================================

/// A representative matrix of destructuring shapes must all verify. This is
/// the structural gate that catches unbalanced stacks, unpatched jumps, and
/// out-of-range locals introduced by the walker.
#[test]
fn full_destructuring_matrix_verifies() {
    let snippets = [
        // binding
        "var [a, b] = [1, 2];",
        "var [a, , b] = [1, 2, 3];",
        "var [...rest] = [1, 2, 3];",
        "var [a, ...rest] = [1, 2, 3];",
        "var [[a, b], c] = [[1, 2], 3];",
        "var { a, b } = { a: 1, b: 2 };",
        "var { a: x, b: y } = { a: 1, b: 2 };",
        "var { a, ...rest } = { a: 1, b: 2 };",
        "var { a = 1 } = {};",
        "var [a = 1] = [];",
        // assignment
        "var a, b; [a, b] = [1, 2];",
        "var rest; [...rest] = [1, 2];",
        "var a; [a.b] = [{b: 1}];",
        "var o; ({ a: o.x } = { a: 1 });",
        // defaults with anonymous functions
        "var a; [a = () => 1] = [];",
        "var a; ({ x: a = function() {} } = {});",
        // nested + mixed
        "var a, b, rest; [{ a }, ...rest] = [{a:1}, 2, 3];",
        // for-of
        "for (var [a, b] of [[1,2],[3,4]]) { a; }",
        "for (const { x } of [{x:1},{x:2}]) { x; }",
        // catch
        "try { } catch ({ message }) { message; }",
        // function params across all function kinds
        "function f([a, b], { c }) { return a + c; }",
        "var g = ([a, b]) => a;",
        "function* gen([a]) { yield a; }",
        "async function* agen([a]) { yield a; }",
        "class C { constructor([a]) { this.a = a; } m([b]) { return b; } }",
    ];
    for src in snippets {
        let module = compile(src);
        // Sanity: every snippet compiled & verified. The structural property
        // assertions above pin individual shapes; here we only assert the
        // walker did not produce invalid bytecode for any matrix entry.
        let _ = module;
    }
}

// ===========================================================================
// No placeholder behavior remains (PLAN coordinator grep target).
// ===========================================================================

/// The PLAN coordinator greps for `bind_array_rest` / "copy whole object" /
/// "typed empty result" markers. This test asserts the source no longer
/// contains the removed function names by re-compiling a worst-case snippet
/// and checking that NO NewArray 0 placeholder survives for a rest result.
#[test]
fn no_rest_placeholder_in_compiler_output() {
    // Both binding and assignment rest with a generator source.
    let module = compile(
        "function* g() { yield 1; yield 2; }\n\
         var r1; [...r1] = g();\n\
         var [...r2] = g();",
    );
    // The rest lowering must produce IterCollect, and must not leave a bare
    // NewArray 0 standing in for the collected tail.
    assert!(any_has(&module, Opcode::IterCollect));
    // We DO allow NewArray for the excluded list in object rest, but this
    // snippet has no object rest, so any NewArray here would be a leftover
    // placeholder.
    assert!(
        !any_has(&module, Opcode::NewArray),
        "compiler output must not contain a placeholder NewArray for array rest"
    );
}
