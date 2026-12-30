//! Lower forward CFGs and embedded callees into a single native function.
//! The SSA values carry raw f64 bits, small tags or opaque spill indices.
//! An unsuccessful exit returns zero, leaving the ordinary entry intact.
use super::{word, Body, FIRST};
use cranelift_codegen::ir::{
    condcodes::{FloatCC, IntCC},
    types::{F64, I32, I64},
    AbiParam, Block, Function, InstBuilder, MemFlags, SigRef, Signature, SourceLoc, UserFuncName,
    Value,
};
use cranelift_codegen::isa::TargetIsa;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use js_bytecode::BytecodeModule;
use js_bytecode::{local::BindingKind, Opcode::*};

struct Graph<'a> {
    b: FunctionBuilder<'a>,
    next: u32,
    cost: Variable,
    miss: Block,
    module: Option<&'a BytecodeModule>,
    bank: Value,
    host: Value,
    helper: Value,
    sig: SigRef,
    zero: Value,
}

impl Graph<'_> {
    fn constant(&mut self, v: u64) -> Value {
        self.b.ins().iconst(I64, v as i64)
    }
    fn var(&mut self, init: Value) -> Variable {
        let var = Variable::from_u32(self.next);
        self.next += 1;
        self.b.declare_var(var, I64);
        self.b.def_var(var, init);
        var
    }
    fn guard(&mut self, test: Value) {
        let ok = self.b.create_block();
        self.b.ins().brif(test, ok, &[], self.miss, &[]);
        self.b.switch_to_block(ok);
    }
    fn call(&mut self, id: usize, x: Value, y: Value, z: Value) -> Value {
        let site = self.b.ins().iconst(I32, id as i64);
        let c = self
            .b
            .ins()
            .call_indirect(self.sig, self.helper, &[self.host, site, x, y, z]);
        let value = self.b.inst_results(c)[0];
        let valid = self
            .b
            .ins()
            .icmp_imm(IntCC::NotEqual, value, word::MISS as i64);
        self.guard(valid);
        value
    }
    fn truthy(&mut self, id: usize, bits: Value, negate: bool) -> Value {
        // All immediate tags are NaNs. Only true overrides ordered != 0.
        let immediate = self
            .b
            .ins()
            .icmp_imm(IntCC::UnsignedLessThan, bits, word::MISS as i64);
        let fast = self.b.create_block();
        let slow = self.b.create_block();
        let join = self.b.create_block();
        self.b.append_block_param(join, I64);
        self.b.ins().brif(immediate, fast, &[], slow, &[]);
        self.b.switch_to_block(fast);
        let n = self.b.ins().bitcast(F64, MemFlags::new(), bits);
        let zero = self.b.ins().f64const(0.0);
        let nonzero = self.b.ins().fcmp(FloatCC::OrderedNotEqual, n, zero);
        let yes = self.b.ins().icmp_imm(IntCC::Equal, bits, word::TRUE as i64);
        let test = self.b.ins().bor(nonzero, yes);
        // Conditional jumps need a predicate. Logical negation writes a
        // tagged Boolean, including on the host path for spilled inputs.
        let test = if negate {
            let falsy = self.constant(word::FALSE);
            let truthy = self.constant(word::TRUE);
            self.b.ins().select(test, falsy, truthy)
        } else {
            self.b.ins().uextend(I64, test)
        };
        self.b.ins().jump(join, &[test]);
        self.b.switch_to_block(slow);
        let test = self.call(id, bits, self.zero, self.zero);
        self.b.ins().jump(join, &[test]);
        self.b.switch_to_block(join);
        self.b.block_params(join)[0]
    }
    fn equal(&mut self, id: usize, x: Value, y: Value) -> Value {
        // This fast case has the same semantics for both equality operators.
        // Compare the decoded numbers, so NaN and either sign of zero have
        // the ECMAScript result. Objects and integral doubles go to the host.
        let raw_x = self
            .b
            .ins()
            .icmp_imm(IntCC::UnsignedLessThan, x, word::UNDEFINED as i64);
        let raw_y = self
            .b
            .ins()
            .icmp_imm(IntCC::UnsignedLessThan, y, word::UNDEFINED as i64);
        let raw = self.b.ins().band(raw_x, raw_y);
        let fast = self.b.create_block();
        let slow = self.b.create_block();
        let join = self.b.create_block();
        self.b.append_block_param(join, I64);
        self.b.ins().brif(raw, fast, &[], slow, &[]);
        self.b.switch_to_block(fast);
        let a = self.b.ins().bitcast(F64, MemFlags::new(), x);
        let b = self.b.ins().bitcast(F64, MemFlags::new(), y);
        let equal = self.b.ins().fcmp(FloatCC::Equal, a, b);
        let yes = self.constant(word::TRUE);
        let no = self.constant(word::FALSE);
        let result = self.b.ins().select(equal, yes, no);
        self.b.ins().jump(join, &[result]);
        self.b.switch_to_block(slow);
        let result = self.call(id, x, y, self.zero);
        self.b.ins().jump(join, &[result]);
        self.b.switch_to_block(join);
        self.b.block_params(join)[0]
    }
    fn check_number(&mut self, bits: Value) {
        let ok = self
            .b
            .ins()
            .icmp_imm(IntCC::UnsignedLessThan, bits, word::UNDEFINED as i64);
        self.guard(ok);
    }
    fn number(&mut self, bits: Value) -> Value {
        let raw = self
            .b
            .ins()
            .icmp_imm(IntCC::UnsignedLessThan, bits, word::UNDEFINED as i64);
        let plain = self.b.ins().bitcast(F64, MemFlags::new(), bits);
        let tagged = self.b.create_block();
        let join = self.b.create_block();
        self.b.append_block_param(join, F64);
        self.b.ins().brif(raw, join, &[plain], tagged, &[]);
        self.b.switch_to_block(tagged);
        let tag = self.b.ins().ushr_imm(bits, 32);
        let double = self
            .b
            .ins()
            .icmp_imm(IntCC::Equal, tag, (word::INTEGRAL_DOUBLE >> 32) as i64);
        self.guard(double);
        let i = self.b.ins().ireduce(I32, bits);
        let v = self.b.ins().fcvt_from_sint(F64, i);
        self.b.ins().jump(join, &[v]);
        self.b.switch_to_block(join);
        self.b.block_params(join)[0]
    }
    fn pack(&mut self, v: Value) -> Value {
        let bits = self.b.ins().bitcast(I64, MemFlags::new(), v);
        // e.g. negating a positive NaN may produce a reserved payload.
        // Replay the original operation instead of creating a fake handle.
        self.check_number(bits);
        bits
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

            let result = match i.op {
                Return => {
                    let value = self.b.use_var(regs[a]);
                    if let Some(join) = ret {
                        self.b.ins().jump(join, &[value]);
                    } else {
                        let word = self.b.ins().ishl_imm(spent, 16);
                        let word = self.b.ins().bor_imm(word, pc as i64);
                        self.b.ins().store(MemFlags::new(), value, self.bank, 0);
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
                    let test = if i.op == JumpIfNullish {
                        let bits = self.b.ins().band_imm(v, -2);
                        self.b
                            .ins()
                            .icmp_imm(IntCC::Equal, bits, word::UNDEFINED as i64)
                    } else {
                        self.truthy(id, v, false)
                    };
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
                LdaNull => self.constant(word::NULL),
                LdaFalse => self.constant(word::FALSE),
                LdaTrue => self.constant(word::TRUE),
                LdaConst => match word::primitive(self.module.unwrap().constants.get(i.b)) {
                    Some(bits) => self.constant(bits),
                    None => self.call(id, zero, zero, zero),
                },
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
                    let Some((_, child, alternate)) =
                        plan.children.iter().find(|(site, ..)| *site == pc)
                    else {
                        let arg = self.b.use_var(regs[callee + 1]);
                        let dst = self.call(id, target, receiver, arg);
                        self.b.def_var(regs[a], dst);
                        self.b.ins().jump(block(pc + 1), &[]);
                        continue;
                    };
                    let arm = self.call(id, target, receiver, zero);
                    let args: Vec<_> = regs[callee + 1..callee + 1 + c]
                        .iter()
                        .map(|&r| self.b.use_var(r))
                        .collect();
                    let join = self.b.create_block();
                    let output = self.b.append_block_param(join, I64);
                    if let Some(other) = alternate {
                        let first = self.b.create_block();
                        let second = self.b.create_block();
                        let take_second =
                            self.b.ins().icmp_imm(IntCC::Equal, arm, word::TRUE as i64);
                        self.b.ins().brif(take_second, second, &[], first, &[]);
                        self.b.switch_to_block(second);
                        self.body(other, receiver, &args, target, Some(join));
                        self.b.switch_to_block(first);
                    }
                    self.body(child, receiver, &args, target, Some(join));
                    self.b.switch_to_block(join);
                    output
                }
                Not => {
                    let x = self.b.use_var(regs[b]);
                    self.truthy(id, x, true)
                }
                Eq | StrictEq => {
                    let x = self.b.use_var(regs[b]);
                    let y = self.b.use_var(regs[c]);
                    self.equal(id, x, y)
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
                            let t = self.constant(word::TRUE);
                            let f = self.constant(word::FALSE);
                            self.b.ins().select(v, t, f)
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
                            let f = if i.op == Ushr {
                                self.b.ins().fcvt_from_uint(F64, v)
                            } else {
                                self.b.ins().fcvt_from_sint(F64, v)
                            };
                            self.b.ins().bitcast(I64, MemFlags::new(), f)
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
                            self.pack(v)
                        }
                    }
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
                        GetProp => (self.b.use_var(regs[b]), self.b.use_var(regs[c]), zero),
                        StaUpvalue => (self.b.use_var(regs[b]), zero, zero),
                        LdaUpvalue => (callee_value, zero, zero),
                        GetNamedProp | Typeof => (self.b.use_var(regs[b]), zero, zero),
                        _ => (zero, zero, zero),
                    };
                    self.call(id, x, y, z)
                }
            };
            // Only argument kernels materialize their output registers.
            if self.module.is_none() && i.op != LdaLocal {
                self.b.ins().store(
                    MemFlags::new(),
                    result,
                    self.bank,
                    ((FIRST + id) * 8) as i32,
                );
            }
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

