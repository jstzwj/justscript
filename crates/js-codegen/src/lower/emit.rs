mod inline;
mod optimize;
mod region;
mod register;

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
use js_bytecode::fusion::local_update;
use js_bytecode::{BytecodeFunction, BytecodeModule, Instruction, Opcode};
use std::mem::offset_of;

const PC: i32 = offset_of!(Scratch, pc) as i32;
const REMAINING: i32 = offset_of!(Scratch, remaining) as i32;
const RESULT: i32 = offset_of!(Scratch, result) as i32;
const PREDICATE: i32 = offset_of!(Scratch, predicate) as i32;

/// Recognize r = receiver[.field], r+1 = r.method, [r+2 = local],
/// CallMethod r. Branches into the sequence still get independent blocks.
fn method_run(code: &[Instruction]) -> Option<(usize, u32)> {
    use crate::abi::{LOCAL_ARG, THROUGH_FIELD};
    use Opcode::*;
    let base = code[0].a;
    let mut pos = 1;
    let mut flags = 0;
    let first = code.get(pos)?;
    if first.op != GetNamedProp || first.b != base {
        return None;
    }
    if first.a == base {
        flags |= THROUGH_FIELD;
        pos += 1;
    }
    let get = code.get(pos)?;
    if get.op != GetNamedProp || get.b != base || get.a != base.checked_add(1)? {
        return None;
    }
    pos += 1;
    let arg = code.get(pos)?;
    let arity = if arg.op == LdaLocal && arg.a == base.checked_add(2)? {
        flags |= LOCAL_ARG | (u32::from(arg.b) << 16);
        pos += 1;
        1
    } else {
        0
    };
    let call = code.get(pos)?;
    (call.op == CallMethod && call.b == base && call.c == arity).then_some((pos + 1, flags))
}

fn dispatch_call(op: Opcode) -> bool {
    use Opcode::*;
    matches!(
        op,
        Call | CallMethod
            | CallDirectEval
            | CallDirectEvalWithArgumentList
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
        Yield | YieldStar | Await | AsyncGeneratorAwaitReturn | AsyncIterClose | DisposeResources
    )
}

