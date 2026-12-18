use super::{support, Support};
use crate::abi::{number, Request, Scratch, Status, UNDEFINED};
use cranelift_codegen::ir::{
    condcodes::{FloatCC, IntCC},
    immediates::Ieee64,
    types::{F64, I32, I64},
    AbiParam, Block, Function, InstBuilder, MemFlags, SigRef, Signature, SourceLoc, UserFuncName,
    Value,
};
use cranelift_codegen::isa::TargetIsa;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use js_bytecode::{BytecodeFunction, BytecodeModule, Instruction, Opcode};
use std::mem::offset_of;

const PC: i32 = offset_of!(Scratch, pc) as i32;
const REMAINING: i32 = offset_of!(Scratch, remaining) as i32;
const LHS: i32 = offset_of!(Scratch, lhs) as i32;
const RHS: i32 = offset_of!(Scratch, rhs) as i32;
const RESULT: i32 = offset_of!(Scratch, result) as i32;
const PREDICATE: i32 = offset_of!(Scratch, predicate) as i32;

fn dispatch_call(op: Opcode) -> bool {
    use Opcode::*;
    matches!(
        op,
        Call | CallMethod
            | CallWithArgumentList
            | CallMethodWithArgumentList
            | New
            | NewWithArgumentList
            | CallSuper
            | CallSuperWithArgumentList
    )
}

fn can_suspend(op: Opcode) -> bool {
    use Opcode::*;
    matches!(
        op,
        Yield | YieldStar | Await | AsyncGeneratorAwaitReturn | AsyncIterClose
    )
}

// Iterator advancement can allocate on every trip through a loop, even
// when the body contains no object or array literal.
fn allocates(op: Opcode) -> bool {
    use Opcode::*;
    matches!(
        op,
        NewObject
            | NewArray
            | LdaFunction
            | GetIterator
            | IterNext
            | IterStep
            | IterCollect
            | GetAsyncIterator
            | AsyncIterNext
    )
}

// Straight-line literal construction can contain thousands of instructions.
// Limit CLIF growth by emitting a single helper call for each short run. Never
// group across an incoming branch, an IC or a resumable call site.
#[derive(Clone, Copy, Default)]
struct LiteralRun {
    len: u16,
    allocations: u16,
}

fn literal_runs(func: &BytecodeFunction) -> Vec<LiteralRun> {
    let code = &func.code;
    use Opcode::*;
    let mut runs = vec![LiteralRun::default(); code.len()];
    if !code.iter().any(|i| allocates(i.op)) {
        return runs;
    }
    let mut target = vec![false; code.len() + 1];
    target[func.prologue_end as usize] = true;
    for i in code {
        if matches!(i.op, Jump | JumpIfTrue | JumpIfFalse | JumpIfNullish) {
            target[i.a as usize] = true;
        }
    }
    for pc in unwind_targets(func) {
        target[pc] = true;
    }
    let mut pc = 0;
    while pc < code.len() {
        let mut run = LiteralRun::default();
        // Bound the distance between opportunities to poll for GC.
        for (offset, ins) in code[pc..].iter().take(64).enumerate() {
            if offset != 0 && target[pc + offset] {
                break;
            }
            match ins.op {
                op if allocates(op) => run.allocations += 1,
                LdaConst
                | LdaUndefined
                | LdaNull
                | LdaTrue
                | LdaFalse
                | Mov
                | DefineDataProperty
                | DefineObjectPropertyNamed => {}
                _ => break,
            }
            run.len += 1;
        }
        if run.allocations != 0 || run.len >= 8 {
            runs[pc] = run;
        }
        pc += usize::from(run.len.max(1));
    }
    runs
}

// A helper or callee can throw from any protected PC. Every possible
// landing pad must be compiled even when no ordinary branch reaches it.
fn unwind_targets(func: &BytecodeFunction) -> impl Iterator<Item = usize> + '_ {
    func.handlers
        .iter()
        .flat_map(|h| [h.catch_pc, h.finally_pc])
        .flatten()
        .chain(func.abrupt_jumps.iter().map(|j| j.target_pc))
        .map(usize::from)
}

