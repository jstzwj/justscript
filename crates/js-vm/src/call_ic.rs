//! Bounded call-site feedback. No closure, receiver, heap pointer or
//! executable is retained by a site. Native slot ownership stays with the
//! caller's engine (JIT) or the current linked invocation (AOT).
use js_bytecode::{local::BindingKind, BytecodeFunction, BytecodeModule, Opcode};
use js_runtime::code::CodeId;
use js_runtime::value::{Value, ValueData};
use rustc_hash::FxHashMap;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CallIcStats {
    /// Already installed targets used for a direct transfer.
    pub hits: u64,
    /// Eligible probes with no matching target, including cold callees.
    pub misses: u64,
    /// New compiled targets installed and used on that call.
    pub fills: u64,
    /// Subset of hits + fills completed with a compact numeric frame.
    pub leaf_calls: u64,
}

#[derive(Clone, Copy)]
pub(crate) struct Target {
    code: CodeId,
    index: usize,
    pub slot: usize,
    pub borrow_args: bool,
    pub leaf_steps: u8,
}

#[derive(Default)]
pub(crate) struct CallCache {
    pub stats: CallIcStats,
    sites: FxHashMap<u32, Vec<Target>>,
}

impl CallCache {
    #[cfg(feature = "jit")]
    pub fn invalidate(&mut self) {
        self.sites.clear();
    }

    pub fn probe(&mut self, pc: u32, code: CodeId, index: usize) -> Option<Target> {
        if let Some(t) = self
            .sites
            .get(&pc)
            .and_then(|site| site.iter().find(|t| t.code == code && t.index == index))
        {
            self.stats.hits += 1;
            return Some(*t);
        }
        self.stats.misses += 1;
        None
    }

    pub fn fill(
        &mut self,
        pc: u32,
        code: CodeId,
        index: usize,
        slot: usize,
        module: &BytecodeModule,
    ) -> Option<Target> {
        let body = crate::interp::func_ref(module, index);
        let site = self.sites.entry(pc).or_default();
        if site.len() == 4 {
            return None;
        }
        // For ordinary parameters we can initialize locals directly from
        // the caller's staging registers. Rest, forwarding and arguments
        // require the original argument vector even after the call returns
        // control to dispatch.
        let borrow_args = body.is_simple_params
            && body.arguments_object_slot.is_none()
            && !body.code.iter().any(|ins| {
                ins.op == Opcode::LdaRestArgs || (ins.op == Opcode::CallSuper && ins.c == u16::MAX)
            });
        let leaf_steps = if borrow_args {
            numeric_leaf(module, body)
        } else {
            0
        };
        let target = Target {
            code,
            index,
            slot,
            borrow_args,
            leaf_steps,
        };
        site.push(target);
        self.stats.fills += 1;
        Some(target)
    }
}

pub(crate) const LEAF_REGISTERS: usize = 8;

pub(crate) fn is_number(v: &Value) -> bool {
    matches!(v.data(), ValueData::Integer(_) | ValueData::Number(_))
}

// Prove a straight-line prefix ending at the first Return. Every register
// read must have a numeric producer. No user code, allocation, handler,
// environment lookup, observable call frame or other VM work is allowed.
fn numeric_leaf(module: &BytecodeModule, body: &BytecodeFunction) -> u8 {
    use Opcode::*;
    if body.register_count as usize > LEAF_REGISTERS
        || body.param_count > 4
        || body.function_name_slot.is_some()
        || !body.eval_environments.is_empty()
        || !body.handlers.is_empty()
    {
        return 0;
    }
    let mut known = [false; LEAF_REGISTERS];
    for (pc, i) in body.code.iter().take(8).enumerate() {
        let dst = i.a as usize;
        match i.op {
            LdaLocal
                if i.b < body.param_count
                    && body.locals.kinds().get(i.b as usize) == Some(&BindingKind::Parameter) => {}
            LdaConst if is_number(module.constants.get(i.b)) => {}
            Mov | Neg | Pos | Inc | Dec | ToNumeric if known[i.b as usize] => {}
            Add | Sub | Mul | Div if known[i.b as usize] && known[i.c as usize] => {}
            Return if known[dst] => return (pc + 1) as u8,
            _ => return 0,
        }
        known[dst] = true;
    }
    0
}
