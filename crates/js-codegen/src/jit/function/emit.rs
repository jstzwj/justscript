//! Lower forward CFGs and embedded callees into a single native function.
//! Immutable value slots make a speculative exit independent of the path.
//! An unsuccessful exit returns zero, leaving the ordinary entry intact.
use super::{Body, FIRST};
use cranelift_codegen::ir::{
    condcodes::{FloatCC, IntCC},
    types::{F64, I32, I64, I8},
    AbiParam, Block, Function, InstBuilder, MemFlags, SigRef, Signature, SourceLoc, Type,
    UserFuncName, Value,
};
use cranelift_codegen::isa::TargetIsa;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use js_bytecode::{local::BindingKind, Opcode::*};
use js_runtime::value::register as tag;

// Same repr(u8) primitive ABI as ordinary register lowering.
#[repr(C)]
struct Variant<T>(u8, T);
const _: () = {
    assert!(std::mem::size_of::<js_runtime::value::Value>() == 16);
    assert!(!std::mem::needs_drop::<js_runtime::value::Value>());
    assert!(
        std::mem::offset_of!(Variant<i32>, 1) == 4 && std::mem::offset_of!(Variant<f64>, 1) == 8
    );
};

struct Graph<'a> {
    b: FunctionBuilder<'a>,
    next: u32,
    cost: Variable,
    miss: Block,
    ptr: Type,
    bank: Value,
    host: Value,
    helper: Value,
    sig: SigRef,
    zero: Value,
}