pub(super) fn translate(
    module: &BytecodeModule,
    func: &BytecodeFunction,
    index: usize,
    isa: &dyn TargetIsa,
) -> Function {
    let ptr = isa.pointer_type();
    let signature = |params: &[cranelift_codegen::ir::Type]| {
        let mut sig = Signature::new(isa.default_call_conv());
        sig.params.extend(params.iter().copied().map(AbiParam::new));
        sig.returns.push(AbiParam::new(I32));
        sig
    };
    let mut ir = Function::with_name_signature(
        UserFuncName::user(0, index as u32),
        signature(&[ptr, ptr, ptr]),
    );
    let mut ctx = FunctionBuilderContext::new();
    let mut b = FunctionBuilder::new(&mut ir, &mut ctx);
    let helper_sig = b.import_signature(signature(&[ptr, ptr, I32, I32, I32]));
    // The ABI entry must never be a loop header (even for a jump to pc 0).
    let entry = b.create_block();
    b.append_block_params_for_function_params(entry);
    b.switch_to_block(entry);
    let [host, scratch, helper] = b.block_params(entry).try_into().unwrap();
    let exit = b.create_block();
    b.append_block_param(exit, I32);
    let mut emitter = Emitter {
        b,
        host,
        scratch,
        helper,
        helper_sig,
        exit,
        blocks: vec![None; func.code.len() + 1],
        work: Vec::new(),
    };
    let first = emitter.block(0);
    let runs = literal_runs(func);
    // A call continuation and an unwind target can be the same PC.
    let mut resumes = vec![false; func.code.len() + 1];
    for pc in unwind_targets(func) {
        resumes[pc] = true;
    }
    if func.prologue_end != 0 {
        resumes[func.prologue_end as usize] = true;
    }
    for (pc, ins) in func.code.iter().enumerate() {
        if can_suspend(ins.op) {
            // A delegated yield can suspend repeatedly at the same PC.
            if ins.op == Opcode::YieldStar {
                resumes[pc] = true;
            }
            resumes[pc + 1] = true;
        } else if dispatch_call(ins.op) || ins.op == Opcode::FinallyEnd {
            resumes[pc + 1] = true;
        } else if runs[pc].allocations != 0 {
            resumes[pc + usize::from(runs[pc].len)] = true;
        }
    }
    if resumes.contains(&true) {
        let mut targets = cranelift_frontend::Switch::new();
        targets.set_entry(0, first);
        for (pc, enabled) in resumes.into_iter().enumerate().skip(1) {
            if enabled {
                targets.set_entry(pc as u128, emitter.block(pc));
            }
        }
        let resume = emitter.b.ins().load(I32, MemFlags::new(), scratch, PC);
        let invalid = emitter.b.create_block();
        targets.emit(&mut emitter.b, resume, invalid);
        emitter.b.switch_to_block(invalid);
        let fault = emitter.constant(Status::Fault as u32);
        emitter.b.ins().jump(exit, &[fault]);
    } else {
        emitter.b.ins().jump(first, &[]);
    }
    // Only materialize reachable PCs. In particular, the compiler may append
    // an implicit return after an explicit one.
    while let Some((pc, block)) = emitter.work.pop() {
        emitter.b.switch_to_block(block);
        emitter.b.set_srcloc(SourceLoc::new(pc as u32));
        let pos = emitter.constant(pc as u32);
        emitter.b.ins().store(MemFlags::new(), pos, scratch, PC);
        if let Some(ins) = func.code.get(pc) {
            emitter.charge();
            let run = runs[pc];
            if run.len != 0 {
                let next = emitter.block(pc + usize::from(run.len));
                let allocations = emitter.constant(run.allocations.into());
                let status = emitter.call(Request::Literal, run.len, allocations);
                emitter.check(status, next);
            } else {
                emitter.emit(module, pc, *ins);
            }
        } else {
            // A verified jump may target exactly code.len().
            emitter.finish(UNDEFINED);
        }
    }
    let mut b = emitter.b;
    b.switch_to_block(exit);
    let status = b.block_params(exit)[0];
    b.ins().return_(&[status]);
    b.seal_all_blocks();
    b.finalize();
    ir
}

struct Emitter<'a> {
    b: FunctionBuilder<'a>,
    host: Value,
    scratch: Value,
    helper: Value,
    helper_sig: SigRef,
    exit: Block,
    blocks: Vec<Option<Block>>,
    work: Vec<(usize, Block)>,
}

