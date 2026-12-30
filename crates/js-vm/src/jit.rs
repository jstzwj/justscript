//! Execution-spanning state for tier selection. A CodeId is meaningful only
//! inside its owning PersistentVmState. No JS values are cached here.

pub(crate) mod function;
mod trace;

use crate::call_ic::{CallCache, CallIcStats};
use crate::{
    persistent::PersistentVmState, property_ic::PropertyCache, InterpError, PropertyIcStats,
};
use js_bytecode::{BytecodeModule, Opcode};
use js_codegen::{JitCompiler, JitError, JitModule, LowerError};
use js_runtime::code::CodeId;
use rustc_hash::FxHashMap;
use std::rc::Rc;

/// Reasons for interpreting an entire invocation, decided before its first PC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JitFallback {
    Cold,
    Unsupported { opcode: Opcode, pc: usize },
}

/// Cumulative counters for one immutable bytecode function in this engine.
#[derive(Debug, Clone)]
pub struct JitStats {
    pub code_id: CodeId,
    pub function_index: usize,
    pub name: String,
    pub source: Option<String>,
    pub calls: u64,
    /// Eligible invocations seen, including those below the threshold.
    pub heat: u64,
    pub compilation_attempts: u64,
    /// Time spent creating the compiler and compiling this function.
    pub compilation_time: std::time::Duration,
    pub native_entries: u64,
    pub shared_code_hits: u64,
    pub osr_entries: u64,
    pub deoptimizations: u64,
    pub interpreted_calls: u64,
    pub fallbacks: Vec<(JitFallback, u64)>,
    /// Non-number operations executed by the VM within native invocations.
    pub numeric_slow_paths: u64,
    /// Successful guarded runs and the number of complete trips in them.
    pub region_entries: u64,
    pub region_iterations: u64,
    /// Adaptive numeric control flow, including exits before the first complete trip.
    pub type_samples: u64,
    pub trace_compilations: u64,
    pub trace_compile_failures: u64,
    pub trace_entries: u64,
    pub trace_iterations: u64,
    /// Dense array writes committed by numeric traces, excluding replays.
    pub trace_stores: u64,
    pub trace_deopts: u64,
    pub trace_widenings: u64,
    /// Whole-function tier. Inlines count nested calls folded into the body.
    pub function_compilations: u64,
    pub function_compile_failures: u64,
    pub function_entries: u64,
    pub function_bailouts: u64,
    pub function_inlines: u64,
    /// Subset of function_inlines selected by two-target guards.
    pub polymorphic_inlines: u64,
    /// Successful fused named method calls, counted on the caller.
    pub method_calls: u64,
    pub frame_elisions: u64,
    /// Subset of frame_elisions served without exiting the caller's native segment.
    pub resident_calls: u64,
    /// Wrappers that borrowed arguments and skipped Function.prototype.apply.
    pub forwarded_calls: u64,
    pub shape_hits: u64,
    pub argument_compilations: u64,
    pub argument_entries: u64,
    pub argument_bailouts: u64,
    pub property_ic: PropertyIcStats,
    pub call_ic: CallIcStats,
    pub optimizations: crate::OptimizationStats,
}

struct Function {
    stats: JitStats,
    tier: function::Tier,
    arguments: Vec<function::Arguments>,
    traces: Vec<(u32, trace::Site)>,
    properties: PropertyCache,
    sites: CallCache,
    compiled: Option<Result<Rc<JitModule>, JitFallback>>,
}

impl Function {
    fn fallback(&mut self, reason: JitFallback) {
        let stats = &mut self.stats;
        stats.interpreted_calls += 1;
        if let Some((_, count)) = stats.fallbacks.iter_mut().find(|(r, _)| *r == reason) {
            *count += 1;
        } else {
            stats.fallbacks.push((reason, 1));
        }
    }
}

#[derive(Default)]
pub(crate) struct JitCache {
    compiler: Option<JitCompiler>,
    verified: js_codegen::jit::Verification,
    indices: FxHashMap<(CodeId, usize), usize>,
    functions: Vec<Function>,
    // Exact immutable module identity. Neither the bytecode nor executable
    // is kept alive by the lookup table, including across slot compaction.
    recent: Vec<(
        std::rc::Weak<BytecodeModule>,
        usize,
        std::rc::Weak<JitModule>,
    )>,
}