impl Graph<'_> {
    fn constant(&mut self, v: usize) -> Value {
        self.b.ins().iconst(I32, v as i64)
    }
    fn var(&mut self, init: Value) -> Variable {
        let var = Variable::from_u32(self.next);
        self.next += 1;
        self.b.declare_var(var, I32);
        self.b.def_var(var, init);
        var
    }
    fn guard(&mut self, test: Value) {
        let ok = self.b.create_block();
        self.b.ins().brif(test, ok, &[], self.miss, &[]);
        self.b.switch_to_block(ok);
    }
    fn call(&mut self, id: usize, x: Value, y: Value, z: Value) -> Value {
        let id = self.constant(id);
        let c =
            self.b
                .ins()
                .call_indirect(self.sig, self.helper, &[self.host, self.bank, id, x, y, z]);
        self.b.inst_results(c)[0]
    }
    fn number(&mut self, index: Value) -> Value {
        let word = if self.ptr == I32 {
            index
        } else {
            self.b.ins().uextend(self.ptr, index)
        };
        let off = self.b.ins().ishl_imm(word, 4);
        let addr = self.b.ins().iadd(self.bank, off);
        let kind = self.b.ins().load(I8, MemFlags::new(), addr, 0);
        let int = self
            .b
            .ins()
            .icmp_imm(IntCC::Equal, kind, i64::from(tag::INTEGER));
        let a = self.b.create_block();
        let b = self.b.create_block();
        let join = self.b.create_block();
        let result = self.b.append_block_param(join, F64);
        self.b.ins().brif(int, a, &[], b, &[]);
        self.b.switch_to_block(a);
        let n = self.b.ins().load(I32, MemFlags::new(), addr, 4);
        let f = self.b.ins().fcvt_from_sint(F64, n);
        self.b.ins().jump(join, &[f]);
        self.b.switch_to_block(b);
        let valid = self
            .b
            .ins()
            .icmp_imm(IntCC::Equal, kind, i64::from(tag::NUMBER));
        self.guard(valid);
        let f = self.b.ins().load(F64, MemFlags::new(), addr, 8);
        self.b.ins().jump(join, &[f]);
        self.b.switch_to_block(join);
        result
    }
    fn integer(&mut self, v: Value) -> Value {
        // ToInt32 wraps exact integral Numbers, including unsigned shifts
        // and sums outside i32. Guard against saturation at 2^63.
        let i = self.b.ins().fcvt_to_sint_sat(I64, v);
        let f = self.b.ins().fcvt_from_sint(F64, i);
        let exact = self.b.ins().fcmp(FloatCC::Equal, f, v);
        let limit = self.b.ins().f64const(9223372036854775808.);
        let in_range = self.b.ins().fcmp(FloatCC::LessThan, v, limit);
        let ok = self.b.ins().band(exact, in_range);
        self.guard(ok);
        self.b.ins().ireduce(I32, i)
    }
    fn store(&mut self, id: usize, v: Value, kind: u8, offset: i32) {
        let base = ((FIRST + id) * 16) as i32;
        let tag = self.b.ins().iconst(I8, kind as i64);
        self.b
            .ins()
            .store(MemFlags::new(), v, self.bank, base + offset);
        self.b.ins().store(MemFlags::new(), tag, self.bank, base);
    }
    fn store_number(&mut self, id: usize, v: Value) {
        // Preserve negative zero and all non-integral results.
        let i = self.b.ins().fcvt_to_sint_sat(I32, v);
        let f = self.b.ins().fcvt_from_sint(F64, i);
        let a = self.b.ins().bitcast(I64, MemFlags::new(), f);
        let b = self.b.ins().bitcast(I64, MemFlags::new(), v);
        let same = self.b.ins().icmp(IntCC::Equal, a, b);
        let int = self.b.create_block();
        let float = self.b.create_block();
        let end = self.b.create_block();
        self.b.ins().brif(same, int, &[], float, &[]);
        self.b.switch_to_block(int);
        self.store(id, i, tag::INTEGER, 4);
        self.b.ins().jump(end, &[]);
        self.b.switch_to_block(float);
        self.store(id, v, tag::NUMBER, 8);
        self.b.ins().jump(end, &[]);
        self.b.switch_to_block(end);
    }

    fn body(
        &mut self,
        plan: &Body<'_>,
        this: Value,
        args: &[Value],
        callee_value: Value,
        ret: Option<Block>,
    ) {
        let f = plan.func;
        let zero = self.zero;
        let regs: Vec<_> = (0..f.register_count).map(|_| self.var(zero)).collect();
        let locals: Vec<_> = (0..f.locals.slot_count() as usize)
            .map(|s| {
                let v = if f.locals.kinds().get(s) == Some(&BindingKind::Parameter) {
                    args.get(s).copied().unwrap_or(zero)
                } else {
                    zero
                };
                self.var(v)
            })
            .collect();
        let blocks: Vec<_> = plan
            .ids
            .iter()
            .map(|id| id.map(|_| self.b.create_block()))
            .collect();
        let block = |pc: usize| blocks[pc].unwrap();
        self.b.ins().jump(block(0), &[]);
        for (pc, i) in f.code.iter().enumerate() {
            let Some(id) = plan.ids[pc] else { continue };
            self.b.switch_to_block(block(pc));
            self.b.set_srcloc(SourceLoc::new(id as u32));
            let steps = self.b.use_var(self.cost);
            let spent = self.b.ins().iadd_imm(steps, 1);
            self.b.def_var(self.cost, spent);
            let (a, b, c) = (i.a as usize, i.b as usize, i.c as usize);
            let dst = self.constant(FIRST + id);
            let result = match i.op {
                Return => {
                    let value = self.b.use_var(regs[a]);
                    if let Some(join) = ret {
                        self.b.ins().jump(join, &[value]);
                    } else {
                        let word = self.b.ins().ishl_imm(spent, 16);
                        let word = self.b.ins().bor_imm(word, (pc << 8) as i64);
                        let word = self.b.ins().bor(word, value);
                        self.b.ins().return_(&[word]);
                    }
                    continue;
                }
                Jump => {
                    self.b.ins().jump(block(a), &[]);
                    continue;
                }
                JumpIfTrue | JumpIfFalse | JumpIfNullish => {
                    let v = self.b.use_var(regs[b]);
                    let test = self.call(id, v, zero, zero);
                    let (yes, no) = if i.op == JumpIfFalse {
                        (pc + 1, a)
                    } else {
                        (a, pc + 1)
                    };
                    self.b.ins().brif(test, block(yes), &[], block(no), &[]);
                    continue;
                }
                LdaLocal => self.b.use_var(locals[b]),
                LdaThis => this,
                Mov => self.b.use_var(regs[b]),
                LdaUndefined => zero,
                StaLocal | InitLocal => {
                    let value = self.b.use_var(regs[b]);
                    self.b.def_var(locals[a], value);
                    self.b.ins().jump(block(pc + 1), &[]);
                    continue;
                }
                Call | CallMethod => {
                    let method = i.op == CallMethod;
                    let callee = b + usize::from(method);
                    let target = self.b.use_var(regs[callee]);
                    let receiver = if method {
                        self.b.use_var(regs[b])
                    } else {
                        zero
                    };
                    if !plan.children.iter().any(|(site, _)| *site == pc) {
                        let arg = self.b.use_var(regs[callee + 1]);
                        let ok = self.call(id, target, receiver, arg);
                        self.guard(ok);
                        self.b.def_var(regs[a], dst);
                        self.b.ins().jump(block(pc + 1), &[]);
                        continue;
                    }
                    let ok = self.call(id, target, receiver, zero);
                    self.guard(ok);
                    let args: Vec<_> = regs[callee + 1..callee + 1 + c]
                        .iter()
                        .map(|&r| self.b.use_var(r))
                        .collect();
                    let child = &plan.children.iter().find(|(p, _)| *p == pc).unwrap().1;
                    let join = self.b.create_block();
                    let output = self.b.append_block_param(join, I32);
                    self.body(child, receiver, &args, target, Some(join));
                    self.b.switch_to_block(join);
                    output
                }
                Neg | Pos | ToNumeric | Inc | Dec | Add | Sub | Mul | Div | BitAnd | BitOr
                | BitXor | BitNot | Shl | Shr | Ushr | Lt | Le | Gt | Ge => {
                    let x = self.b.use_var(regs[b]);
                    let x = self.number(x);
                    let y = if matches!(i.op, Neg | Pos | ToNumeric | Inc | Dec | BitNot) {
                        self.b.ins().f64const(1.)
                    } else {
                        let y = self.b.use_var(regs[c]);
                        self.number(y)
                    };
                    match i.op {
                        Lt | Le | Gt | Ge => {
                            let cc = match i.op {
                                Lt => FloatCC::LessThan,
                                Le => FloatCC::LessThanOrEqual,
                                Gt => FloatCC::GreaterThan,
                                _ => FloatCC::GreaterThanOrEqual,
                            };
                            let v = self.b.ins().fcmp(cc, x, y);
                            self.store(id, v, tag::BOOLEAN, 1)
                        }
                        BitAnd | BitOr | BitXor | BitNot | Shl | Shr | Ushr => {
                            let x = self.integer(x);
                            let y = self.integer(y);
                            let v = match i.op {
                                BitAnd => self.b.ins().band(x, y),
                                BitOr => self.b.ins().bor(x, y),
                                BitXor => self.b.ins().bxor(x, y),
                                BitNot => self.b.ins().bnot(x),
                                Shl => self.b.ins().ishl(x, y),
                                Shr => self.b.ins().sshr(x, y),
                                _ => self.b.ins().ushr(x, y),
                            };
                            if i.op == Ushr {
                                let f = self.b.ins().fcvt_from_uint(F64, v);
                                self.store_number(id, f)
                            } else {
                                self.store(id, v, tag::INTEGER, 4)
                            }
                        }
                        _ => {
                            let v = match i.op {
                                Pos | ToNumeric => x,
                                Neg => self.b.ins().fneg(x),
                                Add | Inc => self.b.ins().fadd(x, y),
                                Sub | Dec => self.b.ins().fsub(x, y),
                                Mul => self.b.ins().fmul(x, y),
                                Div => self.b.ins().fdiv(x, y),
                                _ => unreachable!(),
                            };
                            self.store_number(id, v)
                        }
                    }
                    dst
                }
                _ => {
                    let (x, y, z) = match i.op {
                        SetProp | SetPropStrict => (
                            self.b.use_var(regs[a]),
                            self.b.use_var(regs[b]),
                            self.b.use_var(regs[c]),
                        ),
                        SetNamedProp | SetNamedPropStrict => {
                            (self.b.use_var(regs[a]), zero, self.b.use_var(regs[c]))
                        }
                        Eq | StrictEq | GetProp => {
                            (self.b.use_var(regs[b]), self.b.use_var(regs[c]), zero)
                        }
                        StaUpvalue => (self.b.use_var(regs[b]), zero, zero),
                        LdaUpvalue => (callee_value, zero, zero),
                        GetNamedProp | Not | Typeof => (self.b.use_var(regs[b]), zero, zero),
                        _ => (zero, zero, zero),
                    };
                    let ok = self.call(id, x, y, z);
                    self.guard(ok);
                    dst
                }
            };
            if !matches!(
                i.op,
                StaUpvalue | SetProp | SetPropStrict | SetNamedProp | SetNamedPropStrict
            ) {
                self.b.def_var(regs[a], result);
            }
            self.b.ins().jump(block(pc + 1), &[]);
        }
    }
}

