//! Bounded speculative inlining of short numeric bodies at loop call sites.
//! The producer is a hint only. The host must validate the actual callable
//! and its warmed cache entry every time, including after argument effects.
use super::*;
use js_bytecode::fusion::{numeric_leaf, LEAF_REGISTERS};
use js_bytecode::region::target_index;

/// A direct load, possibly forwarded through a local, can be the join of
/// two simple conditional arms. This only suggests which bodies to emit.
/// The runtime still checks the live callee, even on the second arm.
fn producers(code: &[Instruction], pc: usize) -> Option<[Option<Instruction>; 2]> {
    use Opcode::*;
    let start = pc.saturating_sub(16);
    let window = &code[start..pc];
    let mut pos = window.iter().rposition(|i| i.a == code[pc].b)?;
    if window[pos].op == LdaLocal {
        let slot = window[pos].b;
        let store = window[..pos]
            .iter()
            .rposition(|i| matches!(i.op, InitLocal | StaLocal) && i.a == slot)?;
        pos = store.checked_sub(1)?;
        if window[pos].a != window[store].b {
            return None;
        }
    }
    let load = window[pos];
    let other = match &window[..pos] {
        [.., branch, first, jump]
            if branch.op == JumpIfFalse
                && branch.a as usize == start + pos
                && first.a == load.a
                && jump.op == Jump
                && jump.a as usize == start + pos + 1 =>
        {
            Some(*first)
        }
        _ => None,
    };
    Some([Some(load), other])
}

pub(super) fn candidates(
    module: &BytecodeModule,
    code: &[Instruction],
    loops: &[bool],
) -> Vec<(usize, u32, u8)> {
    let mut result = Vec::new();
    // Bound compile-time work and code size across all sites and arms.
    let mut probes = 0;
    for (pc, call) in code.iter().enumerate().rev() {
        if !loops[pc] || call.op != Opcode::Call || call.c > 4 {
            continue;
        }
        let Some(loads) = producers(code, pc) else {
            continue;
        };
        for load in loads.into_iter().flatten() {
            probes += 1;
            if probes > 32 {
                return result;
            }
            let Some(index) = target_index(module, load) else {
                continue;
            };
            if index == 0
                || result
                    .iter()
                    .any(|&(site, id, _)| site == pc && id == index)
            {
                continue;
            }
            let Some(target) = module.functions.get(index as usize - 1) else {
                continue;
            };
            if target.param_count == call.c {
                let steps = numeric_leaf(module, target);
                if steps != 0 {
                    result.push((pc, index, steps));
                    if result.len() == 8 {
                        return result;
                    }
                }
            }
        }
    }
    result
}

pub(super) fn imports<'a>(
    module: &BytecodeModule,
    body: &BytecodeFunction,
    hints: &'a [super::super::Imported<'a>],
    loops: &[bool],
    limit: usize,
) -> Vec<(usize, &'a super::super::Imported<'a>, u8)> {
    let mut sites = Vec::new();
    if hints.is_empty() || limit == 0 {
        return sites;
    }
    for (pc, call) in body.code.iter().enumerate() {
        if !loops[pc] || call.op != Opcode::Call || call.c > 4 {
            continue;
        }
        let Some(load) = body.code[..pc]
            .iter()
            .rev()
            .take(16)
            .find(|i| i.a == call.b)
        else {
            continue;
        };
        let local = match load.op {
            Opcode::LdaLocal if std::ptr::eq(body, &module.main) => load.b,
            Opcode::LdaUpvalue => {
                let Some(slot) = body
                    .upvalue_names
                    .get(load.b as usize)
                    .and_then(|n| module.main.locals.get(n))
                else {
                    continue;
                };
                slot
            }
            _ => continue,
        };
        let Some(hint) = hints.iter().find(|h| h.local == local as usize) else {
            continue;
        };
        let target = &hint.module.functions[hint.index as usize - 1];
        if target.param_count != call.c {
            continue;
        }
        let steps = numeric_leaf(hint.module, target);
        if steps != 0 {
            sites.push((pc, hint, steps));
            if sites.len() == limit {
                break;
            }
        }
    }
    sites
}