impl Emitter<'_> {
    fn block(&mut self, pc: usize) -> Block {
        *self.blocks[pc].get_or_insert_with(|| {
            let block = self.b.create_block();
            self.work.push((pc, block));
            block
        })
    }

    fn constant(&mut self, value: u32) -> Value {
        self.b.ins().iconst(I32, i64::from(value))
    }

    fn charge(&mut self) {
        let left = self
            .b
            .ins()
            .load(I64, MemFlags::new(), self.scratch, REMAINING);
        let exhausted = self.b.ins().icmp_imm(IntCC::Equal, left, 0);
        let status = self.constant(Status::Budget as u32);
        let run = self.b.create_block();
        self.b.ins().brif(exhausted, self.exit, &[status], run, &[]);
        self.b.switch_to_block(run);
        let left = self.b.ins().iadd_imm(left, -1);
        self.b
            .ins()
            .store(MemFlags::new(), left, self.scratch, REMAINING);
    }

    fn call(&mut self, request: Request, a: u16, b: Value) -> Value {
        let action = self.constant(request as u32);
        let a = self.constant(a.into());
        let args = [self.host, self.scratch, action, a, b];
        let call = self
            .b
            .ins()
            .call_indirect(self.helper_sig, self.helper, &args);
        self.b.inst_results(call)[0]
    }

    fn check(&mut self, status: Value, next: Block) {
        self.b.ins().brif(status, self.exit, &[status], next, &[]);
    }

    fn execute(&mut self, request: Request, next: Block) {
        let zero = self.constant(0);
        let status = self.call(request, 0, zero);
        self.check(status, next);
    }

    fn finish(&mut self, reg: u32) {
        let result = self.constant(reg);
        self.b
            .ins()
            .store(MemFlags::new(), result, self.scratch, RESULT);
        let ok = self.constant(Status::Ok as u32);
        self.b.ins().jump(self.exit, &[ok]);
    }

    fn write_number(&mut self, dst: u16, value: Value, next: Block) {
        self.b
            .ins()
            .store(MemFlags::new(), value, self.scratch, LHS);
        let zero = self.constant(0);
        let status = self.call(Request::WriteNumber, dst, zero);
        self.check(status, next);
    }

    fn emit(&mut self, module: &BytecodeModule, pc: usize, ins: Instruction) {
        use Opcode::*;
        if can_suspend(ins.op) {
            let status = self.constant(Status::Suspend as u32);
            self.b.ins().jump(self.exit, &[status]);
            return;
        }
        if dispatch_call(ins.op) {
            let status = self.constant(Status::Call as u32);
            self.b.ins().jump(self.exit, &[status]);
            return;
        }
        if matches!(ins.op, FinallyEnd | AbruptJump) {
            let status = self.constant(Status::Control as u32);
            self.b.ins().jump(self.exit, &[status]);
            return;
        }
        if ins.op == Return {
            return self.finish(ins.a.into());
        }
        if ins.op == Jump {
            let target = self.block(ins.a as usize);
            self.b.ins().jump(target, &[]);
            return;
        }
        let next = self.block(pc + 1);
        match ins.op {
            Nop => {
                self.b.ins().jump(next, &[]);
            }
            LdaConst => {
                if let Some(n) = number(module.constants.get(ins.b)) {
                    let value = self.b.ins().f64const(Ieee64::with_bits(n.to_bits()));
                    self.write_number(ins.a, value, next);
                } else {
                    self.execute(Request::Execute, next);
                }
            }
            JumpIfTrue | JumpIfFalse | JumpIfNullish => {
                let test = if ins.op == JumpIfNullish {
                    Request::Nullish
                } else {
                    Request::Truthy
                };
                let zero = self.constant(0);
                let status = self.call(test, ins.b, zero);
                let branch = self.b.create_block();
                self.check(status, branch);
                self.b.switch_to_block(branch);
                let cond = self
                    .b
                    .ins()
                    .load(I32, MemFlags::new(), self.scratch, PREDICATE);
                let target = self.block(ins.a as usize);
                let (yes, no) = if ins.op == JumpIfFalse {
                    (next, target)
                } else {
                    (target, next)
                };
                self.b.ins().brif(cond, yes, &[], no, &[]);
            }
            op if support(op) == Support::Cached => self.execute(Request::Property, next),
            op if support(op) == Support::Runtime => self.execute(Request::Execute, next),
            _ => self.numeric(ins, next),
        }
    }

    fn numeric(&mut self, ins: Instruction, next: Block) {
        use Opcode::*;
        // Probe without coercion or writes. In particular, a may alias b or c.
        let unary = matches!(ins.op, Neg | Pos | ToNumeric | Inc | Dec);
        let rhs = self.constant(if unary { ins.b } else { ins.c }.into());
        let status = self.call(Request::Numbers, ins.b, rhs);
        let slow = self.b.create_block();
        let checked = self.b.create_block();
        let fast = self.b.create_block();
        let retry = self
            .b
            .ins()
            .icmp_imm(IntCC::Equal, status, Status::NonNumeric as i64);
        self.b.ins().brif(retry, slow, &[], checked, &[]);
        self.b.switch_to_block(slow);
        self.execute(Request::Execute, next);
        self.b.switch_to_block(checked);
        self.check(status, fast);
        self.b.switch_to_block(fast);
        let x = self.b.ins().load(F64, MemFlags::new(), self.scratch, LHS);
        let y = if unary {
            self.b.ins().f64const(1.0)
        } else {
            self.b.ins().load(F64, MemFlags::new(), self.scratch, RHS)
        };
        let result = match ins.op {
            Add | Inc => self.b.ins().fadd(x, y),
            Sub | Dec => self.b.ins().fsub(x, y),
            Mul => self.b.ins().fmul(x, y),
            Div => self.b.ins().fdiv(x, y),
            Neg => self.b.ins().fneg(x),
            Pos | ToNumeric => x,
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
                let boolean = self.b.ins().uextend(I32, cond);
                let status = self.call(Request::WriteBoolean, ins.a, boolean);
                return self.check(status, next);
            }
        };
        self.write_number(ins.a, result, next);
    }
}