pub(super) fn lower(plan: &Body<'_>, isa: &dyn TargetIsa) -> Function {
    let ptr = isa.pointer_type();
    let mut signature = Signature::new(isa.default_call_conv());
    signature.params.extend([AbiParam::new(ptr); 3]);
    signature.returns.push(AbiParam::new(I32));
    let mut ir = Function::with_name_signature(UserFuncName::user(2, 0), signature);
    let mut ctx = FunctionBuilderContext::new();
    let mut b = FunctionBuilder::new(&mut ir, &mut ctx);
    let entry = b.create_block();
    b.append_block_params_for_function_params(entry);
    b.switch_to_block(entry);
    let bank = b.block_params(entry)[0];
    let host = b.block_params(entry)[1];
    let helper = b.block_params(entry)[2];
    let mut signature = Signature::new(isa.default_call_conv());
    signature.params.extend([AbiParam::new(ptr); 2]);
    signature.params.extend([AbiParam::new(I32); 4]);
    signature.returns.push(AbiParam::new(I32));
    let sig = b.import_signature(signature);
    let miss = b.create_block();
    let zero = b.ins().iconst(I32, 0);
    let cost = Variable::from_u32(0);
    b.declare_var(cost, I32);
    b.def_var(cost, zero);
    let mut g = Graph {
        b,
        next: 1,
        cost,
        miss,
        ptr,
        bank,
        host,
        helper,
        sig,
        zero,
    };
    let this = g.constant(1);
    let args: Vec<_> = (2..FIRST).map(|i| g.constant(i)).collect();
    g.body(plan, this, &args, zero, None);
    g.b.switch_to_block(miss);
    g.b.ins().return_(&[zero]);
    g.b.seal_all_blocks();
    g.b.finalize();
    ir
}