impl Emitter<'_> {
    pub(super) fn inline_call(
        &mut self,
        module: &BytecodeModule,
        pc: usize,
        index: u32,
        steps: u8,
        imported: Option<u32>,
        second: Option<(u32, u8)>,
    ) {
        let call = self.code[pc];
        let miss = self.b.create_block();
        let base = self.registers();
        let mut args = Vec::with_capacity(usize::from(call.c));
        for offset in 0..call.c {
            args.push(self.read_number(base, call.b + 1 + offset, miss));
        }
        let cost = self.constant(u32::from(steps));
        let status = if let Some((id, len)) = second {
            let arm = self.constant(id << 8 | u32::from(len));
            self.call_packed(Request::InlinePair, index << 8 | u32::from(steps), arm)
        } else if let Some(slot) = imported {
            self.call_packed(Request::InlineImport, slot, cost)
        } else {
            self.call_packed(Request::InlineCall, index, cost)
        };
        let accepted = self.b.create_block();
        let refused = self
            .b
            .ins()
            .icmp_imm(IntCC::Equal, status, Status::NonNumeric as i64);
        self.b.ins().brif(refused, miss, &[], accepted, &[]);
        self.b.switch_to_block(accepted);
        let emit = self.b.create_block();
        self.check(status, emit);
        self.b.switch_to_block(emit);

        // Only scalar SSA values cross the guard. numeric_leaf verifies
        // every read, including aliases. The helper may move the caller.
        let next = self.block(pc + 1);
        let done = if second.is_some() {
            self.b.create_block()
        } else {
            next
        };
        let base = self.registers();
        let poll = second.map(|(id, len)| {
            let flags = self
                .b
                .ins()
                .load(I32, MemFlags::new(), self.scratch, PREDICATE);
            let test = self.b.ins().band_imm(flags, 1);
            let poll = self.b.ins().band_imm(flags, 2);
            let first = self.b.create_block();
            let other = self.b.create_block();
            self.b.ins().brif(test, other, &[], first, &[]);
            self.b.switch_to_block(other);
            let value = self.numeric_leaf(module, id, len, &args);
            self.write_number(base, call.a, value, done);
            self.b.switch_to_block(first);
            poll
        });
        let value = self.numeric_leaf(module, index, steps, &args);
        self.write_number(base, call.a, value, done);
        if let Some(poll) = poll {
            self.b.switch_to_block(done);
            let status = self.constant(Status::Poll as u32);
            self.b.ins().brif(poll, self.exit, &[status], next, &[]);
        }
        self.b.switch_to_block(miss);
    }

    pub(super) fn numeric_leaf(
        &mut self,
        module: &BytecodeModule,
        index: u32,
        steps: u8,
        args: &[Value],
    ) -> Value {
        use Opcode::*;
        let body = &module.functions[index as usize - 1];
        let mut regs = [None; LEAF_REGISTERS];
        // Local value numbering inside a proven pure SSA region. Preserve
        // operand order and literal bits, especially signed zero.
        let mut literals = Vec::<(u64, Value)>::new();
        let mut expressions = Vec::<((Opcode, Value, Value), Value)>::new();
        for i in &body.code[..usize::from(steps)] {
            let dst = i.a as usize;
            let src = i.b as usize;
            let value = match i.op {
                LdaLocal => args[src],
                LdaConst => {
                    let n = number(module.constants.get(i.b)).unwrap();
                    if let Some((_, v)) = literals.iter().find(|(bits, _)| *bits == n.to_bits()) {
                        *v
                    } else {
                        let v = self.b.ins().f64const(Ieee64::with_bits(n.to_bits()));
                        literals.push((n.to_bits(), v));
                        v
                    }
                }
                Mov | Pos | ToNumeric => regs[src].unwrap(),
                Inc | Dec | Neg => {
                    let one = self.b.ins().f64const(Ieee64::with_bits(1.0f64.to_bits()));
                    self.arithmetic(i.op, regs[src].unwrap(), one)
                }
                Add | Sub | Mul | Div => {
                    let key = (i.op, regs[src].unwrap(), regs[i.c as usize].unwrap());
                    if let Some((_, v)) = expressions.iter().find(|(k, _)| *k == key) {
                        *v
                    } else {
                        let v = self.arithmetic(key.0, key.1, key.2);
                        expressions.push((key, v));
                        v
                    }
                }
                Return => return regs[dst].unwrap(),
                _ => unreachable!("unverified inline opcode"),
            };
            regs[dst] = Some(value);
        }
        unreachable!("a numeric leaf must return")
    }
}
