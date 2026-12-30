//! Exercise verified CLIF against the actual VM helpers, with no changes to
//! dispatch or engine backend selection. Tests enter an ordinary fresh frame.

use super::*;
use js_codegen::JitCompiler;

#[derive(Debug)]
struct Outcome {
    result: Result<Value, InterpError>,
    scratch: Scratch,
    executed: Vec<Opcode>,
}

fn run_ir(text: &str, index: usize, args: &[Value], budget: u64) -> Outcome {
    run_with_vm(Interpreter::fresh(), text, index, args, budget)
}

fn run_with_vm(
    mut vm: Interpreter,
    text: &str,
    index: usize,
    args: &[Value],
    budget: u64,
) -> Outcome {
    let program = js_parser::parse_script(text).unwrap();
    let module = js_bytecode::compile_program(&program).unwrap();
    let jit = JitCompiler::for_host()
        .compile_function(&module, index)
        .unwrap();
    let entry = jit.entry(index).unwrap();
    vm.steps = 0;
    vm.set_max_steps(budget);
    let func = func_ref(&module, index);
    let mut frame = CallFrame::with_locals(Some(0), index, build_locals(func, args), func.span);
    frame.realm_id = Some(vm.realm_id);
    frame
        .registers
        .resize(func.register_count as usize, Value::undefined());
    vm.push_frame(frame);
    let graph = [&module];
    let mut host = FrameHost::new(&mut vm, &graph);
    let mut scratch = Scratch::default();
    // SAFETY: the function was compiled for this host with the entry ABI and
    // its exact bytecode and frame are live, as is the code-owning module.
    let result = unsafe { host.invoke(entry, &mut scratch) };
    assert_eq!(host.vm.top().pc, scratch.pc as usize + 1);
    assert_eq!(host.vm.steps, budget - scratch.remaining);
    Outcome {
        result,
        scratch,
        executed: host.executed,
    }
}

#[test]
fn native_arithmetic_and_completion() {
    for text in ["40 + 2", "6 * 8 - 12 / 2", "1; 42;", "3 ** 4 % 39 + 39"] {
        let out = run_ir(text, 0, &[], 100);
        assert!(out.result.is_ok(), "{out:?}");
        assert_eq!(to_string(out.result.as_ref().unwrap()), "42", "{text}");
        assert!(!out
            .executed
            .iter()
            .any(|op| matches!(op, Opcode::Add | Opcode::Mul | Opcode::Div | Opcode::Sub)));
    }
}

#[test]
fn number_guard_uses_js_add_only_for_non_numbers() {
    let text = "function add(a,b){return a+b}";
    let out = run_ir(text, 1, &[Value::integer(40), Value::integer(2)], 4);
    assert_eq!(out.scratch.remaining, 0);
    assert_eq!(to_string(out.result.as_ref().unwrap()), "42");
    assert!(!out.executed.contains(&Opcode::Add));
    let out = run_ir(text, 1, &[Value::string("4"), Value::integer(2)], 4);
    assert_eq!(out.scratch.remaining, 0);
    let Ok(ValueData::String(_)) = out.result.as_ref().map(Value::data) else {
        panic!("{out:?}")
    };
    assert_eq!(to_string(out.result.as_ref().unwrap()), "42");
    assert_eq!(
        out.executed.iter().filter(|&&op| op == Opcode::Add).count(),
        1
    );
}

#[test]
fn conditional_paths_and_loop_locals() {
    let text = "function sum(n){if(n<1)return -1;let s=0;for(let i=0;i<n;i++)s+=i;return s}";
    for (arg, expected) in [(0, "-1"), (5, "10")] {
        let out = run_ir(text, 1, &[Value::integer(arg)], 100);
        assert!(out.result.is_ok(), "{out:?}");
        assert_eq!(to_string(out.result.as_ref().unwrap()), expected);
        assert!(!out.executed.contains(&Opcode::Lt));
    }
    for (text, expected) in [
        ("null ?? 42", "42"),
        ("0 ?? 42", "0"),
        ("true || 42", "true"),
        ("(0/0) <= 1", "false"),
        ("1 / -0", "-Infinity"),
    ] {
        let out = run_ir(text, 0, &[], 100);
        assert_eq!(to_string(out.result.as_ref().unwrap()), expected, "{text}");
    }
}

