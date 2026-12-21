//! Exercise the register ABI without the interpreter. Each returning helper
//! requests a fresh register slice, so reads also count callback round trips.
#![cfg(feature = "jit")]

use js_bytecode::{compile_program, BytecodeModule, Instruction as I, Opcode::*};
use js_codegen::abi::{invoke, Host, Scratch, Status};
use js_codegen::JitCompiler;
use js_runtime::value::{Value, ValueData};

#[derive(Default)]
struct Frame {
    slots: Vec<Value>,
    reads: usize,
    replacement: Option<Vec<Value>>,
}

impl Host for Frame {
    fn registers(&mut self) -> &mut [Value] {
        self.reads += 1;
        &mut self.slots
    }

    fn execute(&mut self, pc: u32, _: &mut u64) -> Status {
        match self.replacement.take() {
            Some(slots) if pc == 0 => {
                self.slots = slots;
                Status::Ok
            }
            _ => Status::Fault,
        }
    }
}

fn module() -> BytecodeModule {
    let mut m = compile_program(&js_parser::parse_script("0").unwrap()).unwrap();
    m.main.register_count = 3;
    m
}

fn run(mut m: BytecodeModule, code: Vec<I>, frame: &mut Frame, budget: u64) -> (Status, Scratch) {
    m.main.source_map = vec![m.main.span; code.len()];
    m.main.code = code;
    let body = JitCompiler::for_host().compile(&m).unwrap();
    let mut s = Scratch::default();
    s.remaining = budget;
    // SAFETY: live verified entry and initialized register slice. The entry
    // checks its length before dereferencing it, even for a rejected frame.
    let status = unsafe { invoke(body.entry(0).unwrap(), frame, &mut s) };
    (status, s)
}

fn frame() -> Frame {
    Frame {
        slots: vec![Value::undefined(); 3],
        ..Frame::default()
    }
}

#[test]
fn mixed_numbers_aliases_and_branches_need_no_callbacks() {
    let mut m = module();
    let x = m.constants.intern_num(42.5);
    let y = m.constants.intern_num(0.5);
    let n = m.constants.intern_int(42);
    let code = vec![
        I::ab(LdaConst, 0, x),
        I::ab(LdaConst, 1, y),
        I::abc(Sub, 1, 0, 1), // destination aliases the right operand
        I::ab(Mov, 2, 1),
        I::ab(Pos, 2, 2),
        I::abc(Lt, 0, 2, 0),
        I::ab(JumpIfTrue, 8, 0),
        I::a(LdaNull, 1),
        I::ab(LdaConst, 0, n),
        I::abc(BitAnd, 1, 1, 0),
        I::a(Return, 1),
    ];
    let mut f = frame();
    let (status, s) = run(m, code, &mut f, 10);
    assert_eq!(status, Status::Ok);
    assert_eq!((s.pc, s.result, s.remaining), (10, 1, 0));
    assert_eq!(f.reads, 1, "only the initial slice");
    assert!(matches!(f.slots[1].data(), ValueData::Integer(42)));
}

#[test]
fn callback_can_replace_registers_and_resumed_code_uses_the_new_slice() {
    for len in [2, 3] {
        let mut m = module();
        let key = m.constants.intern_str("callback");
        let two = m.constants.intern_int(2);
        let mut f = frame();
        f.replacement = Some(vec![Value::number(40.25); len]);
        let code = vec![
            I::ab(LdaConst, 0, key),
            I::ab(LdaConst, 1, two),
            I::abc(Add, 2, 0, 1),
            I::a(Return, 2),
        ];
        let (status, s) = run(m, code, &mut f, 4);
        assert_eq!(f.reads, 2);
        if len == 3 {
            assert_eq!(status, Status::Ok);
            assert!(matches!(f.slots[2].data(), ValueData::Number(42.25)));
        } else {
            assert_eq!(status, Status::Fault);
            assert_eq!((s.pc, s.remaining), (0, 3));
        }
    }
}

#[test]
fn short_register_file_fails_before_the_first_write() {
    let mut f = frame();
    f.slots.clear();
    let code = vec![I::a(LdaTrue, 2), I::a(Return, 2)];
    let (status, s) = run(module(), code, &mut f, 2);
    assert_eq!(status, Status::Fault);
    assert_eq!(s.remaining, 2);
}

#[test]
fn budget_exit_exposes_the_last_completed_primitive_write() {
    let mut m = module();
    let n = m.constants.intern_num(-0.0);
    let code = vec![
        I::ab(LdaConst, 1, n),
        I::ab(Pos, 2, 1),
        I::ab(Neg, 2, 2),
        I::a(Return, 2),
    ];
    let mut f = frame();
    let (status, s) = run(m, code, &mut f, 2);
    assert_eq!((status, s.pc, s.remaining), (Status::Budget, 2, 0));
    assert!(
        matches!(f.slots[2].data(), ValueData::Number(n) if n.to_bits() == (-0.0f64).to_bits())
    );
    assert_eq!(f.reads, 1);
}

#[test]
fn constant_forwarding_stops_at_incoming_edges() {
    for skip in [true, false] {
        let mut m = module();
        let forty = m.constants.intern_int(40);
        let two = m.constants.intern_int(2);
        let other = m.constants.intern_int(99);
        let mut code = vec![I::ab(LdaConst, 0, forty)];
        if skip {
            code.push(I::ab(LdaConst, 1, two));
        }
        let target = code.len() as u16 + 2;
        code.push(I::a(Jump, target));
        code.push(I::ab(LdaConst, 0, other));
        if !skip {
            code.push(I::ab(LdaConst, 1, two));
        }
        code.extend([I::abc(Add, 0, 0, 1), I::a(Return, 0)]);
        let mut f = frame();
        let (status, s) = run(m, code, &mut f, 5);
        assert_eq!((status, s.remaining), (Status::Ok, 0));
        assert!(matches!(f.slots[0].data(), ValueData::Integer(42)));
    }
}
