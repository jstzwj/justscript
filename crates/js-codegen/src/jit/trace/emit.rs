//! SSA variables carry locals, temporary values, their tags and the budget
//! across diamonds and back edges. All exits read the header definitions.
//! A failed trip has no effects, even when it follows other committed trips.
use super::{Dense, Plan, State, ARRAY, BOOLEAN, GUARD, NUMBER, WIDEN};
use cranelift_codegen::ir::{
    condcodes::{FloatCC, IntCC},
    types::{F64, I32, I64, I8},
    AbiParam, Block, Function, InstBuilder, MemFlags, Signature, SourceLoc, Type, UserFuncName,
    Value,
};
use cranelift_codegen::isa::TargetIsa;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use js_bytecode::Opcode::*;
use js_runtime::value::register as tag;
use std::mem::{offset_of, size_of};

// Same repr(u8) numeric variants as the native register ABI. Check
// payload offsets independently because these loads address dense Values.
#[repr(C)]
struct Variant<T>(u8, T);
const _: () = {
    assert!(size_of::<js_runtime::value::Value>() == 16);
    assert!(!std::mem::needs_drop::<js_runtime::value::Value>());
    assert!(offset_of!(Variant<i32>, 1) == 4 && offset_of!(Variant<f64>, 1) == 8);
};

#[derive(Clone, Copy)]
struct Temp {
    value: Variable,
    kind: Variable,
}
struct Graph<'a> {
    b: FunctionBuilder<'a>,
    exit: Block,
    ptr: Type,
    next: u32,
    arrays: Value,
    temps: Vec<Temp>,
}