#[test]
fn local_updates_preserve_budget_overflow_and_conversion() {
    for (op, start, expected) in [
        ("++", 41, "42"),
        ("--", 43, "42"),
        ("++", i32::MAX, "2147483648"),
        ("--", i32::MIN, "-2147483649"),
    ] {
        let text = format!("function f(x){{x{op};return x}}");
        let args = [Value::integer(start)];
        let out = run_ir(&text, 1, &args, 64);
        assert_eq!(to_string(out.result.as_ref().unwrap()), expected);
        let used = 64 - out.scratch.remaining;
        for budget in 1..used {
            let out = run_ir(&text, 1, &args, budget);
            assert!(matches!(out.result, Err(InterpError::Internal(_))));
            assert_eq!(u64::from(out.scratch.pc), budget);
        }
    }
    let out = run_ir("function f(x){x++;return x}", 1, &[Value::string("41")], 64);
    assert_eq!(to_string(out.result.as_ref().unwrap()), "42");
    assert_eq!(out.scratch.numeric_slow_paths, 1);
}

#[test]
fn adjacent_loads_keep_individual_budgets_and_tdz_pcs() {
    let args = [Value::integer(40), Value::integer(2)];
    let src = "function f(a,b){return a+b}";
    let out = run_ir(src, 1, &args, 1);
    assert!(matches!(out.result, Err(InterpError::Internal(_))));
    assert_eq!(out.scratch.pc, 1);
    assert_eq!(out.scratch.remaining, 0);
    let out = run_ir(src, 1, &args, 4);
    assert_eq!(to_string(out.result.as_ref().unwrap()), "42");
    assert_eq!(out.scratch.remaining, 0);
    for (expr, pc) in [("x+a", 0), ("a+x", 1)] {
        let text = format!("function f(a){{return {expr};let x}}");
        let out = run_ir(&text, 1, &args, 10);
        assert!(matches!(out.result, Err(InterpError::Throw(_))));
        assert_eq!(out.scratch.pc, pc);
        assert_eq!(out.scratch.remaining, 9 - u64::from(pc));
    }
}

#[test]
fn numeric_conversion_preserves_negative_zero_and_only_coerces_once() {
    let out = run_ir(
        "function f(x){return 1/(+x)}",
        1,
        &[Value::number(-0.0)],
        100,
    );
    assert_eq!(to_string(out.result.as_ref().unwrap()), "-Infinity");
    assert_eq!(out.scratch.numeric_slow_paths, 0);
    let out = run_ir("function f(x){return +x}", 1, &[Value::string("42")], 100);
    assert_eq!(to_string(out.result.as_ref().unwrap()), "42");
    assert_eq!(out.scratch.numeric_slow_paths, 1);
    assert_eq!(
        out.executed.iter().filter(|&&op| op == Opcode::Pos).count(),
        1
    );
}

#[test]
fn inline_locals_skip_dispatch_but_immutable_writes_still_throw() {
    let out = run_ir(
        "function f(x){x=x+2; return x}",
        1,
        &[Value::integer(40)],
        100,
    );
    assert_eq!(to_string(out.result.as_ref().unwrap()), "42");
    assert!(!out
        .executed
        .iter()
        .any(|op| matches!(op, Opcode::LdaLocal | Opcode::StaLocal | Opcode::Mov)));

    let out = run_ir("function f(){const x=1; x=2}", 1, &[], 100);
    assert!(matches!(out.result, Err(InterpError::Throw(_))));
    assert_eq!(out.executed.last(), Some(&Opcode::StaLocal));
}

#[test]
fn vm_exceptions_and_budget_exit_at_the_failing_pc() {
    let out = run_ir("1n + 2", 0, &[], 10);
    assert!(matches!(out.result, Err(InterpError::Throw(_))), "{out:?}");
    assert_eq!(out.scratch.pc, 2);
    assert_eq!(out.executed.last(), Some(&Opcode::Add));

    let out = run_ir("function f(){return x; let x=1}", 1, &[], 10);
    assert!(matches!(out.result, Err(InterpError::Throw(_))), "{out:?}");
    assert_eq!(out.executed.last(), Some(&Opcode::LdaLocal));
    assert_eq!(out.scratch.pc, 0);

    let out = run_ir("function f(){while(true){}}", 1, &[], 20);
    assert!(
        matches!(&out.result, Err(InterpError::Internal(e)) if e.contains("budget")),
        "{out:?}"
    );
    assert_eq!(out.scratch.remaining, 0);
    let out = run_ir("40 + 2", 0, &[], 2);
    assert!(matches!(&out.result, Err(InterpError::Internal(e)) if e.contains("budget")));
    assert_eq!(out.scratch.pc, 2);
    assert!(out.executed.is_empty());
}

