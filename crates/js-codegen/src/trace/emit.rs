//! SSA variables carry locals, temporary values, their tags and the budget
//! across diamonds and back edges. All exits read the header definitions.
//! A failed trip has no effects, even when it follows other committed trips.
use super::{Dense, Plan, State, ARRAY, BOOLEAN, GUARD, INDEX_KEY, NUMBER, WIDEN};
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
    assert!(tag::INTEGER + 1 == tag::NUMBER);
    assert!(!std::mem::needs_drop::<js_runtime::value::Value>());
    assert!(offset_of!(Variant<i32>, 1) == 4 && offset_of!(Variant<f64>, 1) == 8);
};

#[derive(Clone, Copy)]
struct Temp {
    value: Variable,
    kind: Variable,
}

// A fact describes only a definition on the uninterrupted fallthrough
// path. At any other incoming edge use the actual SSA tag and payload.
#[derive(Clone, Copy, Default)]
struct Fact {
    kind: u32,
    integer: Option<Value>,
    predicate: Option<Value>,
}

struct Graph<'a> {
    b: FunctionBuilder<'a>,
    exit: Block,
    ptr: Type,
    next: u32,
    descriptors: Vec<(Value, Value)>,
    facts: Vec<Fact>,
    // (array, integer SSA key, checked address, integer tag). Writes
    // stay staged until the jump. Any control-flow join clears the list.
    elements: Vec<(usize, Value, Value, Value)>,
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
        if self.facts[r as usize].kind != kind {
            let k = self.b.use_var(t.kind);
            let ok = self.b.ins().icmp_imm(IntCC::Equal, k, i64::from(kind));
            self.guard(ok, GUARD);
            self.facts[r as usize].kind = kind;
        }
        self.b.use_var(t.value)
    }
    fn define(&mut self, r: u16, value: Value, kind: u32) {
        let t = self.temps[r as usize];
        let k = self.b.ins().iconst(I32, i64::from(kind));
        self.b.def_var(t.value, value);
        self.b.def_var(t.kind, k);
        self.facts[r as usize] = Fact {
            kind,
            ..Fact::default()
        };
    }
    fn condition(&mut self, r: u16) -> Value {
        let t = self.temps[r as usize];
        let fact = self.facts[r as usize];
        if !matches!(fact.kind, NUMBER | BOOLEAN) {
            let kind = self.b.use_var(t.kind);
            let num = self
                .b
                .ins()
                .icmp_imm(IntCC::UnsignedGreaterThanOrEqual, kind, NUMBER as i64);
            let valid = self
                .b
                .ins()
                .icmp_imm(IntCC::UnsignedLessThanOrEqual, kind, BOOLEAN as i64);
            let ok = self.b.ins().band(num, valid);
            self.guard(ok, GUARD);
        }
        if let Some(cond) = fact.predicate {
            return cond;
        }
        if let Some(n) = fact.integer {
            return self.b.ins().icmp_imm(IntCC::NotEqual, n, 0);
        }
        let x = self.b.use_var(t.value);
        let zero = self.b.ins().f64const(0.);
        self.b.ins().fcmp(FloatCC::OrderedNotEqual, x, zero)
    }
    // For every signed i32, 1.5*2^52 + x is exactly representable,
    // has unit spacing and has the two's-complement payload in its low
    // word. Do not trust the candidate until it round-trips to x. This
    // avoids the multiple exceptional cases of a saturating conversion.
    fn candidate(&mut self, x: Value) -> Value {
        let bias = self.b.ins().f64const(6755399441055744.0);
        let shifted = self.b.ins().fadd(x, bias);
        let bits = self.b.ins().bitcast(I64, MemFlags::new(), shifted);
        self.b.ins().ireduce(I32, bits)
    }
    fn integer(&mut self, x: Value) -> Value {
        let n = self.candidate(x);
        let rounded = self.b.ins().fcvt_from_sint(F64, n);
        let ok = self.b.ins().fcmp(FloatCC::Equal, x, rounded);
        self.guard(ok, GUARD);
        n
    }
    // ToInt32 first truncates towards zero, then keeps the low 32 bits.
    // Stay in the exact range of i64 conversion. A NaN, infinity or an
    // out-of-range value takes the ordinary conversion at the header.
    fn word(&mut self, x: Value) -> Value {
        let abs = self.b.ins().fabs(x);
        let limit = self.b.ins().f64const(9223372036854775808.0);
        let ok = self.b.ins().fcmp(FloatCC::LessThan, abs, limit);
        self.guard(ok, GUARD);
        let n = self.b.ins().fcvt_to_sint_sat(I64, x);
        self.b.ins().ireduce(I32, n)
    }
    fn exact(&mut self, x: Value) -> (Value, Value) {
        let n = self.candidate(x);
        let rounded = self.b.ins().fcvt_from_sint(F64, n);
        let orig = self.b.ins().bitcast(I64, MemFlags::new(), x);
        let bits = self.b.ins().bitcast(I64, MemFlags::new(), rounded);
        (n, self.b.ins().icmp(IntCC::Equal, orig, bits))
    }

    // Never load an inactive variant's payload. Both the selected slice
    // and the actual reaching receiver must match the compiled slot.
    fn element(&mut self, array: usize, base: u16, key: u16, key_kind: u32) -> (Value, Value) {
        self.expect(base, ARRAY + array as u32);
        let index = self.expect(key, key_kind);
        let n = self.facts[key as usize]
            .integer
            .unwrap_or_else(|| self.integer(index));
        if let Some(&(_, _, addr, int)) = self
            .elements
            .iter()
            .find(|&&(a, k, _, _)| a == array && k == n)
        {
            return (addr, int);
        }
        // Sign extension makes negative indices fail the unsigned bounds
        // check even on 64-bit hosts. No second branch is needed.
        let idx = if self.ptr == I32 {
            n
        } else {
            self.b.ins().sextend(self.ptr, n)
        };
        let (data, len) = self.descriptors[array];
        let valid = self.b.ins().icmp(IntCC::UnsignedLessThan, idx, len);
        self.guard(valid, GUARD);
        let bytes = self.b.ins().ishl_imm(idx, 4);
        let addr = self.b.ins().iadd(data, bytes);
        let tag = self.b.ins().load(I8, MemFlags::new(), addr, 0);
        let int = self
            .b
            .ins()
            .icmp_imm(IntCC::Equal, tag, tag::INTEGER as i64);
        let offset = self.b.ins().iadd_imm(tag, -i64::from(tag::INTEGER));
        let ok = self
            .b
            .ins()
            .icmp_imm(IntCC::UnsignedLessThanOrEqual, offset, 1);
        self.guard(ok, GUARD);
        self.elements.push((array, n, addr, int));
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
    fn store(&mut self, addr: Value, x: Value, integer: Option<Value>) {
        if let Some(n) = integer {
            let tag = self.b.ins().iconst(I8, i64::from(tag::INTEGER));
            self.b.ins().store(MemFlags::new(), n, addr, 4);
            self.b.ins().store(MemFlags::new(), tag, addr, 0);
            return;
        }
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

pub(super) fn lower(plan: &Plan, mask: u32, isa: &dyn TargetIsa) -> Function {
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
        descriptors: vec![],
        facts: vec![Fact::default(); plan.temps.len() + plan.refs.len()],
        elements: Vec::new(),
        temps: vec![],
        next: 0,
    };
    // The backing slices are borrowed for the entire kernel invocation.
    // Descriptors never overlap elements and cannot be resized until return.
    for array in 0..plan.arrays {
        let off = (array * size_of::<Dense>()) as i32;
        let data = g.b.ins().load(ptr, MemFlags::new(), arrays, off);
        let len = g.b.ins().load(
            ptr,
            MemFlags::new(),
            arrays,
            off + offset_of!(Dense, len) as i32,
        );
        g.descriptors.push((data, len));
    }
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
    let refs = plan.temps.len() as u16;
    for _ in 0..plan.temps.len() + plan.refs.len() {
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
        .enumerate()
        // A guard discards the partial trip. Only carry values observable
        // after resuming at the header, plus the separate member keys.
        .filter(|(i, _)| plan.restore_slot(*i))
        .map(|(i, t)| (i, g.b.use_var(t.value), g.b.use_var(t.kind)))
        .collect();
    let enough = g.b.ins().icmp_imm(
        IntCC::UnsignedGreaterThanOrEqual,
        saved_left,
        plan.code.len() as i64,
    );
    g.guard(enough, 0);
    let mut joins = vec![false; plan.code.len()];
    for op in &plan.code {
        if matches!(op.ins.op, Jump | JumpIfTrue | JumpIfFalse) {
            if let Some(join) = joins.get_mut(op.ins.a as usize) {
                *join = true;
            }
        }
    }
    let fixed_cost = !plan
        .code
        .iter()
        .enumerate()
        .any(|(pc, op)| match op.ins.op {
            JumpIfTrue | JumpIfFalse => pc != plan.test,
            Jump => op.ins.a != 0,
            _ => false,
        });
    let mut pending = Vec::new();
    for (pc, op) in plan.code.iter().enumerate() {
        if joins[pc] {
            g.facts.fill(Fact::default());
            g.elements.clear();
        }
        if pc > 0 {
            g.b.switch_to_block(blocks[pc]);
        }
        g.b.set_srcloc(SourceLoc::new(pc as u32));
        if !fixed_cost {
            let budget = g.b.use_var(left);
            let after = g.b.ins().iadd_imm(budget, -1);
            g.b.def_var(left, after);
        }
        let i = op.ins;
        let s = op.slot;
        let narrow = mask & (1 << s) != 0;
        match i.op {
            Jump if i.a == 0 => {
                if fixed_cost {
                    let after = g.b.ins().iadd_imm(saved_left, -(plan.code.len() as i64));
                    g.b.def_var(left, after);
                }
                for &(addr, value, integer) in &pending {
                    g.store(addr, value, integer);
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
                let cond = g.condition(i.b);
                if pc == plan.test {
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
                if narrow {
                    g.facts[i.a as usize].integer = Some(v);
                }
            }
            StaLocal => {
                let x = g.expect(i.b, NUMBER);
                let value = if narrow {
                    if let Some(n) = g.facts[i.b as usize].integer {
                        n
                    } else {
                        let (v, ok) = g.exact(x);
                        g.guard(ok, WIDEN);
                        v
                    }
                } else {
                    x
                };
                g.b.def_var(vars[s], value);
            }
            LdaConst => {
                let f = g.b.ins().f64const(op.constant);
                g.define(i.a, f, NUMBER);
                let n = op.constant as i32;
                if f64::from(n).to_bits() == op.constant.to_bits() {
                    g.facts[i.a as usize].integer = Some(g.b.ins().iconst(I32, i64::from(n)));
                }
            }
            PrepareMemberRef => {
                // The immediately following GetMemberRef validates that
                // the base is a dense array and the key an in-range index.
                let index = g.expect(i.b, NUMBER);
                g.define(refs + i.a, index, INDEX_KEY);
                g.facts[(refs + i.a) as usize].integer = g.facts[i.b as usize].integer;
            }
            LdaRefKey => {
                let index = g.expect(refs + i.b, INDEX_KEY);
                g.define(i.a, index, INDEX_KEY);
                g.facts[i.a as usize].integer = g.facts[(refs + i.b) as usize].integer;
            }
            GetProp | GetMemberRef => {
                let (key, kind) = if i.op == GetProp {
                    (i.c, NUMBER)
                } else {
                    (refs + i.c, INDEX_KEY)
                };
                let (addr, int) = g.element(s, i.b, key, kind);
                let f = g.load(addr, int);
                g.define(i.a, f, NUMBER);
            }
            SetProp | SetPropStrict => {
                let kind = if plan.code[pc - 1].ins.op == LdaRefKey {
                    INDEX_KEY
                } else {
                    NUMBER
                };
                let (addr, _) = g.element(s, i.a, i.b, kind);
                pending.push((addr, g.expect(i.c, NUMBER), g.facts[i.c as usize].integer));
            }
            _ => {
                let x = g.expect(i.b, NUMBER);
                let y = if matches!(i.op, Mov | Pos | Neg | Inc | Dec | ToNumeric | BitNot) {
                    g.b.ins().f64const(1.)
                } else {
                    g.expect(i.c, NUMBER)
                };
                let mut kind = NUMBER;
                let x_int = g.facts[i.b as usize].integer;
                let y_int = g.facts.get(i.c as usize).and_then(|f| f.integer);
                let mut integer = None;
                let mut predicate = None;
                let v = match i.op {
                    Mov | Pos | ToNumeric => {
                        integer = x_int;
                        x
                    }
                    Inc | Dec
                        if x_int.is_some()
                            && plan.code.get(pc + 1).is_some_and(|next| {
                                next.ins.op == StaLocal
                                    && next.ins.b == i.a
                                    && mask & (1 << next.slot) != 0
                            }) =>
                    {
                        let n = x_int.unwrap();
                        let limit = if i.op == Inc { i32::MAX } else { i32::MIN };
                        let ok = g.b.ins().icmp_imm(IntCC::NotEqual, n, i64::from(limit));
                        g.guard(ok, WIDEN);
                        let result = g.b.ins().iadd_imm(n, if i.op == Inc { 1 } else { -1 });
                        integer = Some(result);
                        g.b.ins().fcvt_from_sint(F64, result)
                    }
                    Add | Sub
                        if x_int.is_some()
                            && y_int.is_some()
                            && plan.code.get(pc + 1).is_some_and(|next| {
                                next.ins.op == StaLocal
                                    && next.ins.b == i.a
                                    && mask & (1 << next.slot) != 0
                            }) =>
                    {
                        // The following local already requires an exact i32.
                        // Signed add/sub cannot create negative zero here.
                        let (a, b) = (x_int.unwrap(), y_int.unwrap());
                        let (result, overflow) = if i.op == Add {
                            g.b.ins().sadd_overflow(a, b)
                        } else {
                            g.b.ins().ssub_overflow(a, b)
                        };
                        let ok = g.b.ins().icmp_imm(IntCC::Equal, overflow, 0);
                        g.guard(ok, WIDEN);
                        integer = Some(result);
                        g.b.ins().fcvt_from_sint(F64, result)
                    }
                    Neg => g.b.ins().fneg(x),
                    Add | Inc => g.b.ins().fadd(x, y),
                    Sub | Dec => g.b.ins().fsub(x, y),
                    Mul => g.b.ins().fmul(x, y),
                    Div => g.b.ins().fdiv(x, y),
                    BitAnd | BitOr | BitXor | BitNot | Shl | Shr | Ushr => {
                        let a = x_int.unwrap_or_else(|| g.word(x));
                        let b = if i.op == BitNot {
                            a
                        } else {
                            y_int.unwrap_or_else(|| g.word(y))
                        };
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
                            integer = Some(n);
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
                        let cmp = if let (Some(a), Some(b)) = (x_int, y_int) {
                            let op = match i.op {
                                Lt => IntCC::SignedLessThan,
                                Le => IntCC::SignedLessThanOrEqual,
                                Gt => IntCC::SignedGreaterThan,
                                Ge => IntCC::SignedGreaterThanOrEqual,
                                Eq | StrictEq => IntCC::Equal,
                                _ => unreachable!(),
                            };
                            g.b.ins().icmp(op, a, b)
                        } else {
                            g.b.ins().fcmp(cc, x, y)
                        };
                        kind = BOOLEAN;
                        predicate = Some(cmp);
                        let one = g.b.ins().f64const(1.);
                        g.b.ins().select(cmp, one, none)
                    }
                };
                g.define(i.a, v, kind);
                g.facts[i.a as usize].integer = integer;
                g.facts[i.a as usize].predicate = predicate;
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
    for (i, v, k) in saved_regs {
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