impl Graph<'_> {
    fn var(&mut self, init: Value) -> Variable {
        let v = Variable::from_u32(self.next);
        self.next += 1;
        self.b.declare_var(v, self.b.func.dfg.value_type(init));
        self.b.def_var(v, init);
        v
    }
    fn guard(&mut self, ok: Value, reason: u32) {
        let next = self.b.create_block();
        let code = self.b.ins().iconst(I32, i64::from(reason));
        self.b.ins().brif(ok, next, &[], self.exit, &[code]);
        self.b.switch_to_block(next);
    }
    fn expect(&mut self, r: u16, kind: u32) -> Value {
        let t = self.temps[r as usize];
        let k = self.b.use_var(t.kind);
        let ok = self.b.ins().icmp_imm(IntCC::Equal, k, i64::from(kind));
        self.guard(ok, GUARD);
        self.b.use_var(t.value)
    }
    fn define(&mut self, r: u16, value: Value, kind: u32) {
        let t = self.temps[r as usize];
        let k = self.b.ins().iconst(I32, i64::from(kind));
        self.b.def_var(t.value, value);
        self.b.def_var(t.kind, k);
    }
    fn integer(&mut self, x: Value) -> Value {
        let n = self.b.ins().fcvt_to_sint_sat(I32, x);
        let rounded = self.b.ins().fcvt_from_sint(F64, n);
        let ok = self.b.ins().fcmp(FloatCC::Equal, x, rounded);
        self.guard(ok, GUARD);
        n
    }
    fn exact(&mut self, x: Value) -> (Value, Value) {
        let n = self.b.ins().fcvt_to_sint_sat(I32, x);
        let rounded = self.b.ins().fcvt_from_sint(F64, n);
        let orig = self.b.ins().bitcast(I64, MemFlags::new(), x);
        let bits = self.b.ins().bitcast(I64, MemFlags::new(), rounded);
        (n, self.b.ins().icmp(IntCC::Equal, orig, bits))
    }

    // Never load an inactive variant's payload. Both the selected slice
    // and the actual reaching receiver must match the compiled slot.
    fn element(&mut self, array: usize, base: u16, key: u16) -> (Value, Value) {
        self.expect(base, ARRAY + array as u32);
        let index = self.expect(key, NUMBER);
        let n = self.integer(index);
        let idx = if self.ptr == I32 {
            n
        } else {
            self.b.ins().uextend(self.ptr, n)
        };
        let offset = (array * size_of::<Dense>()) as i32;
        let len = self.b.ins().load(
            self.ptr,
            MemFlags::new(),
            self.arrays,
            offset + offset_of!(Dense, len) as i32,
        );
        let valid = self.b.ins().icmp(IntCC::UnsignedLessThan, idx, len);
        self.guard(valid, GUARD);
        let data = self
            .b
            .ins()
            .load(self.ptr, MemFlags::new(), self.arrays, offset);
        let bytes = self.b.ins().ishl_imm(idx, 4);
        let addr = self.b.ins().iadd(data, bytes);
        let tag = self.b.ins().load(I8, MemFlags::new(), addr, 0);
        let int = self
            .b
            .ins()
            .icmp_imm(IntCC::Equal, tag, tag::INTEGER as i64);
        let num = self.b.ins().icmp_imm(IntCC::Equal, tag, tag::NUMBER as i64);
        let ok = self.b.ins().bor(int, num);
        self.guard(ok, GUARD);
        (addr, int)
    }
    fn load(&mut self, addr: Value, int: Value) -> Value {
        let a = self.b.create_block();
        let b = self.b.create_block();
        let join = self.b.create_block();
        let result = self.b.append_block_param(join, F64);
        self.b.ins().brif(int, a, &[], b, &[]);
        self.b.switch_to_block(a);
        let i = self.b.ins().load(I32, MemFlags::new(), addr, 4);
        let f = self.b.ins().fcvt_from_sint(F64, i);
        self.b.ins().jump(join, &[f]);
        self.b.switch_to_block(b);
        let f = self.b.ins().load(F64, MemFlags::new(), addr, 8);
        self.b.ins().jump(join, &[f]);
        self.b.switch_to_block(join);
        result
    }
    fn store(&mut self, addr: Value, x: Value) {
        let (n, int) = self.exact(x);
        let a = self.b.create_block();
        let b = self.b.create_block();
        let join = self.b.create_block();
        self.b.ins().brif(int, a, &[], b, &[]);
        for (block, value, offset, kind) in [(a, n, 4, tag::INTEGER), (b, x, 8, tag::NUMBER)] {
            self.b.switch_to_block(block);
            let tag = self.b.ins().iconst(I8, i64::from(kind));
            self.b.ins().store(MemFlags::new(), value, addr, offset);
            self.b.ins().store(MemFlags::new(), tag, addr, 0);
            self.b.ins().jump(join, &[]);
        }
        self.b.switch_to_block(join);
    }
}

