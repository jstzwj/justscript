//! Primitive register access for both native backends. Each load is guarded
//! by its variant tag. Never read enum padding or follow a heap handle.
use super::*;
use cranelift_codegen::ir::types::I8;
use js_runtime::value::{register as tag, Value as JsValue};
use std::mem::{needs_drop, size_of};

// repr(transparent) Value wraps a repr(u8) data-carrying enum. Each variant
// starts with its tag, followed by the naturally aligned payload.
#[repr(C)]
struct Variant<T>(u8, T);

const STRIDE: i32 = size_of::<JsValue>() as i32;
const BOOL: i32 = offset_of!(Variant<bool>, 1) as i32;
const INT: i32 = offset_of!(Variant<i32>, 1) as i32;
const FLOAT: i32 = offset_of!(Variant<f64>, 1) as i32;
const _: () = {
    // The linked ABI fixes these offsets. A primitive store replaces the
    // previous register without running a destructor or a GC write barrier.
    assert!(!needs_drop::<JsValue>());
    assert!(STRIDE == 16 && BOOL == 1 && INT == 4 && FLOAT == 8);
    assert!(tag::UNDEFINED == 0 && tag::NULL == 1);
};

fn offset(reg: u16) -> i32 {
    i32::from(reg) * STRIDE
}