#[test]
fn conversion_can_reenter_js_and_resume_without_replaying() {
    let mut vm = Interpreter::fresh();
    let program = js_parser::parse_script("({ n: 0, valueOf() { return ++this.n; } })").unwrap();
    let module = js_bytecode::compile_program(&program).unwrap();
    let object = vm.run_module(Rc::new(module)).unwrap();
    let out = run_with_vm(vm, "function f(x){return (x+x)*2}", 1, &[object], 100);
    // Two conversions of the same object, then back to native multiplication.
    assert_eq!(to_string(out.result.as_ref().unwrap()), "6");
    assert_eq!(
        out.executed.iter().filter(|&&op| op == Opcode::Add).count(),
        1
    );
    assert!(!out.executed.contains(&Opcode::Mul));
    assert!(
        out.scratch.remaining < 94,
        "reentry must also consume steps"
    );
}

#[test]
fn literal_runs_charge_every_pc_before_executing_it() {
    for budget in 1..16 {
        let out = run_ir("[{x:1,y:2},{x:3,y:4}][1].x", 0, &[], budget);
        assert!(
            matches!(&out.result, Err(InterpError::Internal(e)) if e.contains("budget")),
            "{out:?}"
        );
        assert_eq!(out.scratch.remaining, 0);
        assert_eq!(u64::from(out.scratch.pc), budget);
        assert_eq!(out.executed.len() as u64, budget);
    }
}

#[test]
fn exception_continuations_share_the_exact_instruction_budget() {
    let text = "function f(){try{throw 40}catch(e){return e+2}finally{1}}";
    let out = run_ir(text, 1, &[], 100);
    assert_eq!(to_string(out.result.as_ref().unwrap()), "42");
    let rethrow = run_ir("function f(){try{throw 42}finally{1}}", 1, &[], 100);
    assert!(matches!(rethrow.result, Err(InterpError::Throw(ref e)) if to_string(e)=="42"));
    let used = 100 - out.scratch.remaining;
    for opcode in [Opcode::TryBegin, Opcode::Throw, Opcode::FinallyBegin] {
        assert_eq!(out.executed.iter().filter(|&&op| op == opcode).count(), 1);
    }
    assert_eq!(to_string(&run_ir(text, 1, &[], used).result.unwrap()), "42");
    for limit in 1..used {
        let out = run_ir(text, 1, &[], limit);
        assert!(
            matches!(&out.result, Err(InterpError::Internal(e)) if e.contains("budget")),
            "{out:?}"
        );
        assert_eq!(out.scratch.remaining, 0);
    }
}

#[test]
fn native_locals_copy_tagged_values_and_keep_tdz_and_const_guards() {
    let text = "function f(a, b){let temp=a; a=b; b=temp; return b}";
    for input in [
        Value::undefined(),
        Value::null(),
        Value::boolean(true),
        Value::integer(-12),
        Value::number(-0.0),
        Value::string("retained"),
    ] {
        let args = [input.clone(), Value::integer(42)];
        let out = run_ir(text, 1, &args, 100);
        let value = out.result.as_ref().unwrap();
        assert_eq!(to_string(value), to_string(&input));
        if let ValueData::Number(n) = input.data() {
            assert!(matches!(value.data(),ValueData::Number(v) if v.to_bits() == n.to_bits()));
        }
        assert!(!out.executed.iter().any(|op| matches!(
            op,
            Opcode::LdaLocal | Opcode::StaLocal | Opcode::InitLocal | Opcode::Mov
        )));
    }
    for src in [
        "function f(){return n; let n=1}",
        "function f(){n=1; let n}",
        "function f(){const n=1; n=2; return n}",
    ] {
        let out = run_ir(src, 1, &[], 100);
        assert!(
            matches!(out.result, Err(InterpError::Throw(_))),
            "{src} {out:?}"
        );
    }
}