pub(super) fn lower(plan: &Plan, mask: u16, isa: &dyn TargetIsa) -> Function {
    let ptr = isa.pointer_type();
    let mut signature = Signature::new(isa.default_call_conv());
    signature
        .params
        .extend([AbiParam::new(ptr), AbiParam::new(ptr)]);
    signature.returns.push(AbiParam::new(I32));
    let mut ir = Function::with_name_signature(UserFuncName::user(1, 0), signature);
    let mut ctx = FunctionBuilderContext::new();
    let mut b = FunctionBuilder::new(&mut ir, &mut ctx);
    let entry = b.create_block();
    b.append_block_params_for_function_params(entry);
    b.switch_to_block(entry);
    let state = b.block_params(entry)[0];
    let arrays = b.block_params(entry)[1];
    let exit = b.create_block();
    let reason = b.append_block_param(exit, I32);
    let mut g = Graph {
        b,
        ptr,
        exit,
        arrays,
        temps: vec![],
        next: 0,
    };
    let zero = g.b.ins().iconst(I32, 0);
    let none = g.b.ins().f64const(0.);
    let count = g.b.ins().iconst(I64, 0);
    let trips = g.var(count);
    let budget = g.b.ins().load(
        I64,
        MemFlags::new(),
        state,
        offset_of!(State, remaining) as i32,
    );
    let left = g.var(budget);
    let mut vars = vec![];
    for i in 0..plan.bindings.len() {
        let f = g.b.ins().load(
            F64,
            MemFlags::new(),
            state,
            (offset_of!(State, locals) + 8 * i) as i32,
        );
        let v = if mask & (1 << i) != 0 {
            g.b.ins().fcvt_to_sint_sat(I32, f)
        } else {
            f
        };
        vars.push(g.var(v));
    }
    for _ in &plan.temps {
        let value = g.var(none);
        let kind = g.var(zero);
        g.temps.push(Temp { value, kind });
    }
    let blocks: Vec<_> = plan.code.iter().map(|_| g.b.create_block()).collect();
    g.b.ins().jump(blocks[0], &[]);
    g.b.switch_to_block(blocks[0]);
    let saved_left = g.b.use_var(left);
    let saved_trips = g.b.use_var(trips);
    let saved_vars: Vec<_> = vars.iter().map(|&v| g.b.use_var(v)).collect();
    let saved_regs: Vec<_> = g
        .temps
        .iter()
        .map(|t| (g.b.use_var(t.value), g.b.use_var(t.kind)))
        .collect();
    let enough = g.b.ins().icmp_imm(
        IntCC::UnsignedGreaterThanOrEqual,
        saved_left,
        plan.code.len() as i64,
    );
    g.guard(enough, 0);
    let mut pending = None;
    for (pc, op) in plan.code.iter().enumerate() {
        if pc > 0 {
            g.b.switch_to_block(blocks[pc]);
        }
        g.b.set_srcloc(SourceLoc::new(pc as u32));
        let budget = g.b.use_var(left);
        let after = g.b.ins().iadd_imm(budget, -1);
        g.b.def_var(left, after);
        let i = op.ins;
        let s = op.slot;
        let narrow = mask & (1 << s) != 0;
        match i.op {
            Jump if i.a == 0 => {
                if let Some((addr, value)) = pending {
                    g.store(addr, value);
                }
                let n = g.b.ins().iadd_imm(saved_trips, 1);
                g.b.def_var(trips, n);
                g.b.ins().jump(blocks[0], &[]);
                continue;
            }
            Jump => {
                g.b.ins().jump(blocks[i.a as usize], &[]);
                continue;
            }
            JumpIfFalse | JumpIfTrue => {
                let t = g.temps[i.b as usize];
                let kind = g.b.use_var(t.kind);
                let num =
                    g.b.ins()
                        .icmp_imm(IntCC::UnsignedGreaterThanOrEqual, kind, NUMBER as i64);
                let valid =
                    g.b.ins()
                        .icmp_imm(IntCC::UnsignedLessThanOrEqual, kind, BOOLEAN as i64);
                let ok = g.b.ins().band(num, valid);
                g.guard(ok, GUARD);
                let x = g.b.use_var(t.value);
                let cond = g.b.ins().fcmp(FloatCC::OrderedNotEqual, x, none);
                if pc == 3 {
                    g.guard(cond, 0);
                } else {
                    let target = blocks[i.a as usize];
                    let fall = blocks[pc + 1];
                    let (yes, no) = if i.op == JumpIfTrue {
                        (target, fall)
                    } else {
                        (fall, target)
                    };
                    g.b.ins().brif(cond, yes, &[], no, &[]);
                    continue;
                }
            }
            LdaLocal | LdaUpvalue => {
                let v = g.b.use_var(vars[s]);
                let value = if narrow {
                    g.b.ins().fcvt_from_sint(F64, v)
                } else {
                    v
                };
                g.define(
                    i.a,
                    value,
                    plan.bindings[s].array.map_or(NUMBER, |a| ARRAY + a as u32),
                );
            }
            StaLocal => {
                let x = g.expect(i.b, NUMBER);
                let value = if narrow {
                    let (v, ok) = g.exact(x);
                    g.guard(ok, WIDEN);
                    v
                } else {
                    x
                };
                g.b.def_var(vars[s], value);
            }
            LdaConst => {
                let f = g.b.ins().f64const(op.constant);
                g.define(i.a, f, NUMBER);
            }
            GetProp => {
                let (addr, int) = g.element(s, i.b, i.c);
                let f = g.load(addr, int);
                g.define(i.a, f, NUMBER);
            }
            SetProp | SetPropStrict => {
                let (addr, _) = g.element(s, i.a, i.b);
                pending = Some((addr, g.expect(i.c, NUMBER)));
            }
            _ => {
                let x = g.expect(i.b, NUMBER);
                let y = if matches!(i.op, Mov | Pos | Neg | Inc | Dec | ToNumeric | BitNot) {
                    g.b.ins().f64const(1.)
                } else {
                    g.expect(i.c, NUMBER)
                };
                let mut kind = NUMBER;
                let v = match i.op {
                    Mov | Pos | ToNumeric => x,
                    Neg => g.b.ins().fneg(x),
                    Add | Inc => g.b.ins().fadd(x, y),
                    Sub | Dec => g.b.ins().fsub(x, y),
                    Mul => g.b.ins().fmul(x, y),
                    Div => g.b.ins().fdiv(x, y),
                    BitAnd | BitOr | BitXor | BitNot | Shl | Shr | Ushr => {
                        let a = g.integer(x);
                        let b = g.integer(y);
                        let n = match i.op {
                            BitAnd => g.b.ins().band(a, b),
                            BitOr => g.b.ins().bor(a, b),
                            BitXor => g.b.ins().bxor(a, b),
                            BitNot => g.b.ins().bnot(a),
                            Shl => g.b.ins().ishl(a, b),
                            Shr => g.b.ins().sshr(a, b),
                            _ => g.b.ins().ushr(a, b),
                        };
                        if i.op == Ushr {
                            g.b.ins().fcvt_from_uint(F64, n)
                        } else {
                            g.b.ins().fcvt_from_sint(F64, n)
                        }
                    }
                    _ => {
                        let cc = match i.op {
                            Lt => FloatCC::LessThan,
                            Le => FloatCC::LessThanOrEqual,
                            Gt => FloatCC::GreaterThan,
                            Ge => FloatCC::GreaterThanOrEqual,
                            Eq | StrictEq => FloatCC::Equal,
                            _ => unreachable!(),
                        };
                        let cmp = g.b.ins().fcmp(cc, x, y);
                        kind = BOOLEAN;
                        let one = g.b.ins().f64const(1.);
                        g.b.ins().select(cmp, one, none)
                    }
                };
                g.define(i.a, v, kind);
            }
        }
        g.b.ins().jump(blocks[pc + 1], &[]);
    }
    g.b.switch_to_block(exit);
    g.b.ins().store(
        MemFlags::new(),
        saved_left,
        state,
        offset_of!(State, remaining) as i32,
    );
    g.b.ins().store(
        MemFlags::new(),
        saved_trips,
        state,
        offset_of!(State, trips) as i32,
    );
    for (i, v) in saved_vars.into_iter().enumerate() {
        if plan.bindings[i].written {
            let f = if mask & (1 << i) != 0 {
                g.b.ins().fcvt_from_sint(F64, v)
            } else {
                v
            };
            g.b.ins().store(
                MemFlags::new(),
                f,
                state,
                (offset_of!(State, locals) + 8 * i) as i32,
            );
        }
    }
    for (i, (v, k)) in saved_regs.into_iter().enumerate() {
        g.b.ins().store(
            MemFlags::new(),
            v,
            state,
            (offset_of!(State, values) + 8 * i) as i32,
        );
        g.b.ins().store(
            MemFlags::new(),
            k,
            state,
            (offset_of!(State, kinds) + 4 * i) as i32,
        );
    }
    g.b.ins().return_(&[reason]);
    g.b.seal_all_blocks();
    g.b.finalize();
    ir
}