impl PersistentVmState {
    /// Return counters in first-call order. Reading them does not reset heat.
    pub fn jit_stats(&self) -> Vec<JitStats> {
        self.jit
            .functions
            .iter()
            .map(|f| JitStats {
                property_ic: f.properties.stats,
                call_ic: f.sites.stats,
                ..f.stats.clone()
            })
            .collect()
    }
}

impl JitCache {
    pub(crate) fn compiled_count(&self) -> usize {
        self.functions
            .iter()
            .filter(|f| matches!(f.compiled, Some(Ok(_))))
            .count()
    }

    // Slots can move only outside dispatch. A surviving function keeps
    // its heat, machine code and property cache.
    pub(crate) fn retain_code(&mut self, live: impl Fn(CodeId) -> bool) {
        self.functions.retain(|f| live(f.stats.code_id));
        self.indices.clear();
        for (index, f) in self.functions.iter_mut().enumerate() {
            // Compaction changes callee slot numbers. Keep the counters.
            f.sites.invalidate();
            self.indices
                .insert((f.stats.code_id, f.stats.function_index), index);
        }
    }

    pub(crate) fn select(
        &mut self,
        module: &Rc<BytecodeModule>,
        code: CodeId,
        index: usize,
        threshold: u64,
        osr: bool,
    ) -> Result<Option<(usize, Rc<JitModule>)>, InterpError> {
        debug_assert!(!code.is_null());
        let slot = *self.indices.entry((code, index)).or_insert_with(|| {
            let func = if index == 0 {
                &module.main
            } else {
                &module.functions[index - 1]
            };
            let slot = self.functions.len();
            self.functions.push(Function {
                stats: JitStats {
                    code_id: code,
                    function_index: index,
                    name: func.name.clone(),
                    source: module.source.as_ref().map(|s| s.name.clone()),
                    calls: 0,
                    heat: 0,
                    compilation_attempts: 0,
                    compilation_time: std::time::Duration::ZERO,
                    native_entries: 0,
                    shared_code_hits: 0,
                    osr_entries: 0,
                    deoptimizations: 0,
                    interpreted_calls: 0,
                    fallbacks: Vec::new(),
                    numeric_slow_paths: 0,
                    region_entries: 0,
                    region_iterations: 0,
                    type_samples: 0,
                    trace_compilations: 0,
                    trace_compile_failures: 0,
                    trace_entries: 0,
                    trace_iterations: 0,
                    trace_stores: 0,
                    trace_deopts: 0,
                    trace_widenings: 0,
                    function_compilations: 0,
                    function_compile_failures: 0,
                    function_entries: 0,
                    function_bailouts: 0,
                    function_inlines: 0,
                    polymorphic_inlines: 0,
                    method_calls: 0,
                    frame_elisions: 0,
                    resident_calls: 0,
                    forwarded_calls: 0,
                    shape_hits: 0,
                    argument_compilations: 0,
                    argument_entries: 0,
                    argument_bailouts: 0,

                    property_ic: PropertyIcStats::default(),
                    call_ic: CallIcStats::default(),
                    optimizations: Default::default(),
                },
                tier: function::Tier::Cold,
                arguments: vec![],
                traces: vec![],
                properties: PropertyCache::default(),
                sites: CallCache::default(),
                compiled: None,
            });
            slot
        });
        let f = &mut self.functions[slot];
        if !osr {
            f.stats.calls += 1;
            f.stats.heat += 1;
            if index != 0 && f.stats.heat < threshold && f.compiled.is_none() {
                f.fallback(JitFallback::Cold);
                return Ok(None);
            }
        }
        if f.compiled.is_none() {
            let cached = self.recent.iter().rev().find_map(|(weak, id, body)| {
                (*id == index && std::ptr::eq(weak.as_ptr(), Rc::as_ptr(module)))
                    .then(|| body.upgrade())
                    .flatten()
            });
            if let Some(body) = cached {
                f.stats.shared_code_hits += 1;
                f.compiled = Some(Ok(body));
            }
        }
        if f.compiled.is_none() {
            let started = std::time::Instant::now();
            let compiler = self.compiler.get_or_insert_with(JitCompiler::for_host);
            f.stats.compilation_attempts += 1;
            let result = compiler.compile_shared(module, index, &mut self.verified);
            f.stats.compilation_time += started.elapsed();
            f.compiled = Some(match result {
                Ok(executable) => {
                    let entry = Rc::new(executable);
                    if self.recent.len() == 32 {
                        self.recent
                            .retain(|(m, _, e)| m.strong_count() > 0 && e.strong_count() > 0);
                        if self.recent.len() == 32 {
                            self.recent.remove(0);
                        }
                    }
                    self.recent
                        .push((Rc::downgrade(module), index, Rc::downgrade(&entry)));
                    Ok(entry)
                }
                Err(JitError::Lowering(err)) => match *err {
                    LowerError::Unsupported { site, opcode } => Err(JitFallback::Unsupported {
                        opcode,
                        pc: site.pc.expect("opcode has a bytecode PC"),
                    }),
                    other => return Err(InterpError::Internal(format!("JIT: {other}"))),
                },
                Err(e) => return Err(InterpError::Internal(format!("JIT: {e}"))),
            });
        }
        match f.compiled.as_ref().unwrap() {
            Ok(executable) => {
                if osr {
                    // Reclassify this activation. Its prefix ran in the interpreter.
                    f.stats.interpreted_calls -= 1;
                    f.stats.osr_entries += 1;
                    f.stats.fallbacks.retain_mut(|(reason, count)| {
                        if *reason == JitFallback::Cold {
                            *count -= 1;
                        }
                        *count != 0
                    });
                }
                f.stats.native_entries += 1;
                Ok(Some((slot, Rc::clone(executable))))
            }
            Err(reason) => {
                if !osr {
                    f.fallback(*reason);
                }
                Ok(None)
            }
        }
    }

