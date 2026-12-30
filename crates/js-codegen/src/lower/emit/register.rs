//! Register and frame-local access for both native backends. Only interpret
//! payloads after checking their tag. Whole-value copies are opaque.
use super::*;
use cranelift_codegen::ir::types::I8;
use js_runtime::value::{local_abi, register as tag, Value as JsValue};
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

    /// x === false / x === true. Other types fail without coercion.
    /// Only a Boolean has an initialized byte at the Boolean payload offset.
    fn compare_boolean(&mut self, base: Value, reg: u16, expected: bool, dst: u16, next: Block) {
        let kind = self.tag(base, reg);
        let other = self.b.create_block();
        self.guard_tag(kind, tag::BOOLEAN, other);
        let bit = self
            .b
            .ins()
            .load(I8, MemFlags::new(), base, offset(reg) + BOOL);
        let result = self
            .b
            .ins()
            .icmp_imm(IntCC::Equal, bit, i64::from(expected));
        self.store(base, dst, tag::BOOLEAN, Some(result), next);
        self.b.switch_to_block(other);
        let no = self.b.ins().iconst(I8, 0);
        self.store(base, dst, tag::BOOLEAN, Some(no), next);
    }

    pub(super) fn logical_not(&mut self, ins: Instruction, next: Block) {
        let base = self.registers();
        let kind = self.tag(base, ins.b);
        let slow = self.b.create_block();
        self.guard_tag(kind, tag::BOOLEAN, slow);
        let bit = self
            .b
            .ins()
            .load(I8, MemFlags::new(), base, offset(ins.b) + BOOL);
        let result = self.b.ins().bxor_imm(bit, 1);
        self.store(base, ins.a, tag::BOOLEAN, Some(result), next);
        self.b.switch_to_block(slow);
        self.execute(Request::Execute, next);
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

    /// A shallow, non-overlapping copy of a live Value, including any
    /// padding. No tag-dependent field is read, and no helper or safepoint
    /// can run during the copy. See the needs_drop check above.
    fn copy_value(&mut self, dst: Value, src: Value) {
        let align = std::mem::align_of::<JsValue>() as u8;
        self.b.emit_small_memory_copy(
            self.config,
            dst,
            src,
            STRIDE as u64,
            align,
            align,
            true,
            MemFlags::new(),
        );
    }

    pub(super) fn move_value(&mut self, ins: Instruction, next: Block) {
        if ins.a != ins.b {
            let base = self.registers();
            let src = self.b.ins().iadd_imm(base, i64::from(offset(ins.b)));
            let dst = self.b.ins().iadd_imm(base, i64::from(offset(ins.a)));
            self.copy_value(dst, src);
        }
        self.b.ins().jump(next, &[]);
    }

    pub(super) fn local(&mut self, ins: Instruction, next: Block) {
        let (reg, slot, request) = match ins.op {
            Opcode::LdaLocal => (ins.a, ins.b, Request::LoadLocal),
            Opcode::StaLocal => (ins.b, ins.a, Request::StoreLocal),
            Opcode::InitLocal => (ins.b, ins.a, Request::Execute),
            _ => unreachable!(),
        };
        let slow = self.b.create_block();
        let available = self.b.create_block();
        let count = self.b.ins().load(
            I32,
            MemFlags::new(),
            self.scratch,
            offset_of!(Scratch, local_count) as i32,
        );
        let in_range = self
            .b
            .ins()
            .icmp_imm(IntCC::UnsignedGreaterThan, count, i64::from(slot));
        self.b.ins().brif(in_range, available, &[], slow, &[]);
        self.b.switch_to_block(available);
        let base = self.b.ins().load(
            self.config.pointer_type(),
            MemFlags::new(),
            self.scratch,
            offset_of!(Scratch, locals) as i32,
        );
        let addr = self
            .b
            .ins()
            .iadd_imm(base, i64::from(slot) * local_abi::STRIDE as i64);
        // The discriminant is the only field common to shared and inline
        // cells. Promotion can happen at any call, including direct eval.
        let tag = self.b.ins().load(I8, MemFlags::new(), addr, 0);
        self.guard_tag(tag, local_abi::INLINE, slow);
        let live = self
            .b
            .ins()
            .load(I8, MemFlags::new(), addr, local_abi::INITIALIZED as i32);
        self.guard_tag(live, u8::from(ins.op != Opcode::InitLocal), slow);
        if ins.op == Opcode::StaLocal {
            let writable = self
                .b
                .ins()
                .load(I8, MemFlags::new(), addr, local_abi::MUTABLE as i32);
            self.guard_tag(writable, 1, slow);
        }
        let registers = self.registers();
        let register = self.b.ins().iadd_imm(registers, i64::from(offset(reg)));
        let value = self.b.ins().iadd_imm(addr, local_abi::VALUE as i64);
        if ins.op == Opcode::LdaLocal {
            self.copy_value(register, value);
        } else {
            self.copy_value(value, register);
            if ins.op == Opcode::InitLocal {
                let one = self.b.ins().iconst(I8, 1);
                self.b
                    .ins()
                    .store(MemFlags::new(), one, addr, local_abi::INITIALIZED as i32);
            }
        }
        self.b.ins().jump(next, &[]);
        self.b.switch_to_block(slow);
        let source = self.constant(ins.b.into());
        let status = self.call(request, ins.a, source);
        self.check(status, next);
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
        self.execute(Request::NumericSlow, next);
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
        // A literal dominates a comparison only on straight-line paths.
        // Stop at independent branch, resume and exception handler entries.
        if matches!(ins.op, Eq | StrictEq) && pc > 0 && !self.entry_points[pc] {
            let mut prev = self.code[pc - 1];
            // Also cover a literal on the left followed by an independent read.
            if pc > 1
                && !self.entry_points[pc - 1]
                && matches!(prev.op, LdaLocal | LdaUpvalue | LdaThis | LdaConst)
                && prev.a != self.code[pc - 2].a
            {
                prev = self.code[pc - 2];
            }
            let operand = prev.a == ins.b || prev.a == ins.c;
            if operand && ins.op == StrictEq && matches!(prev.op, LdaTrue | LdaFalse) {
                let reg = if prev.a == ins.b { ins.c } else { ins.b };
                self.compare_boolean(base, reg, prev.op == LdaTrue, ins.a, next);
                return;
            }
            if operand && matches!(prev.op, LdaNull | LdaUndefined) {
                let reg = if prev.a == ins.b { ins.c } else { ins.b };
                let kind = self.tag(base, reg);
                let (condition, slow) = if ins.op == Eq {
                    // Annex B [[IsHTMLDDA]] callables can equal null. Consult
                    // the VM for function values without following a GC handle.
                    let slow = self.b.create_block();
                    let plain = self.b.create_block();
                    let callable =
                        self.b
                            .ins()
                            .icmp_imm(IntCC::Equal, kind, i64::from(tag::FUNCTION));
                    self.b.ins().brif(callable, slow, &[], plain, &[]);
                    self.b.switch_to_block(plain);
                    (IntCC::UnsignedLessThanOrEqual, Some(slow))
                } else {
                    (IntCC::Equal, None)
                };
                let literal = if ins.op == Eq || prev.op == LdaNull {
                    tag::NULL
                } else {
                    tag::UNDEFINED
                };
                let result = self.b.ins().icmp_imm(condition, kind, i64::from(literal));
                self.store(base, ins.a, tag::BOOLEAN, Some(result), next);
                if let Some(slow) = slow {
                    self.b.switch_to_block(slow);
                    self.execute(Request::NumericSlow, next);
                }
                return;
            }
        }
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