impl Emitter<'_> {
    // Never hoist this across a call. A callback may replace the register file.
    pub(super) fn registers(&mut self) -> Value {
        let ty = self.b.func.dfg.value_type(self.scratch);
        self.b.ins().load(
            ty,
            MemFlags::new(),
            self.scratch,
            offset_of!(Scratch, registers) as i32,
        )
    }

    fn tag(&mut self, base: Value, reg: u16) -> Value {
        self.b.ins().load(I8, MemFlags::new(), base, offset(reg))
    }

    fn store(&mut self, base: Value, dst: u16, kind: u8, value: Option<Value>, next: Block) {
        let pos = offset(dst);
        if let Some(v) = value {
            let field = match kind {
                tag::BOOLEAN => BOOL,
                tag::INTEGER => INT,
                tag::NUMBER => FLOAT,
                _ => unreachable!(),
            };
            self.b.ins().store(MemFlags::new(), v, base, pos + field);
        }
        let kind = self.b.ins().iconst(I8, i64::from(kind));
        self.b.ins().store(MemFlags::new(), kind, base, pos);
        self.b.ins().jump(next, &[]);
    }

    pub(super) fn literal(&mut self, ins: Instruction, next: Block) {
        let base = self.registers();
        let (kind, value) = match ins.op {
            Opcode::LdaNull => (tag::NULL, None),
            Opcode::LdaUndefined => (tag::UNDEFINED, None),
            Opcode::LdaTrue | Opcode::LdaFalse => {
                let bit = self
                    .b
                    .ins()
                    .iconst(I8, i64::from(ins.op == Opcode::LdaTrue));
                (tag::BOOLEAN, Some(bit))
            }
            _ => unreachable!(),
        };
        self.store(base, ins.a, kind, value, next);
    }

    pub(super) fn load_constant(&mut self, dst: u16, n: f64, next: Block) {
        let base = self.registers();
        let i = n as i32;
        if f64::from(i).to_bits() == n.to_bits() {
            let v = self.b.ins().iconst(I32, i64::from(i));
            self.store(base, dst, tag::INTEGER, Some(v), next);
        } else {
            let v = self.b.ins().f64const(Ieee64::with_bits(n.to_bits()));
            self.store(base, dst, tag::NUMBER, Some(v), next);
        }
    }

    pub(super) fn branch(&mut self, ins: Instruction, next: Block) {
        let target = self.block(ins.a as usize);
        let base = self.registers();
        let kind = self.tag(base, ins.b);
        if ins.op == Opcode::JumpIfNullish {
            let nullish =
                self.b
                    .ins()
                    .icmp_imm(IntCC::UnsignedLessThanOrEqual, kind, i64::from(tag::NULL));
            self.b.ins().brif(nullish, target, &[], next, &[]);
            return;
        }
        let (yes, no) = if ins.op == Opcode::JumpIfFalse {
            (next, target)
        } else {
            (target, next)
        };
        let boolean = self.b.create_block();
        let slow = self.b.create_block();
        let is_bool = self
            .b
            .ins()
            .icmp_imm(IntCC::Equal, kind, i64::from(tag::BOOLEAN));
        self.b.ins().brif(is_bool, boolean, &[], slow, &[]);
        self.b.switch_to_block(boolean);
        let bit = self
            .b
            .ins()
            .load(I8, MemFlags::new(), base, offset(ins.b) + BOOL);
        self.b.ins().brif(bit, yes, &[], no, &[]);
        self.b.switch_to_block(slow);
        let zero = self.constant(0);
        let status = self.call(Request::Truthy, ins.b, zero);
        let branch = self.b.create_block();
        self.check(status, branch);
        self.b.switch_to_block(branch);
        let cond = self
            .b
            .ins()
            .load(I32, MemFlags::new(), self.scratch, PREDICATE);
        self.b.ins().brif(cond, yes, &[], no, &[]);
    }

    fn guard_tag(&mut self, kind: Value, wanted: u8, slow: Block) {
        let ok = self.b.create_block();
        let test = self.b.ins().icmp_imm(IntCC::Equal, kind, i64::from(wanted));
        self.b.ins().brif(test, ok, &[], slow, &[]);
        self.b.switch_to_block(ok);
    }

    pub(super) fn read_number(&mut self, base: Value, reg: u16, slow: Block) -> Value {
        let kind = self.tag(base, reg);
        let int = self.b.create_block();
        let other = self.b.create_block();
        let join = self.b.create_block();
        let value = self.b.append_block_param(join, F64);
        let is_int = self
            .b
            .ins()
            .icmp_imm(IntCC::Equal, kind, i64::from(tag::INTEGER));
        self.b.ins().brif(is_int, int, &[], other, &[]);
        self.b.switch_to_block(int);
        let n = self
            .b
            .ins()
            .load(I32, MemFlags::new(), base, offset(reg) + INT);
        let f = self.b.ins().fcvt_from_sint(F64, n);
        self.b.ins().jump(join, &[f]);
        self.b.switch_to_block(other);
        self.guard_tag(kind, tag::NUMBER, slow);
        let f = self
            .b
            .ins()
            .load(F64, MemFlags::new(), base, offset(reg) + FLOAT);
        self.b.ins().jump(join, &[f]);
        self.b.switch_to_block(join);
        value
    }

    pub(super) fn write_number(&mut self, base: Value, dst: u16, value: Value, next: Block) {
        // Replicate Rust's saturating cast and bitwise round trip. In
        // particular -0, infinities and NaNs must keep their floating bits.
        let i = self.b.ins().fcvt_to_sint_sat(I32, value);
        let back = self.b.ins().fcvt_from_sint(F64, i);
        let original = self.b.ins().bitcast(I64, MemFlags::new(), value);
        let rounded = self.b.ins().bitcast(I64, MemFlags::new(), back);
        let exact = self.b.ins().icmp(IntCC::Equal, original, rounded);
        let int = self.b.create_block();
        let float = self.b.create_block();
        self.b.ins().brif(exact, int, &[], float, &[]);
        self.b.switch_to_block(int);
        self.store(base, dst, tag::INTEGER, Some(i), next);
        self.b.switch_to_block(float);
        self.store(base, dst, tag::NUMBER, Some(value), next);
    }

    pub(super) fn copy_number(&mut self, ins: Instruction, next: Block) {
        let base = self.registers();
        let kind = self.tag(base, ins.b);
        let is_int = self
            .b
            .ins()
            .icmp_imm(IntCC::Equal, kind, i64::from(tag::INTEGER));
        let int = self.b.create_block();
        let other = self.b.create_block();
        let slow = self.b.create_block();
        self.b.ins().brif(is_int, int, &[], other, &[]);
        self.b.switch_to_block(int);
        if ins.a == ins.b {
            self.b.ins().jump(next, &[]);
        } else {
            let n = self
                .b
                .ins()
                .load(I32, MemFlags::new(), base, offset(ins.b) + INT);
            self.store(base, ins.a, tag::INTEGER, Some(n), next);
        }
        self.b.switch_to_block(other);
        self.guard_tag(kind, tag::NUMBER, slow);
        if ins.a == ins.b {
            self.b.ins().jump(next, &[]);
        } else {
            let n = self
                .b
                .ins()
                .load(F64, MemFlags::new(), base, offset(ins.b) + FLOAT);
            self.store(base, ins.a, tag::NUMBER, Some(n), next);
        }
        self.b.switch_to_block(slow);
        if ins.op == Opcode::Mov {
            let src = self.constant(ins.b.into());
            let status = self.call(Request::Move, ins.a, src);
            self.check(status, next);
        } else {
            self.execute(Request::NumericSlow, next);
        }
    }

    fn read_i32(&mut self, base: Value, reg: u16, slow: Block) -> Value {
        let kind = self.tag(base, reg);
        self.guard_tag(kind, tag::INTEGER, slow);
        self.b
            .ins()
            .load(I32, MemFlags::new(), base, offset(reg) + INT)
    }

    // On overflow, resume the ordinary native Number path with both
    // operands intact. Multiplication is excluded because it can yield -0.
    pub(super) fn integer_arithmetic(&mut self, ins: Instruction, next: Block) {
        let base = self.registers();
        let widen = self.b.create_block();
        let exact = self.b.create_block();
        let x = self.read_i32(base, ins.b, widen);
        let y = self.read_i32(base, ins.c, widen);
        let (value, overflow) = if ins.op == Opcode::Add {
            self.b.ins().sadd_overflow(x, y)
        } else {
            self.b.ins().ssub_overflow(x, y)
        };
        self.b.ins().brif(overflow, widen, &[], exact, &[]);
        self.b.switch_to_block(exact);
        self.store(base, ins.a, tag::INTEGER, Some(value), next);
        self.b.switch_to_block(widen);
    }

    pub(super) fn bitwise(&mut self, ins: Instruction, next: Block) {
        use Opcode::*;
        let base = self.registers();
        let slow = self.b.create_block();
        let mut read = |reg| self.read_i32(base, reg, slow);
        let x = read(ins.b);
        let result = if ins.op == BitNot {
            self.b.ins().bnot(x)
        } else {
            let y = read(ins.c);
            // CLIF shifts mask the count to the low five bits for i32.
            match ins.op {
                BitAnd => self.b.ins().band(x, y),
                BitOr => self.b.ins().bor(x, y),
                BitXor => self.b.ins().bxor(x, y),
                Shl => self.b.ins().ishl(x, y),
                Shr => self.b.ins().sshr(x, y),
                Ushr => self.b.ins().ushr(x, y),
                _ => unreachable!(),
            }
        };
        if ins.op == Ushr {
            let unsigned = self.b.ins().fcvt_from_uint(F64, result);
            self.write_number(base, ins.a, unsigned, next);
        } else {
            self.store(base, ins.a, tag::INTEGER, Some(result), next);
        }
        self.b.switch_to_block(slow);
        // The general path also handles fractional and out-of-range Numbers.
        self.execute(Request::Execute, next);
    }

    // A short backward scan covers the two input loads of a binary op.
    // Stop at the first non-literal or alternate predecessor, including a
    // callback. Keep the original loads and budget checks observable.
    fn immediate(&self, module: &BytecodeModule, pc: usize, reg: u16) -> Option<f64> {
        for prev in (pc.saturating_sub(2)..pc).rev() {
            let ins = self.code[prev];
            if self.entry_points[prev + 1] || ins.op != Opcode::LdaConst {
                break;
            }
            let value = number(module.constants.get(ins.b))?;
            if ins.a == reg {
                return Some(value);
            }
        }
        None
    }

    pub(super) fn numeric(
        &mut self,
        module: &BytecodeModule,
        pc: usize,
        ins: Instruction,
        next: Block,
    ) {
        use Opcode::*;
        let base = self.registers();
        let mut slow = None;
        let mut read = |reg| {
            if let Some(v) = self.immediate(module, pc, reg) {
                self.b.ins().f64const(Ieee64::with_bits(v.to_bits()))
            } else {
                let block = *slow.get_or_insert_with(|| self.b.create_block());
                self.read_number(base, reg, block)
            }
        };
        // All operands must be read before a possibly aliasing store.
        let x = read(ins.b);
        let y = if matches!(ins.op, Neg | Inc | Dec) {
            self.b.ins().f64const(1.0)
        } else if ins.b == ins.c {
            x
        } else {
            read(ins.c)
        };
        match ins.op {
            Add | Inc | Sub | Dec | Mul | Div | Neg => {
                let result = self.arithmetic(ins.op, x, y);
                self.write_number(base, ins.a, result, next);
            }
            op => {
                let cc = match op {
                    Eq | StrictEq => FloatCC::Equal,
                    Lt => FloatCC::LessThan,
                    Le => FloatCC::LessThanOrEqual,
                    Gt => FloatCC::GreaterThan,
                    Ge => FloatCC::GreaterThanOrEqual,
                    _ => unreachable!("non-numeric opcode admitted to Number path"),
                };
                let cond = self.b.ins().fcmp(cc, x, y);
                self.store(base, ins.a, tag::BOOLEAN, Some(cond), next);
            }
        };
        if let Some(slow) = slow {
            self.b.switch_to_block(slow);
            self.execute(Request::NumericSlow, next);
        }
    }
}