    pub(crate) fn resume(&self, code: CodeId, index: usize) -> Option<(usize, Rc<JitModule>)> {
        let slot = *self.indices.get(&(code, index))?;
        let entry = self.functions[slot].compiled.as_ref()?.as_ref().ok()?;
        Some((slot, Rc::clone(entry)))
    }

    pub(crate) fn warmed_constructor(&self, code: CodeId, index: usize) -> bool {
        // Let the optimizing compiler collect feedback and use its guarded
        // constructor before a cheaper allocation plan takes over. Sampling
        // only calls already inlined would starve function promotion.
        self.indices.get(&(code, index))
            .is_some_and(|&slot| self.functions[slot].stats.native_entries >= 512)
    }

    pub(crate) fn inline_constructor(&mut self, code: CodeId, index: usize) {
        let slot = self.indices[&(code, index)];
        let stats = &mut self.functions[slot].stats;
        stats.calls += 1;
        stats.heat += 1;
        stats.optimizations.inlined_calls += 1;
        stats.optimizations.initializer_inlines += 1;
    }

    pub(crate) fn inline_recursion(&mut self, slot: usize, calls: u64) {
        let stats = &mut self.functions[slot].stats;
        stats.calls += calls;
        stats.heat += calls;
        stats.optimizations.inlined_calls += calls;
        stats.optimizations.integer_branches += calls;
    }

    pub(crate) fn enter_fold(
        &mut self,
        root: usize,
        calls: &[(crate::interp::LoopCall, u64)],
        trips: u64,
        branches: u64,
    ) -> Option<()> {
        let code = self.functions[root].stats.code_id;
        // Verify all arms before crediting even one inlined activation.
        for (call, _) in calls {
            let slot = *self.indices.get(&(code, call.caller))?;
            // New uses the constructor protocol, without a Call IC.
            // The live constructor and prototype were checked by the plan.
            if call.construct {
                self.indices.get(&(code, call.callee))?;
                continue;
            }
            let target = self.functions[slot]
                .sites
                .installed(call.pc, code, call.callee)?;
            if self.indices.get(&(code, call.callee)) != Some(&target) {
                return None;
            }
            // A new receiver or argument shape is valuable to other, non-loop
            // callers. Let the ordinary function tier observe it first.
            let callee = &self.functions[target];
            if call.reads_object
                && callee.stats.shape_hits == 0
                && callee.stats.native_entries < 512
                && !matches!(callee.tier, function::Tier::Rejected)
            {
                return None;
            }
        }
        for (call, count) in calls {
            let slot = self.indices[&(code, call.caller)];
            if call.construct {
                self.functions[slot].stats.optimizations.elided_allocations += count;
            } else {
                self.functions[slot].sites.stats.hits += count;
            }
            let target = self.indices[&(code, call.callee)];
            let stats = &mut self.functions[target].stats;
            stats.calls += count;
            stats.heat += count;
            stats.optimizations.inlined_calls += count;
        }
        let optimizations = &mut self.functions[root].stats.optimizations;
        optimizations.fold_iterations += trips;
        optimizations.integer_branches += branches;
        Some(())
    }