pub(super) fn lower(
    plan: &Body<'_>,
    isa: &dyn TargetIsa,
    module: Option<&BytecodeModule>,
) -> Function {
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
    signature
        .params
        .extend([AbiParam::new(ptr), AbiParam::new(I32)]);
    signature.params.extend([AbiParam::new(I64); 3]);
    signature.returns.push(AbiParam::new(I64));
    let sig = b.import_signature(signature);
    let miss = b.create_block();
    let zero = b.ins().iconst(I64, word::UNDEFINED as i64);
    let nil = b.ins().iconst(I32, 0);
    let cost = Variable::from_u32(0);
    b.declare_var(cost, I32);
    b.def_var(cost, nil);
    let mut g = Graph {
        b,
        next: 1,
        cost,
        miss,
        module,
        bank,
        host,
        helper,
        sig,
        zero,
    };
    let this = g.b.ins().load(I64, MemFlags::new(), bank, 8);
    let args: Vec<_> = (2..2 + plan.func.param_count as usize)
        .map(|i| g.b.ins().load(I64, MemFlags::new(), bank, (i * 8) as i32))
        .collect();
    g.body(plan, this, &args, zero, None);
    g.b.switch_to_block(miss);
    g.b.ins().return_(&[nil]);
    g.b.seal_all_blocks();
    g.b.finalize();
    ir
}
