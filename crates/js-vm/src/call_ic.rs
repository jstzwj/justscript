//! Bounded call-site feedback. No closure, receiver, heap pointer or
//! executable is retained by a site. Native slot ownership stays with the
//! caller's engine (JIT) or the current linked invocation (AOT).
use crate::sites::Sites;
use js_bytecode::{fusion::numeric_leaf, BytecodeModule, Opcode};
use js_runtime::code::CodeId;
use smallvec::SmallVec;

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
    /// Read-only method invocations completed in a compact native frame.
    pub compact_methods: u64,
}

/// Optimizations actually executed, by function body.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OptimizationStats {
    /// Callee activations served by code embedded in another function.
    pub inlined_calls: u64,
    /// Subset inlined at New sites, including forwarded initializers.
    pub initializer_inlines: u64,
    /// Complete trips in the register-only reduction loop.
    pub loop_iterations: u64,
    pub integer_branches: u64,
    pub field_updates: u64,
    pub element_adds: u64,
    pub field_adds: u64,
    pub elided_allocations: u64,
    /// Linked numeric loops. Adaptive JIT counts live in JitStats.
    pub trace_entries: u64,
    pub trace_iterations: u64,
    pub trace_stores: u64,
    pub trace_exits: u64,
    /// Scalar trips after checking live callable and property inputs.
    pub fold_iterations: u64,
}

#[derive(Clone, Copy)]
pub(crate) struct Target {
    code: CodeId,
    index: usize,
    pub slot: usize,
    pub borrow_args: bool,
    pub leaf_steps: u8,
    pub compact_method: bool,
}

#[derive(Default)]
pub(crate) struct CallCache {
    pub stats: CallIcStats,
    sites: Sites<SmallVec<[Target; 1]>>,
}

impl CallCache {
    #[cfg(feature = "jit")]
    pub fn invalidate(&mut self) {
        self.sites.clear();
    }

    // Only an already installed target is eligible for inline execution.
    // On refusal, leave counters to the ordinary call path.
    pub fn inline_slot(
        &mut self,
        pc: u32,
        code: CodeId,
        index: usize,
        steps: u32,
    ) -> Option<usize> {
        let target = self.sites.get(pc)?.iter().find(|t| {
            t.code == code
                && t.index == index
                && t.leaf_steps != 0
                && u32::from(t.leaf_steps) == steps
        })?;
        self.stats.hits += 1;
        Some(target.slot)
    }

    #[cfg(feature = "jit")]
    pub fn inline_targets(&self, pc: u32, code: CodeId) -> Option<(usize, Option<usize>)> {
        match self.sites.get(pc)?.as_slice() {
            [first] if first.code == code => Some((first.index, None)),
            [first, second] if first.code == code && second.code == code => {
                Some((first.index, Some(second.index)))
            }
            _ => None,
        }
    }

    /// A region checks the live target once per group of inlined calls.
    pub fn installed(&self, pc: u32, code: CodeId, index: usize) -> Option<usize> {
        self.sites
            .get(pc)?
            .iter()
            .find(|t| t.code == code && t.index == index)
            .map(|t| t.slot)
    }

    /// A compact caller can only enter another verified read-only body.
    /// A miss is retried by the ordinary call dispatcher, which owns feedback.
    pub fn compact_slot(&self, pc: u32, code: CodeId, index: usize) -> Option<usize> {
        self.sites.get(pc)?.iter()
            .find(|t| t.code == code && t.index == index && t.compact_method)
            .map(|t| t.slot)
    }

    pub fn probe(&mut self, pc: u32, code: CodeId, index: usize) -> Option<Target> {
        if let Some(t) = self
            .sites
            .get(pc)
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
        let site = self.sites.install(pc);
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
            compact_method: leaf_steps == 0 && crate::interp::compact_method(body),
        };
        site.push(target);
        self.stats.fills += 1;
        Some(target)
    }
}