    pub(crate) fn enter_region(
        &mut self,
        caller: usize,
        target: Option<(u32, usize)>,
        trips: u64,
        field_update: bool,
    ) -> Option<()> {
        if let Some((pc, index)) = target {
            let function = &mut self.functions[caller];
            let slot = function
                .sites
                .installed(pc, function.stats.code_id, index)?;
            function.sites.stats.hits += 1;
            let stats = &mut self.functions[slot].stats;
            stats.calls += trips;
            stats.heat += trips;
            stats.optimizations.inlined_calls += trips;
        }
        let stats = &mut self.functions[caller].stats;
        if field_update {
            stats.optimizations.field_updates += trips;
        }
        stats.region_entries += 1;
        stats.region_iterations += trips;
        Some(())
    }

    pub(crate) fn try_inline(
        &mut self,
        caller: usize,
        pc: u32,
        code: CodeId,
        index: usize,
        steps: u32,
    ) -> bool {
        let Some(slot) = self.functions[caller]
            .sites
            .inline_slot(pc, code, index, steps)
        else {
            return false;
        };
        let stats = &mut self.functions[slot].stats;
        stats.calls += 1;
        stats.heat += 1;
        stats.optimizations.inlined_calls += 1;
        true
    }

    pub(crate) fn record_deopt(&mut self, slot: usize) {
        self.functions[slot].stats.deoptimizations += 1;
    }

    pub(crate) fn record_compact_method(&mut self, slot: usize) {
        self.functions[slot].sites.stats.compact_methods += 1;
    }

    pub(crate) fn compact_target(
        &self,
        caller: usize,
        pc: u32,
        code: CodeId,
        index: usize,
    ) -> Option<(usize, Rc<js_codegen::JitModule>)> {
        let slot = self.functions[caller].sites.compact_slot(pc, code, index)?;
        let f = &self.functions[slot];
        // Match the compact adapter warmup in the ordinary call cache.
        if f.stats.native_entries < 64 {
            return None;
        }
        Some((slot, f.compiled.as_ref()?.as_ref().ok()?.clone()))
    }

    pub(crate) fn record_nested_method(&mut self, caller: usize, slot: usize) {
        self.functions[caller].sites.stats.hits += 1;
        self.record_compact_method(caller);
        let stats = &mut self.functions[slot].stats;
        stats.calls += 1;
        stats.heat += 1;
        stats.native_entries += 1;
    }

    pub(crate) fn record_leaf(&mut self, slot: usize) {
        self.functions[slot].sites.stats.leaf_calls += 1;
    }

    pub(crate) fn call_target(
        &mut self,
        caller: usize,
        pc: u32,
        code: CodeId,
        index: usize,
        module: &BytecodeModule,
        hinted: bool,
    ) -> Option<(crate::frame::NativeAction, crate::call_ic::Target, bool)> {
        let sites = &mut self.functions[caller].sites;
        let cached = sites.probe(pc, code, index);
        let mut target = match cached {
            Some(target) => target,
            None => {
                // A cold or rejected callee must go through normal selection,
                // including its heat and compilation accounting.
                let slot = *self.indices.get(&(code, index))?;
                self.functions[slot].compiled.as_ref()?.as_ref().ok()?;
                self.functions[caller]
                    .sites
                    .fill(pc, code, index, slot, module)?
            }
        };
        let function = &mut self.functions[target.slot];
        debug_assert_eq!(
            (function.stats.code_id, function.stats.function_index),
            (code, index)
        );
        let executable = function.compiled.as_ref()?.as_ref().ok()?.clone();
        function.stats.calls += 1;
        function.stats.heat += 1;
        function.stats.native_entries += 1;
        target.compact_method &= function.stats.native_entries > 64;
        let hot = target.leaf_steps == 0 && function.hot();
        if hot && matches!(function.tier, function::Tier::Cold) {
            Self::promote(function, module);
        }
        Some((
            crate::frame::NativeAction::ResumeJit(target.slot, executable),
            target,
            hot && matches!(
                function.tier,
                function::Tier::Ready(_) | function::Tier::Forward(_)
            ) && (cached.is_none() || !hinted),
        ))
    }

    pub(crate) fn properties(&mut self, slot: usize) -> &mut PropertyCache {
        &mut self.functions[slot].properties
    }

    pub(crate) fn record_segment(&mut self, slot: usize, scratch: &js_codegen::abi::Scratch) {
        let stats = &mut self.functions[slot].stats;
        stats.numeric_slow_paths += scratch.numeric_slow_paths;
        stats.method_calls += scratch.method_calls;
        stats.optimizations.record(scratch);
    }
}