// Iterator advancement can allocate on every trip through a loop, even
// when the body contains no object or array literal.
fn allocates(op: Opcode) -> bool {
    use Opcode::*;
    matches!(
        op,
        NewObject
            | NewRegex
            | GetTemplateObject
            | NewArray
            | AppendArrayLiteral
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
    // Field initializers can be long even when the function never
    // allocates an object. Keep small non-allocating bodies on the usual
    // path, where individual constant loads can be lowered directly.
    if code.len() < 64 && !code.iter().any(|i| allocates(i.op)) {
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
            // A segment already batches up to 64 values. Keep its poll
            // boundary even when adjacent segments share the same target.
            if ins.op == AppendArrayLiteral {
                if offset == 0 {
                    run.len = 1;
                    run.allocations = 1;
                }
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
                | LdaThis
                | DefinePrivate
                | LoadClassFieldKey
                | ArrayPush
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
    imports: &[super::Imported<'_>],
    backend: super::Backend<'_>,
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
        config: isa.frontend_config(),
        b,
        host,
        scratch,
        helper,
        helper_sig,
        exit,
        code: &func.code,
        entry_points: Vec::new(),
        blocks: vec![None; func.code.len() + 1],
        work: Vec::new(),
    };
    // All emitted register indices were checked by verify_module. Check
    // that the host provided at least that many slots before any access.
    let count = emitter.b.ins().load(
        I32,
        MemFlags::new(),
        scratch,
        offset_of!(Scratch, register_count) as i32,
    );
    let small = emitter.b.ins().icmp_imm(
        IntCC::UnsignedLessThan,
        count,
        i64::from(func.register_count),
    );
    let fault = emitter.constant(Status::Fault as u32);
    let start = emitter.b.create_block();
    emitter.b.ins().brif(small, exit, &[fault], start, &[]);
    emitter.b.switch_to_block(start);
    let first = emitter.block(0);
    let runs = literal_runs(func);
    // Linear-time union of backward branch ranges. This is a profitability
    // hint only. All guards also work on paths that enter from the middle.
    let mut loops = vec![false; func.code.len()];
    let mut first_header = func.code.len();
    for (pc, ins) in func.code.iter().enumerate().rev() {
        use Opcode::*;
        if matches!(ins.op, Jump | JumpIfTrue | JumpIfFalse | JumpIfNullish) {
            first_header = first_header.min(ins.a as usize);
        }
        loops[pc] = pc >= first_header;
    }
    let mut plans = Vec::new();
    let (jit, static_traces) = match backend {
        super::Backend::Plain => (false, &[][..]),
        #[cfg(feature = "jit")]
        super::Backend::Jit(guards) => {
            for (plan, guard) in js_bytecode::region::plans(module, func) {
                plans.push(plan);
                guards.push(guard);
            }
            (true, &[][..])
        }
        super::Backend::Linked(traces) => {
            plans.extend(
                js_bytecode::region::plans(module, func)
                    .into_iter()
                    .map(|(plan, _)| plan),
            );
            (false, traces)
        }
    };
    let inline_sites = inline::candidates(module, &func.code, &loops);
    let linked = inline::imports(module, func, imports, &loops, 8 - inline_sites.len());
    // A call continuation and an unwind target can be the same PC.
    let mut resumes = vec![false; func.code.len() + 1];
    for pc in unwind_targets(func) {
        resumes[pc] = true;
    }
    if func.prologue_end != 0 {
        resumes[func.prologue_end as usize] = true;
    }
    for (pc, ins) in func.code.iter().enumerate() {
        // OSR retains the live VM frame and enters at a verified backedge target.
        if matches!(
            ins.op,
            Opcode::Jump | Opcode::JumpIfTrue | Opcode::JumpIfFalse | Opcode::JumpIfNullish
        ) && ins.a as usize <= pc
        {
            resumes[ins.a as usize] = true;
        }
        if can_suspend(ins.op) {
            // Delegation and async disposal can resume repeatedly at one PC.
            if matches!(ins.op, Opcode::YieldStar | Opcode::DisposeResources) {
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
        for (pc, enabled) in resumes.iter().copied().enumerate().skip(1) {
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
    // Stop constant forwarding at every alternate entry and at the end
    // of each literal helper, where the host has regained control.
    for (pc, ins) in func.code.iter().enumerate() {
        use Opcode::*;
        if matches!(ins.op, Jump | JumpIfTrue | JumpIfFalse | JumpIfNullish) {
            resumes[ins.a as usize] = true;
        }
        if runs[pc].len != 0 {
            resumes[pc + usize::from(runs[pc].len)] = true;
        }
    }
    emitter.entry_points = resumes;
    // Only materialize reachable PCs. In particular, the compiler may append
    // an implicit return after an explicit one.
    while let Some((pc, block)) = emitter.work.pop() {
        emitter.b.switch_to_block(block);
        emitter.b.set_srcloc(SourceLoc::new(pc as u32));
        let pos = emitter.constant(pc as u32);
        emitter.b.ins().store(MemFlags::new(), pos, scratch, PC);
        if let Some(ins) = func.code.get(pc) {
            emitter.charge();
            if jit
                && loops[pc]
                && matches!(
                    ins.op,
                    Opcode::LdaLocal | Opcode::LdaUpvalue | Opcode::LdaConst
                )
            {
                if let Some(len) = crate::trace::call_inputs(&func.code[pc..]) {
                    let zero = emitter.constant(0);
                    let status = emitter.call(Request::PrepareCall, len as u16, zero);
                    let slow = emitter.guard(status);
                    let next = emitter.block(pc + len);
                    emitter.b.ins().jump(next, &[]);
                    emitter.b.switch_to_block(slow);
                }
            }
            // Larger or branching numeric loops get an adaptive second tier.
            // Preserve both established reduction paths and all original PCs.
            if (jit || static_traces.contains(&pc))
                && loops[pc]
                && ins.op == Opcode::LdaLocal
                && !plans.iter().any(|p| p.head == pc)
                && crate::trace::exit_test(&func.code, pc).is_some()
            {
                let next = emitter.b.create_block();
                emitter.execute(Request::Trace, next);
                emitter.b.switch_to_block(next);
            }
            match ins.op {
                Opcode::LdaLocal
                    if loops[pc] && js_bytecode::fusion::local_test(&func.code[pc..], true) =>
                {
                    if let Some(plan) = plans.iter().find(|p| p.head == pc) {
                        emitter.emit_region(module, plan);
                    }
                    emitter.local_branch(pc);
                }
                Opcode::LdaLocal
                    if loops[pc] && js_bytecode::fusion::indexed_add(module, &func.code[pc..]) =>
                {
                    emitter.fused_request(Request::IndexedAdd, pc + 6);
                }
                Opcode::Add | Opcode::Sub if loops[pc] => {
                    let next = emitter.block(pc + 1);
                    emitter.integer_arithmetic(*ins, next);
                }
                Opcode::GetNamedProp
                    if loops[pc] && js_bytecode::fusion::field_update(&func.code[pc..]) =>
                {
                    emitter.fused_request(Request::FieldUpdate, pc + 4);
                }
                Opcode::GetProp | Opcode::GetNamedProp
                    if loops[pc] && js_bytecode::fusion::element_add(&func.code[pc..]) =>
                {
                    let kind = if ins.op == Opcode::GetProp {
                        Request::ElementAdd
                    } else {
                        Request::FieldAdd
                    };
                    emitter.fused_request(kind, pc + 3);
                }
                Opcode::Call => {
                    let mut sites = inline_sites.iter().filter(|site| site.0 == pc);
                    if let Some(&(_, index, steps)) = sites.next() {
                        let other = sites.next().map(|&(_, id, cost)| (id, cost));
                        if let Some(second) = other.filter(|&(id, _)| (id | index) <= 0xff_ffff) {
                            emitter.inline_call(module, pc, index, steps, None, Some(second));
                        } else {
                            emitter.inline_call(module, pc, index, steps, None, None);
                            if let Some((id, cost)) = other {
                                emitter.inline_call(module, pc, id, cost, None, None);
                            }
                        }
                    }
                    for &(site, target, steps) in &linked {
                        if pc == site {
                            emitter.inline_call(
                                target.module,
                                pc,
                                target.index,
                                steps,
                                Some(target.slot),
                                None,
                            );
                        }
                    }
                }
                Opcode::Jump => emitter.reduction(pc, ins.a as usize),
                _ => {}
            }
            if jit && matches!(ins.op, Opcode::Call | Opcode::CallMethod | Opcode::New) {
                // Cold calls go to the dispatcher without a host probe.
                // Success continues at the next PC on this native stack.
                let mask = emitter.b.ins().load(
                    I32,
                    MemFlags::new(),
                    scratch,
                    offset_of!(Scratch, hot_calls) as i32,
                );
                let hot = emitter
                    .b
                    .ins()
                    .band_imm(mask, 1u32.rotate_left(pc as u32) as i32 as i64);
                let probe = emitter.b.create_block();
                let status = emitter.constant(Status::Call as u32);
                emitter.b.ins().brif(hot, probe, &[], exit, &[status]);
                emitter.b.switch_to_block(probe);
                let next = emitter.block(pc + 1);
                emitter.execute(Request::HotCall, next);
                continue;
            }
            if matches!(ins.op, Opcode::NewObject | Opcode::NewArray) {
                if let Some(len) = js_bytecode::fusion::projection(module, &func.code[pc..]) {
                    let zero = emitter.constant(0);
                    let status = emitter.call(Request::Projection, len as u16, zero);
                    let slow = emitter.guard(status);
                    let next = emitter.block(pc + len);
                    emitter.b.ins().jump(next, &[]);
                    emitter.b.switch_to_block(slow);
                }
            }
            let run = runs[pc];
            if let Some(increment) = local_update(&func.code[pc..]) {
                emitter.loop_step(pc);
                let packed = emitter.constant(u32::from(ins.b) | (u32::from(increment) << 16));
                let status = emitter.call(Request::UpdateLocal, ins.a, packed);
                let slow = emitter.guard(status);
                let next = emitter.block(pc + 4);
                emitter.b.ins().jump(next, &[]);
                emitter.b.switch_to_block(slow);
                emitter.emit(module, pc, *ins);
            } else if matches!(
                ins.op,
                Opcode::LdaLocal | Opcode::LdaThis | Opcode::LdaUpvalue
            ) && func
                .code
                .get(pc + 1)
                .is_some_and(|get| get.op == Opcode::GetNamedProp && get.b == ins.a)
                && !(loops[pc + 1]
                    && (js_bytecode::fusion::field_update(&func.code[pc + 1..])
                        || js_bytecode::fusion::element_add(&func.code[pc + 1..])))
            {
                // Keep the property PC available for independent entries and
                // for exceptions raised by the lookup itself.
                let kind = match ins.op {
                    Opcode::LdaThis => 0,
                    Opcode::LdaLocal => 1,
                    _ => 2,
                };
                let pair = u32::from(ins.a) | (u32::from(ins.b) << 16);
                let (request, len, flags) = match method_run(&func.code[pc..]) {
                    Some((len, flags)) => (Request::Method, len, flags),
                    None => (Request::LoadNamed, 2, u32::from(func.code[pc + 1].a) << 16),
                };
                let local = emitter.constant(kind | flags);
                let status = emitter.call_packed(request, pair, local);
                let next = emitter.block(pc + len);
                emitter.check(status, next);
            } else if matches!(
                ins.op,
                Opcode::GetProp | Opcode::SetProp | Opcode::SetPropStrict
            ) {
                let store = ins.op != Opcode::GetProp;
                let (base, index, reg) = if store {
                    (ins.a, ins.b, ins.c)
                } else {
                    (ins.b, ins.c, ins.a)
                };
                let regs = u32::from(base) | (u32::from(index) << 16);
                let operand = emitter.constant(u32::from(reg) | (u32::from(store) << 16));
                let status = emitter.call_packed(Request::Indexed, regs, operand);
                let next = emitter.block(pc + 1);
                emitter.check(status, next);
            } else if run.len != 0 {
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
    config: cranelift_codegen::isa::TargetFrontendConfig,
    b: FunctionBuilder<'a>,
    host: Value,
    scratch: Value,
    helper: Value,
    helper_sig: SigRef,
    exit: Block,
    code: &'a [Instruction],
    entry_points: Vec<bool>,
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
        self.call_packed(request, a.into(), b)
    }

    fn call_packed(&mut self, request: Request, a: u32, b: Value) -> Value {
        let action = self.constant(request as u32);
        let a = self.constant(a);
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
            LdaLocal | StaLocal | InitLocal => self.local(ins, next),
            LdaConst => {
                if let Some(n) = number(module.constants.get(ins.b)) {
                    self.load_constant(ins.a, n, next);
                } else {
                    self.execute(Request::Execute, next);
                }
            }
            LdaTrue | LdaFalse | LdaUndefined | LdaNull => self.literal(ins, next),
            JumpIfTrue | JumpIfFalse | JumpIfNullish => self.branch(ins, next),
            Not => self.logical_not(ins, next),
            Mov => self.move_value(ins, next),
            ToNumeric | Pos => self.copy_number(ins, next),
            BitAnd | BitOr | BitXor | BitNot | Shl | Shr | Ushr => self.bitwise(ins, next),
            op if support(op) == Support::Cached => self.execute(Request::Property, next),
            op if support(op) == Support::Runtime => self.execute(Request::Execute, next),
            _ => self.numeric(module, pc, ins, next),
        }
    }
}
