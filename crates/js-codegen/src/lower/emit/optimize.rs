//! All miss edges branch to the original lowering of the charged PC.
//! Neither an unsuccessful guard nor an unexecuted loop has JS effects.
use super::*;
use crate::abi::LoopInputs;
use js_bytecode::fusion;

impl Emitter<'_> {
    /// Enter the accepted block, leaving a separate slow block for the caller.
    pub(super) fn guard(&mut self, status: Value) -> Block {
        let slow = self.b.create_block();
        let checked = self.b.create_block();
        let fast = self.b.create_block();
        let miss = self
            .b
            .ins()
            .icmp_imm(IntCC::Equal, status, Status::NonNumeric as i64);
        self.b.ins().brif(miss, slow, &[], checked, &[]);
        self.b.switch_to_block(checked);
        self.check(status, fast);
        self.b.switch_to_block(fast);
        slow
    }

    pub(super) fn fused_request(&mut self, request: Request, resume: usize) {
        let zero = self.constant(0);
        let status = self.call(request, 0, zero);
        let slow = self.guard(status);
        let next = self.block(resume);
        self.b.ins().jump(next, &[]);
        self.b.switch_to_block(slow);
    }

    pub(super) fn local_branch(&mut self, pc: usize) {
        let zero = self.constant(0);
        // A loop may use different registers for the update and header.
        // Then LoopStep cannot fuse them, but the header is still eligible.
        let end = self.code[pc + 3].a as usize;
        let hint = if (pc + 12..=pc + 56).contains(&end)
            && self
                .code
                .get(end - 1)
                .is_some_and(|i| i.op == Opcode::Jump && i.a as usize == pc)
            && self.code[pc + 3].op == Opcode::JumpIfFalse
            && self.code[pc].a != self.code[end - 5].a
        {
            end as u32
        } else {
            0
        };
        let status = self.call_packed(Request::LocalBranch, hint, zero);
        self.branch_result(pc, status);
    }

    // Do not bypass the back edge of the more profitable SSA reduction.
    // The header overwrites the update's only destination on both paths.
    pub(super) fn loop_step(&mut self, pc: usize) {
        let Some(back) = self.code.get(pc + 4) else {
            return;
        };
        let head = back.a as usize;
        if back.op != Opcode::Jump
            || head + 4 > pc
            || !fusion::local_branch(&self.code[head..])
            || self.code[head].a != self.code[pc].a
            || self.code[head].b != self.code[pc].b
            || (self.code[head + 1].op == Opcode::LdaLocal
                && self.code[head + 1].b == self.code[head].b)
            || fusion::reduction(&self.code[head..=pc + 4], head)
        {
            return;
        }
        let zero = self.constant(0);
        let status = self.call_packed(Request::LoopStep, head as u32, zero);
        self.branch_result(head, status);
    }

    fn branch_result(&mut self, pc: usize, status: Value) {
        let slow = self.guard(status);
        let taken = self.block(self.code[pc + 3].a as usize);
        let next = self.block(pc + 4);
        let test = self
            .b
            .ins()
            .load(I32, MemFlags::new(), self.scratch, PREDICATE);
        self.b.ins().brif(test, taken, &[], next, &[]);
        self.b.switch_to_block(slow);
    }

    // At a back edge, after one full ordinary trip, the VM can check live
    // bindings and the budget for the entire remaining reduction. The loop
    // itself has only SSA values, no loads, stores, callbacks or allocations.
    pub(super) fn reduction(&mut self, pc: usize, head: usize) {
        if head > pc || !fusion::reduction(&self.code[head..=pc], head) {
            return;
        }
        let increment = self.code[pc - 2].op == Opcode::Inc;
        let stride = self.constant((pc + 1 - head) as u32);
        let status = self.call(Request::BeginLoop, u16::from(increment), stride);
        let slow = self.guard(status);
        let data = offset_of!(Scratch, inputs) as i32;
        let mut load = |ty, offset: usize| {
            self.b
                .ins()
                .load(ty, MemFlags::new(), self.scratch, data + offset as i32)
        };
        let first = load(I32, offset_of!(LoopInputs, start));
        let stop = load(I32, offset_of!(LoopInputs, stop));
        let initial = load(F64, offset_of!(LoopInputs, accumulator));
        let rhs = self.code[head + 5];
        let invariant = if rhs.op == Opcode::LdaLocal && rhs.b == self.code[head].b {
            None
        } else {
            Some(load(F64, offset_of!(LoopInputs, operand)))
        };
        let body = self.b.create_block();
        let done = self.b.create_block();
        let index = self.b.append_block_param(body, I32);
        let sum = self.b.append_block_param(body, F64);
        self.b.ins().jump(body, &[first, initial]);
        self.b.switch_to_block(body);
        // Ordered IEEE operations. No reassociation or closed-form summation.
        let x = invariant.unwrap_or_else(|| self.b.ins().fcvt_from_sint(F64, index));
        let value = self.arithmetic(self.code[pc - 6].op, sum, x);
        let next = self.b.ins().iadd_imm(index, if increment { 1 } else { -1 });
        let more = self.b.ins().icmp(IntCC::NotEqual, next, stop);
        self.b.ins().brif(more, body, &[next, value], done, &[]);
        self.b.switch_to_block(done);
        self.b.ins().store(
            MemFlags::new(),
            value,
            self.scratch,
            data + offset_of!(LoopInputs, accumulator) as i32,
        );
        let zero = self.constant(0);
        let status = self.call(Request::EndLoop, 0, zero);
        let header = self.block(head);
        self.check(status, header);
        self.b.switch_to_block(slow);
    }

    pub(super) fn arithmetic(&mut self, op: Opcode, x: Value, y: Value) -> Value {
        use Opcode::*;
        match op {
            Add | Inc => self.b.ins().fadd(x, y),
            Sub | Dec => self.b.ins().fsub(x, y),
            Mul => self.b.ins().fmul(x, y),
            Div => self.b.ins().fdiv(x, y),
            Neg => self.b.ins().fneg(x),
            _ => unreachable!("unsupported numeric operation"),
        }
    }
}
