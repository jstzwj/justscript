//! 模块求值驱动域：ModuleEvaluator —— inner_evaluation/start/complete 级联、
//! drive_until_idle、动态 import/deferred waiter 处理与图根同步。阶段 5 从原
//! pipeline.rs 机械搬出。

use crate::module::{DynamicDeferredWaiter, ModuleError, ModuleGraph, ModuleStatus};
use crate::module_link::{
    link_module, materialize_namespaces_from, module_namespace, module_namespace_deferred,
    module_graph_gc_roots,
};
use crate::{EngineError, Engine};
use js_runtime::value::Value;
use js_syntax::ProgramKind;
use std::collections::HashSet;
use std::rc::Rc;
pub(crate) struct ModuleEvaluator<'a, 'b> {
    graph: &'a mut ModuleGraph,
    bytecodes: &'b [&'b js_bytecode::BytecodeModule],
    code_ids: &'b [js_runtime::code::CodeId],
    interpreter: &'a mut js_vm::Interpreter,
    next_async_order: u64,
    evaluation_stack: Vec<usize>,
}

impl<'a, 'b> ModuleEvaluator<'a, 'b> {
    pub(crate) fn new(
        graph: &'a mut ModuleGraph,
        bytecodes: &'b [&'b js_bytecode::BytecodeModule],
        code_ids: &'b [js_runtime::code::CodeId],
        interpreter: &'a mut js_vm::Interpreter,
    ) -> Self {
        let next_async_order = graph
            .modules
            .iter()
            .filter_map(|module| module.async_evaluation_order)
            .max()
            .map_or(0, |order| order + 1);
        Self {
            graph,
            bytecodes,
            code_ids,
            interpreter,
            next_async_order,
            evaluation_stack: Vec::new(),
        }
    }

    /// Drive host dynamic-import requests emitted by a classic Script. The
    /// imported modules use the same evaluator and PromiseJob queue as module
    /// entries; the only difference is that no graph module is the entry whose
    /// completion value must be returned.
    pub(crate) fn evaluate_script_imports(&mut self) -> Result<bool, EngineError> {
        self.drive_until_idle(None)
    }

    /// Refresh the interpreter's host roots from the current graph state.
    /// Called before every round of interpreter-driven bytecode execution:
    /// values created or moved into the graph since the last sync (fresh
    /// namespaces, pushed waiters, evaluation values) must become precise
    /// roots before any opcode boundary can trigger a GC.
    pub(crate) fn sync_graph_roots(&mut self) {
        let (values, cells) = module_graph_gc_roots(self.graph);
        self.interpreter.install_host_roots(values, cells);
    }

    /// Returns true when a Script emitted a runtime-specifier request that the
    /// outer host must resolve and append to the graph before driving resumes.
    pub(crate) fn drive_until_idle(&mut self, entry: Option<usize>) -> Result<bool, EngineError> {
        loop {
            if self.interpreter.has_unresolved_dynamic_import_requests() {
                return Ok(true);
            }
            let mut progressed = self.process_dynamic_imports()?;
            progressed |= self.process_dynamic_deferred_waiters()?;
            // The two processors above mutate the graph (fresh namespaces,
            // waiter promises); re-sync before the job/resume rounds below
            // can run bytecode and trigger a collection.
            self.sync_graph_roots();
            let has_promise_job = self.interpreter.has_promise_jobs();
            progressed |= has_promise_job;
            if has_promise_job {
                self.interpreter
                    .run_one_promise_job_report(self.bytecodes, entry.unwrap_or(0))
                    .map_err(EngineError::from)?;
            }
            let mut ready: Vec<_> = self
                .graph
                .modules
                .iter()
                .enumerate()
                .filter(|(index, _module)| {
                    self.graph.status(*index) == ModuleStatus::EvaluatingAsync
                        && self.interpreter.module_is_ready(*index)
                })
                .map(|(index, module)| (module.async_evaluation_order.unwrap_or(u64::MAX), index))
                .collect();
            ready.sort_unstable();
            for (_, index) in ready {
                if self.graph.status(index) != ModuleStatus::EvaluatingAsync
                    || !self.interpreter.module_is_ready(index)
                {
                    continue;
                }
                progressed = true;
                let outcome = self
                    .interpreter
                    .resume_module_in_graph_report(self.bytecodes, index);
                match outcome {
                    Ok(js_vm::ModuleExecution::Completed(value)) => {
                        self.complete_module(index, value)?;
                    }
                    Ok(js_vm::ModuleExecution::Suspended) => {}
                    Err(error) => self.fail_module(index, EngineError::from(error))?,
                }
            }

            if !progressed && self.interpreter.wait_for_agent_job() {
                continue;
            }
            let entry_complete = entry
                .map(|index| self.graph.status(index) == ModuleStatus::Evaluated)
                .unwrap_or(true);
            if entry_complete
                && !self.interpreter.has_dynamic_import_requests()
                && !self.interpreter.has_promise_jobs()
                && !self
                    .graph
                    .modules
                    .iter()
                    .any(|module| !module.dynamic_import_waiters.is_empty())
                && self.graph.dynamic_deferred_waiters.is_empty()
            {
                return Ok(false);
            }

            if !progressed {
                return Err(EngineError::Module(ModuleError::Unsupported {
                    module: entry
                        .map(|index| self.graph.modules[index].key.clone())
                        .unwrap_or_else(|| "<script>".into()),
                    feature: "top-level await is pending with no runnable PromiseJobs".into(),
                }));
            }
        }
    }

    pub(crate) fn process_dynamic_imports(&mut self) -> Result<bool, EngineError> {
        let requests = self.interpreter.take_dynamic_import_requests();
        let progressed = !requests.is_empty();
        for request in requests {
            let target = match request.resolution.unwrap_or_else(|| {
                Err(js_vm::DynamicImportError::Type(
                    "dynamic import was not resolved by the active host".into(),
                ))
            }) {
                Ok(target) => target,
                Err(error) => {
                    let (name, message) = error.into_parts();
                    let reason = js_vm::builtins::error_ctor(
                        &Value::undefined(),
                        &[Value::string(message)],
                        name,
                    );
                    self.interpreter
                        .reject_host_promise(request.promise, reason);
                    continue;
                }
            };
            match request.phase {
                js_syntax::ImportPhase::Source => {
                    if !self.graph.modules[target].module_source_available {
                        let reason = js_vm::builtins::error_ctor(
                            &Value::undefined(),
                            &[Value::string("module source is not available")],
                            "SyntaxError",
                        );
                        self.interpreter
                            .reject_host_promise(request.promise, reason);
                        continue;
                    }
                    let source = self.graph.modules[target]
                        .module_source_cell
                        .get()
                        .map_err(|error| {
                            EngineError::Module(ModuleError::Link {
                                module: self.graph.modules[target].key.clone(),
                                message: format!("module source cell is unavailable: {error:?}"),
                            })
                        })?;
                    self.interpreter
                        .resolve_host_promise_report(
                            self.bytecodes,
                            target,
                            request.promise,
                            source,
                        )
                        .map_err(EngineError::from)?;
                    continue;
                }
                js_syntax::ImportPhase::Defer => {
                    let mut dependencies = Vec::new();
                    self.gather_async_transitive_deps(
                        target,
                        &mut dependencies,
                        &mut HashSet::new(),
                    )?;
                    // The waiter promise lives only in the graph until the
                    // next sync; the inner_evaluation calls below run bytecode
                    // and can collect at an opcode boundary.
                    self.graph
                        .dynamic_deferred_waiters
                        .push(DynamicDeferredWaiter {
                            target,
                            dependencies: dependencies.clone(),
                            promise: request.promise,
                        });
                    self.sync_graph_roots();
                    for dependency in dependencies {
                        if self.graph.status(dependency) == ModuleStatus::Linked {
                            if let Err(error) = self.inner_evaluation(dependency) {
                                self.fail_module(dependency, error)?;
                            }
                        }
                    }
                    continue;
                }
                js_syntax::ImportPhase::Eval => {}
            }
            // Evaluate returns the cycle root's promise even when the
            // requested member finished its own body before the root failed.
            let mut root = target;
            while let Some(parent) = self.graph.modules[root].cycle_root {
                root = parent;
            }
            match self.graph.status(root) {
                ModuleStatus::Evaluated => {
                    let namespace = self.graph.modules[target]
                        .namespace
                        .clone()
                        .unwrap_or_else(Value::undefined);
                    self.interpreter
                        .resolve_host_promise_report(
                            self.bytecodes,
                            target,
                            request.promise,
                            namespace,
                        )
                        .map_err(EngineError::from)?;
                }
                ModuleStatus::Errored => {
                    let reason = self.graph.cached_error(root).unwrap_or_else(|| {
                        js_vm::builtins::error_ctor(
                            &Value::undefined(),
                            &[Value::string("dynamic module evaluation failed")],
                            "TypeError",
                        )
                    });
                    self.interpreter
                        .reject_host_promise(request.promise, reason);
                }
                _ => {
                    self.graph.modules[root]
                        .dynamic_import_waiters
                        .push((target, request.promise));
                    // Same as the defer arm: the freshly parked promise (and
                    // any namespace built by inner_evaluation's completion
                    // cascade) must be rooted before bytecode runs.
                    self.sync_graph_roots();
                    if self.graph.status(root) == ModuleStatus::Linked {
                        if let Err(error) = self.inner_evaluation(root) {
                            self.fail_module(root, error)?;
                        }
                    }
                }
            }
        }
        Ok(progressed)
    }

    pub(crate) fn process_dynamic_deferred_waiters(&mut self) -> Result<bool, EngineError> {
        let mut progressed = false;
        let mut pending = Vec::new();
        for waiter in std::mem::take(&mut self.graph.dynamic_deferred_waiters) {
            if let Some(reason) = waiter
                .dependencies
                .iter()
                .find_map(|&index| self.graph.cached_error(index))
            {
                self.interpreter.reject_host_promise(waiter.promise, reason);
                progressed = true;
                continue;
            }
            if waiter
                .dependencies
                .iter()
                .all(|&index| self.graph.status(index) == ModuleStatus::Evaluated)
            {
                let namespace = module_namespace_deferred(self.graph, waiter.target)
                    .map_err(EngineError::Module)?;
                // The fresh deferred namespace (and this waiter's promise,
                // parked back in `pending` below) are graph-only values; the
                // resolution may observably call a user `then` getter, so
                // root them before it runs.
                self.sync_graph_roots();
                self.interpreter
                    .resolve_host_promise_report(
                        self.bytecodes,
                        waiter.target,
                        waiter.promise,
                        namespace,
                    )
                    .map_err(EngineError::from)?;
                progressed = true;
            } else {
                pending.push(waiter);
            }
        }
        self.graph.dynamic_deferred_waiters = pending;
        Ok(progressed)
    }

    pub(crate) fn fail_module(&mut self, index: usize, error: EngineError) -> Result<(), EngineError> {
        let reason = match error {
            EngineError::Exception(exception) => exception.value,
            other => return Err(other),
        };
        let mut observed = false;
        self.reject_async_module_and_parents(index, &reason, &mut HashSet::new(), &mut observed);
        if !observed {
            return Err(EngineError::Exception(js_vm::JsException {
                value: reason,
                source: self.graph.modules[index].compiled.source.clone().into(),
                stack: Vec::new(),
            }));
        }
        Ok(())
    }

    /// AsyncModuleExecutionRejected: cache the same error on the failed module
    /// and every async parent, rejecting each module's top-level/dynamic import
    /// capability in leaf-to-root order. `visited` also protects malformed or
    /// cyclic parent lists from duplicate settlement.
    pub(crate) fn reject_async_module_and_parents(
        &mut self,
        index: usize,
        reason: &Value,
        visited: &mut HashSet<usize>,
        observed: &mut bool,
    ) {
        if !visited.insert(index) {
            return;
        }
        self.graph.set_errored(index, reason.clone());
        let waiters = std::mem::take(&mut self.graph.modules[index].dynamic_import_waiters);
        *observed |= !waiters.is_empty()
            || self
                .graph
                .dynamic_deferred_waiters
                .iter()
                .any(|waiter| waiter.dependencies.contains(&index));
        for (_, promise) in waiters {
            self.interpreter
                .reject_host_promise(promise, reason.clone());
        }
        let parents = std::mem::take(&mut self.graph.modules[index].async_parent_modules);
        for parent in parents {
            self.reject_async_module_and_parents(parent, reason, visited, observed);
        }
    }

    pub(crate) fn inner_evaluation(&mut self, index: usize) -> Result<(), EngineError> {
        match self.graph.status(index) {
            ModuleStatus::Evaluating => {
                // A back-edge into the active DFS stack identifies the SCC's
                // CycleRoot. Every member after that root points at it; the
                // root itself keeps `None` (self). This identity is later used
                // when an OUTSIDE importer reaches a cycle leaf.
                if let Some(root_pos) = self
                    .evaluation_stack
                    .iter()
                    .position(|module| *module == index)
                {
                    for &member in &self.evaluation_stack[root_pos + 1..] {
                        self.graph.modules[member].cycle_root = Some(index);
                    }
                }
                return Ok(());
            }
            ModuleStatus::Evaluated | ModuleStatus::EvaluatingAsync => return Ok(()),
            ModuleStatus::Linked => {}
            ModuleStatus::Errored => {
                return Err(EngineError::Module(ModuleError::Link {
                    module: self.graph.modules[index].key.clone(),
                    message: "module is already in an errored state".into(),
                }))
            }
            other => {
                return Err(EngineError::Module(ModuleError::Link {
                    module: self.graph.modules[index].key.clone(),
                    message: format!("cannot evaluate module in state {other:?}"),
                }))
            }
        }
        self.graph.set_status(index, ModuleStatus::Evaluating);
        self.evaluation_stack.push(index);

        // Build the evaluation dependency list in source order, dispatching on
        // each request's phase (ECMA-262 InnerModuleEvaluation as modified by
        // the import-defer proposal):
        //  - Eval requests are evaluated directly (ordinary imports).
        //  - Defer requests do NOT evaluate the requested module synchronously,
        //    but GatherAsynchronousTransitiveDependencies collects the TLA
        //    modules in the defer cone — those MUST be eagerly awaited, because
        //    defer delays only synchronous evaluation, never the async one. A
        //    defer cone with no TLA contributes nothing (the whole point: the
        //    deferred sub-graph stays lazy until its own namespace is touched).
        //  - Source requests carry no evaluation dependency.
        // The result is stably de-duplicated; the existing async-parent /
        // pending-dependency machinery then drives evaluation exactly as for
        // ordinary dependencies.
        let mut seen = HashSet::new();
        let mut dependency_order: Vec<usize> = Vec::new();
        for request in self.graph.modules[index].metadata.requests.iter() {
            let Some(&dependency) = self.graph.modules[index].dependencies.get(request) else {
                continue;
            };
            match request.phase {
                js_syntax::ImportPhase::Eval => {
                    if seen.insert(dependency) {
                        dependency_order.push(dependency);
                    }
                }
                js_syntax::ImportPhase::Defer => {
                    let mut exec_list = Vec::new();
                    let mut gather_seen = HashSet::new();
                    self.gather_async_transitive_deps(
                        dependency,
                        &mut exec_list,
                        &mut gather_seen,
                    )?;
                    for async_dep in exec_list {
                        if seen.insert(async_dep) {
                            dependency_order.push(async_dep);
                        }
                    }
                }
                js_syntax::ImportPhase::Source => {}
            }
        }
        for dependency in dependency_order {
            self.inner_evaluation(dependency)?;
            let cycle_root = self.graph.modules[dependency]
                .cycle_root
                .unwrap_or(dependency);
            // Inside the SCC, its root must still wait for the concrete async
            // leaf that suspended. Outside the SCC, importers wait for the
            // root, whose completion represents the entire cycle.
            let async_dependency = if cycle_root == index {
                dependency
            } else {
                cycle_root
            };
            if self.graph.status(async_dependency) == ModuleStatus::EvaluatingAsync {
                self.graph.modules[index].pending_async_dependencies += 1;
                if !self.graph.modules[async_dependency]
                    .async_parent_modules
                    .contains(&index)
                {
                    self.graph.modules[async_dependency]
                        .async_parent_modules
                        .push(index);
                }
            }
        }
        let popped = self.evaluation_stack.pop();
        debug_assert_eq!(popped, Some(index));

        if self.graph.modules[index].pending_async_dependencies == 0 {
            self.start_module(index)
        } else {
            self.mark_async(index);
            Ok(())
        }
    }

    /// GatherAsynchronousTransitiveDependencies (ECMA-262, as modified by the
    /// import-defer proposal): collect the TLA modules reachable from a deferred
    /// request's target into `exec_list`, in a stable source order.
    ///
    /// 1. A module whose evaluation has already begun or finished — `Evaluating`,
    ///    `EvaluatingAsync`, `Evaluated`, OR `Errored` — contributes nothing. The
    ///    first three are (being) handled elsewhere; `Errored` is a completed
    ///    module whose cached error already propagates via the normal status
    ///    machinery, so re-gathering it would re-enter `inner_evaluation` and
    ///    surface a spurious/duplicate failure. (An `EvaluatingAsync` module
    ///    re-added here would also re-decrement its parents' pending counts,
    ///    corrupting the async bookkeeping.)
    /// 2. `seen` breaks cycles (a deferred cone may be cyclic).
    /// 3. A module with `[[HasTLA]]` is appended and recursion STOPS: its own
    ///    sync dependencies are evaluated as part of evaluating it (via its own
    ///    `inner_evaluation`), so they need not be gathered separately.
    /// 4. Otherwise recurse into ALL of its requested modules (every phase — a
    ///    defer-of-defer chain must still reach the TLA leaf) in source order.
    /// De-duplication keeps the first (source-order) occurrence of each TLA
    /// module, so the flattened order is deterministic.
    ///
    /// Returns `Err(Internal)` for `Unlinked`/`Linking` — gather runs only over
    /// the linked graph, so those states mean a graph↔status-table desync that
    /// must not be silently swallowed.
    pub(crate) fn gather_async_transitive_deps(
        &self,
        module: usize,
        exec_list: &mut Vec<usize>,
        seen: &mut HashSet<usize>,
    ) -> Result<(), EngineError> {
        if !seen.insert(module) {
            return Ok(());
        }
        let status = self.graph.status(module);
        match status {
            ModuleStatus::Evaluating
            | ModuleStatus::EvaluatingAsync
            | ModuleStatus::Evaluated
            | ModuleStatus::Errored => return Ok(()),
            ModuleStatus::Linked => {}
            ModuleStatus::Unlinked | ModuleStatus::Linking => {
                // Engine invariant, not a user module-link error: gather runs
                // only over the linked graph, so these states mean a
                // graph↔status-table desync (a VM/backend bug). Surface it as an
                // `EngineFault` — the runner maps Fault to Incomplete (and, for
                // a resolution-throws expectation, NOT to a spurious Pass the
                // way a Module error would) — carrying the module's source/span.
                let compiled = &self.graph.modules[module].compiled;
                return Err(EngineError::Fault(js_vm::EngineFault::new(
                    format!(
                        "GatherAsynchronousTransitiveDependencies on module {:?} in state {status:?}",
                        self.graph.modules[module].key,
                    ),
                    Some(compiled.source.clone()),
                    vec![js_vm::RuntimeFrame {
                        function: compiled.bytecode.main.name.clone(),
                        span: compiled.bytecode.main.span,
                        source: Some(compiled.source.clone()),
                    }],
                )));
            }
        }
        if self.graph.modules[module].metadata.has_top_level_await {
            if !exec_list.contains(&module) {
                exec_list.push(module);
            }
            return Ok(());
        }
        for request in self.graph.modules[module].metadata.requests.iter() {
            let Some(&dependency) = self.graph.modules[module].dependencies.get(request) else {
                continue;
            };
            self.gather_async_transitive_deps(dependency, exec_list, seen)?;
        }
        Ok(())
    }

    pub(crate) fn start_module(&mut self, index: usize) -> Result<(), EngineError> {
        match self.launch_module(index)? {
            js_vm::ModuleExecution::Completed(value) => self.complete_module(index, value),
            js_vm::ModuleExecution::Suspended => {
                self.mark_async(index);
                Ok(())
            }
        }
    }

    /// Begin evaluating `index` for the first time — either the entry / a module
    /// whose async dependencies have all completed, or a module with no async
    /// dependencies at all. Returns the raw execution outcome WITHOUT advancing
    /// the completion cascade; [`start_module`] drives the cascade for a
    /// top-level launch, and [`complete_module`]'s worklist drives it for the
    /// cascaded launches. Synthetic JSON modules complete immediately without
    /// running bytecode (their default export is the host-parsed JSON value,
    /// pre-set into the `*default*` cell at load time).
    pub(crate) fn launch_module(&mut self, index: usize) -> Result<js_vm::ModuleExecution, EngineError> {
        if self.graph.modules[index].default_export_value.is_some() {
            return Ok(js_vm::ModuleExecution::Completed(Value::undefined()));
        }
        // The last checkpoint before bytecode runs: every graph-held value
        // must already be a precise root, or the first opcode-boundary GC can
        // collect live namespaces/environments.
        self.sync_graph_roots();
        let locals = self.graph.modules[index].environment.snapshot();
        self.interpreter
            .start_module_in_graph_report(self.bytecodes, index, locals, self.code_ids[index])
            .map_err(EngineError::from)
    }

    pub(crate) fn mark_async(&mut self, index: usize) {
        self.graph.set_status(index, ModuleStatus::EvaluatingAsync);
        if self.graph.modules[index].async_evaluation_order.is_none() {
            self.graph.modules[index].async_evaluation_order = Some(self.next_async_order);
            self.next_async_order += 1;
        }
    }

    pub(crate) fn complete_module(&mut self, index: usize, value: Value) -> Result<(), EngineError> {
        let mut work: Vec<usize> = Vec::new();
        self.finish_module(index, value, &mut work)?;
        // Drive the completion cascade iteratively. Each step launches the
        // runnable module with the LOWEST async-evaluation-order (DFS order),
        // matching the spec's evaluation-list ordering — the same global order
        // the old `gather_available_ancestors` batch used. A synchronous
        // completion enqueues its newly-runnable DIRECT parents for a later
        // step; a module that re-suspends on its own top-level `await`
        // enqueues nothing, so ITS parents become runnable only when it later
        // reaches `Evaluated`. That is the fix: the old eager recursion walked
        // through a runnable-but-incomplete module and pre-decremented its
        // parents, which started a dependent before a re-suspending async
        // dependency finished (the import-defer flattening-order diamond).
        while let Some(pos) = (0..work.len()).min_by_key(|&i| {
            self.graph.modules[work[i]]
                .async_evaluation_order
                .unwrap_or(u64::MAX)
        }) {
            let module = work.swap_remove(pos);
            if self.graph.status(module) != ModuleStatus::EvaluatingAsync
                || self.graph.modules[module].pending_async_dependencies != 0
            {
                continue;
            }
            match self.launch_module(module)? {
                js_vm::ModuleExecution::Completed(v) => self.finish_module(module, v, &mut work)?,
                js_vm::ModuleExecution::Suspended => self.mark_async(module),
            }
        }
        Ok(())
    }

    /// Mark `index` Evaluated with `value`, resolve its dynamic-import waiters,
    /// then notify its DIRECT dependents and enqueue any that just became
    /// runnable. Does NOT recurse: a runnable parent may still suspend before
    /// completing, so its own parents are reached only when it finishes (via a
    /// later step of [`complete_module`]'s worklist).
    pub(crate) fn finish_module(
        &mut self,
        index: usize,
        value: Value,
        work: &mut Vec<usize>,
    ) -> Result<(), EngineError> {
        self.graph.set_status(index, ModuleStatus::Evaluated);
        self.graph.modules[index].evaluation_value = Some(value);
        // Root the fresh evaluation value (and any graph changes since the
        // last sync) before the cascade below resolves waiters and launches
        // runnable parents — both can execute bytecode.
        self.sync_graph_roots();

        let waiters = std::mem::take(&mut self.graph.modules[index].dynamic_import_waiters);
        for (target, promise) in waiters {
            let namespace = self.graph.modules[target]
                .namespace
                .clone()
                .unwrap_or_else(Value::undefined);
            self.interpreter
                .resolve_host_promise_report(self.bytecodes, target, promise, namespace)
                .map_err(EngineError::from)?;
        }

        let parents = std::mem::take(&mut self.graph.modules[index].async_parent_modules);
        for parent in parents {
            let pending = &mut self.graph.modules[parent].pending_async_dependencies;
            // Checked decrement: a parent's pending count was incremented once
            // per async dependency when that dependency was first observed
            // async, and each dependency completes exactly once, so this count
            // must still be positive. Hitting zero here means a module
            // completed more than once (a graph/corruption bug) — surface it as
            // Internal rather than silently masking the duplicate completion.
            if *pending == 0 {
                return Err(EngineError::Module(ModuleError::Link {
                    module: self.graph.modules[parent].key.clone(),
                    message: format!(
                        "async dependency {index} completed more times than pending for parent"
                    ),
                }));
            }
            *pending -= 1;
            if *pending == 0
                && self.graph.status(parent) == ModuleStatus::EvaluatingAsync
                && !work.contains(&parent)
            {
                work.push(parent);
            }
        }
        Ok(())
    }
}
