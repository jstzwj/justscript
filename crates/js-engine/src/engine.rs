//! The end-to-end pipeline: source → AST → bytecode → (interpret | JIT | AOT).

use crate::config::{EngineConfig, ExecutionMode};
use crate::module::{
    analyze_module, fresh_module_environment, synthetic_text_module_source, CompiledModule,
    DynamicDeferredWaiter, DynamicResolution, ExportEntry, ImportedName, ModuleError,
    ModuleEvaluationState, ModuleGraph, ModuleIdentity, ModuleLoadState, ModuleLoader,
    ModuleStatus, ModuleType, RequestEntry, RuntimeModule, SYNTHETIC_DEFAULT_MODULE_SOURCE,
};
use js_diagnostics::DiagnosticReport;
use js_runtime::context::RealmContext;
use js_runtime::value::Value;
use js_syntax::{ProgramKind, SourceFile, SourceId};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::rc::Rc;
use std::sync::Arc;
use crate::module_eval::ModuleEvaluator;
use crate::module_link::{
    instantiate_module_functions_from,
    link_module, materialize_namespaces_from, module_graph_gc_roots, module_namespace,
    module_namespace_deferred, resolve_export, find_module_source_cell,
};


/// Reserved for an emitted artifact. JIT code belongs to the VM cache.
#[cfg(any(feature = "jit", feature = "aot"))]
pub struct NativeArtifact {
    pub kind: &'static str,
}

/// The result of running a program.
#[derive(Debug)]
pub struct RunResult {
    /// The completion value of the script (top-level return).
    pub value: Value,
    pub mode: ExecutionMode,
}

/// The single failure taxonomy used by every public execution API.
#[derive(Debug)]
pub enum EngineError {
    Compile(DiagnosticReport),
    Module(ModuleError),
    Exception(js_vm::JsException),
    Fault(js_vm::EngineFault),
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EngineError::Compile(report) => report.fmt(f),
            EngineError::Module(error) => error.fmt(f),
            EngineError::Exception(error) => error.fmt(f),
            EngineError::Fault(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for EngineError {}

impl From<js_vm::RuntimeError> for EngineError {
    fn from(error: js_vm::RuntimeError) -> Self {
        match error {
            js_vm::RuntimeError::Exception(error) => EngineError::Exception(error),
            js_vm::RuntimeError::Fault(error) => EngineError::Fault(error),
        }
    }
}

fn dynamic_import_error(error: EngineError) -> js_vm::DynamicImportError {
    let message = error.to_string();
    match error {
        EngineError::Compile(_) | EngineError::Module(ModuleError::Link { .. }) => {
            js_vm::DynamicImportError::Syntax(message)
        }
        EngineError::Module(ModuleError::Resolve { .. })
        | EngineError::Module(ModuleError::Load { .. })
        | EngineError::Module(ModuleError::Unsupported { .. })
        | EngineError::Exception(_)
        | EngineError::Fault(_) => js_vm::DynamicImportError::Type(message),
    }
}

/// Structured execution outcome for hosts that prefer matching over `Result`.
/// It carries exactly the same [`EngineError`] used by [`Engine::run`].
#[derive(Debug)]
pub enum ExecutionOutcome {
    Completed(Value),
    Failed(EngineError),
}

/// Backwards-compatible type name for the conformance runner and embedders.
pub type ExecOutcome = ExecutionOutcome;

/// The top-level engine handle.
pub struct Engine {
    // Weak to let retirement reclaim the bytecode and source. The runtime
    // still registers a distinct Script Record on every execution.
    #[cfg(feature = "jit")]
    recent_script: std::rc::Weak<js_bytecode::BytecodeModule>,
    config: EngineConfig,
    ctx: RealmContext,
    // Each compiled module and diagnostic owns its source snapshot. Retaining
    // an additional copy in a permanent SourceMap leaks every REPL submission.
    next_source: std::cell::Cell<u32>,
    /// Engine-owned, execution-spanning VM state: the retained bytecode store
    /// keyed by `CodeId`, plus identity-bearing caches. Cloned (as an
    /// `Rc<RefCell<...>>`) into every fresh `Interpreter` so a function created
    /// in one `run`/`execute` stays callable in the next.
    persistent: Rc<RefCell<js_vm::persistent::PersistentVmState>>,
}

impl Engine {
    pub fn new(config: EngineConfig) -> Engine {
        let persistent = Rc::new(RefCell::new(js_vm::persistent::PersistentVmState::default()));
        // A realm always carries a real, engine-allocated id; mint it from the
        // engine's own persistent state so every realm the engine owns gets a
        // distinct id (the per-realm template cache keys on it).
        let realm_id = persistent
            .borrow_mut()
            .allocate_realm_id()
            .expect("engine realm id");
        let ctx = RealmContext::fresh(realm_id);
        persistent.borrow_mut().register_realm(ctx.clone());
        js_vm::persistent::track_engine(&persistent);
        Engine {
            #[cfg(feature = "jit")]
            recent_script: std::rc::Weak::new(),
            config,
            ctx,
            next_source: std::cell::Cell::new(0),
            persistent,
        }
    }

    /// A default-config engine (interpret mode, fresh realm).
    pub fn default_interpreter() -> Engine {
        Engine::new(EngineConfig::default())
    }

    pub fn config(&self) -> &EngineConfig {
        &self.config
    }

    /// Retained code and cache counts scoped to this engine.
    pub fn memory_stats(&self) -> js_vm::persistent::MemoryStats {
        self.persistent.borrow().memory_stats()
    }

    /// Request a full collection between executions and discard unused code.
    pub fn collect_garbage(&mut self) -> js_vm::persistent::MemoryStats {
        js_vm::persistent::maintain(&self.persistent, true);
        self.memory_stats()
    }

    /// Per-function counters for the code still retained by this engine.
    #[cfg(feature = "jit")]
    pub fn jit_stats(&self) -> Vec<js_vm::JitStats> {
        self.persistent.borrow().jit_stats()
    }

    fn uses_vm(&self) -> bool {
        match self.config.mode {
            ExecutionMode::Interpret | ExecutionMode::AstWalk => true,
            ExecutionMode::Jit => cfg!(feature = "jit"),
            ExecutionMode::Aot => false,
        }
    }

    pub(crate) fn new_interpreter(&self) -> js_vm::Interpreter {
        js_vm::persistent::maintain(&self.persistent, false);
        let mut interpreter =
            js_vm::Interpreter::new(self.ctx_realm_clone(), self.persistent.clone());
        interpreter.set_max_steps(self.config.max_steps);
        #[cfg(feature = "jit")]
        if self.config.mode == ExecutionMode::Jit {
            interpreter.enable_jit(self.config.jit_threshold);
        }
        interpreter
    }

    /// Parse + compile a classic script from an in-memory source.
    pub fn compile(&self, src: &str) -> Result<CompiledModule, DiagnosticReport> {
        self.compile_named("<eval>", src, ProgramKind::Script)
    }

    /// Parse + compile while retaining the source name and syntactic goal.
    pub fn compile_named(
        &self,
        name: impl Into<String>,
        src: &str,
        kind: ProgramKind,
    ) -> Result<CompiledModule, DiagnosticReport> {
        let id = self.next_source.get();
        self.next_source
            .set(id.checked_add(1).expect("source id space exhausted"));
        let source = Arc::new(SourceFile::with_id(
            SourceId(id),
            name,
            Arc::<str>::from(src),
        ));
        let sess = js_parser::ParseSess::from_shared(source.clone());
        let program = js_parser::Parser::new(&sess)
            .parse(kind)
            .map_err(|diagnostics| DiagnosticReport::new(source.clone(), diagnostics))?;
        let bytecode = js_bytecode::compile_program_with_source(&program, source.clone())
            .map_err(|diagnostics| DiagnosticReport::new(source.clone(), diagnostics))?;
        Ok(CompiledModule::new(source, program, bytecode))
    }

    /// Parse + compile + run.
    pub fn run(&mut self, src: &str) -> Result<RunResult, EngineError> {
        self.run_named("<eval>", src, ProgramKind::Script)
    }

    pub fn run_named(
        &mut self,
        name: impl Into<String>,
        src: &str,
        kind: ProgramKind,
    ) -> Result<RunResult, EngineError> {
        self.run_named_inner(name.into(), src, kind, None)
    }

    /// Run a classic script and return the parsing and bytecode compilation
    /// time. A live script-cache hit reports zero. Execution includes JIT work.
    pub fn run_script_timed(
        &mut self,
        name: impl Into<String>,
        src: &str,
    ) -> Result<(RunResult, std::time::Duration), EngineError> {
        let mut frontend = std::time::Duration::ZERO;
        let result = self.run_named_inner(name.into(), src, ProgramKind::Script, Some(&mut frontend))?;
        Ok((result, frontend))
    }

    fn run_named_inner(
        &mut self,
        name: String,
        src: &str,
        kind: ProgramKind,
        frontend: Option<&mut std::time::Duration>,
    ) -> Result<RunResult, EngineError> {
        #[cfg(feature = "jit")]
        let cacheable = self.config.mode == ExecutionMode::Jit
            && kind == ProgramKind::Script && src.len() <= 65536;
        #[cfg(feature = "jit")]
        if cacheable {
            if let Some(module) = self.recent_script.upgrade().filter(|m| {
                m.source.as_ref().is_some_and(|s| s.name == name && s.src.as_ref() == src)
            }) {
                let value = self.new_interpreter().run_module_report(module).map_err(EngineError::from)?;
                return Ok(RunResult { value, mode: self.config.mode });
            }
        }
        let started = frontend.as_ref().map(|_| std::time::Instant::now());
        let compiled = self
            .compile_named(name, src, kind)
            .map_err(EngineError::Compile)?;
        if let (Some(duration), Some(started)) = (frontend, started) {
            *duration = started.elapsed();
        }
        #[cfg(feature = "jit")]
        if cacheable {
            self.recent_script = Rc::downgrade(&compiled.bytecode);
        }
        let value = match self.config.mode {
            #[cfg(not(feature = "jit"))]
            ExecutionMode::Jit => return Err(self.backend_fault(
                &compiled,
                "JIT backend not enabled (rebuild with `--features jit`)",
            )),
            #[cfg(feature = "jit")]
            ExecutionMode::Jit => self.run_vm(&compiled)?,
            ExecutionMode::Interpret | ExecutionMode::AstWalk => self.run_vm(&compiled)?,
            ExecutionMode::Aot => {
                #[cfg(feature = "aot")]
                let message = "AOT produces object files. Use Engine::compile_aot to obtain the bytes";
                #[cfg(not(feature = "aot"))]
                let message = "AOT backend not enabled (rebuild with `--features aot`)";
                return Err(self.backend_fault(&compiled, message));
            }
        };
        Ok(RunResult {
            value,
            mode: self.config.mode,
        })
    }

    /// Execute a classic Script with a host module loader available to
    /// `import()`. Dynamic imports retain Script global-declaration semantics;
    /// only their requested modules enter the ModuleGraph.
    pub fn run_script_with_loader(
        &mut self,
        name: impl Into<String>,
        src: &str,
        loader: &dyn ModuleLoader,
    ) -> Result<RunResult, EngineError> {
        if !self.uses_vm() {
            return Err(EngineError::Module(ModuleError::Unsupported {
                module: "<script>".into(),
                feature: "host-backed dynamic import requires an enabled VM backend".into(),
            }));
        }

        let name = name.into();
        let compiled = self
            .compile_named(name.clone(), src, ProgramKind::Script)
            .map_err(EngineError::Compile)?;
        self.run_script_graph(
            name,
            compiled.bytecode,
            loader,
            ModuleGraph::default(),
            &mut self.new_interpreter(),
        )
    }

    pub(crate) fn run_script_graph(
        &self,
        name: String,
        bytecode: Rc<js_bytecode::BytecodeModule>,
        loader: &dyn ModuleLoader,
        mut graph: ModuleGraph,
        interpreter: &mut js_vm::Interpreter,
    ) -> Result<RunResult, EngineError> {
        let mut script_resolutions = Vec::with_capacity(bytecode.dynamic_import_requests.len());
        for request in &bytecode.dynamic_import_requests {
            let entry = RequestEntry {
                specifier: request.specifier.clone(),
                phase: request.phase,
                attributes: request.attributes.clone(),
            };
            let resolution = match entry.resolve_module_type() {
                Err(message) => Err(js_vm::DynamicImportError::Type(message)),
                Ok(module_type) => match loader.resolve(Some(&name), &request.specifier) {
                    Err(message) => Err(js_vm::DynamicImportError::Type(message)),
                    Ok(resolved) => {
                        let identity = ModuleIdentity::new(resolved, module_type);
                        self.load_module_graph(loader, &identity, &mut graph)
                            .map_err(dynamic_import_error)
                    }
                },
            };
            script_resolutions.push(resolution);
        }

        interpreter.configure_script_dynamic_imports(script_resolutions);
        // The graph already holds namespace shells and environment cells for
        // eagerly-resolved dynamic imports; root them before the Script body
        // runs (its opcode boundaries can trigger a minor GC).
        {
            let (values, cells) = module_graph_gc_roots(&graph);
            interpreter.install_host_roots(values, cells);
        }
        let value = interpreter
            .run_module_report(bytecode.clone())
            .map_err(EngineError::from)?;
        let mut pending = interpreter.take_dynamic_import_requests();
        self.resolve_dynamic_import_requests(Some(&name), loader, &mut graph, &mut pending);
        let (mut owners, mut code_ids, mut module_instance_ids) =
            self.prepare_module_graph(&mut graph, interpreter, None)?;
        loop {
            interpreter.enqueue_dynamic_import_requests(pending);
            let needs_host = {
                let bytecodes: Vec<_> = owners.iter().map(|module| &*module.bytecode).collect();
                ModuleEvaluator::new(&mut graph, &bytecodes, &code_ids, interpreter)
                    .evaluate_script_imports()?
            };
            if !needs_host {
                break;
            }
            pending = interpreter.take_dynamic_import_requests();
            self.resolve_dynamic_import_requests(Some(&name), loader, &mut graph, &mut pending);
            self.extend_prepared_module_graph(
                &mut graph,
                interpreter,
                &mut owners,
                &mut code_ids,
                &mut module_instance_ids,
            )?;
        }
        Ok(RunResult {
            value,
            mode: self.config.mode,
        })
    }

    fn resolve_dynamic_import_requests(
        &self,
        script_referrer: Option<&str>,
        loader: &dyn ModuleLoader,
        graph: &mut ModuleGraph,
        requests: &mut [js_vm::DynamicImportRequest],
    ) {
        for request in requests {
            if request.resolution.is_none() {
                let realm = request.target_realm.or_else(|| {
                    request.referrer
                        .and_then(|slot| graph.modules.get(slot))
                        .and_then(|m| m.realm)
                });
                let referrer = request
                    .referrer
                    .and_then(|slot| graph.modules.get(slot))
                    .map(|module| module.key.clone())
                    .or_else(|| script_referrer.map(str::to_string));
                let entry = RequestEntry {
                    specifier: request.specifier.clone(),
                    phase: request.phase,
                    attributes: request.attributes.clone(),
                };
                request.resolution = Some(
                    entry
                        .resolve_module_type()
                        .map_err(js_vm::DynamicImportError::Type)
                        .and_then(|module_type| {
                            loader
                                .resolve(referrer.as_deref(), &request.specifier)
                                .map(|resolved| (resolved, module_type))
                                .map_err(js_vm::DynamicImportError::Type)
                        })
                        .and_then(|(resolved, module_type)| {
                            self.load_module_graph(
                                loader,
                                &ModuleIdentity::new(resolved, module_type).in_realm(realm),
                                graph,
                            )
                            .map_err(dynamic_import_error)
                        }),
                );
            }
            let Some(Ok(target)) = request.resolution.clone() else {
                continue;
            };
            if let Err(error) = link_module(graph, target) {
                request.resolution =
                    Some(Err(js_vm::DynamicImportError::Syntax(error.to_string())));
            }
        }
        for index in 0..graph.modules.len() {
            if graph.status(index) == ModuleStatus::Unlinked
                && matches!(graph.modules[index].load_state, ModuleLoadState::Loaded)
            {
                let _ = link_module(graph, index);
            }
        }
    }

    /// Resolve, load, link, instantiate and execute an ECMAScript module graph.
    pub fn run_module(
        &mut self,
        entry: &str,
        loader: &dyn ModuleLoader,
    ) -> Result<RunResult, EngineError> {
        if !self.uses_vm() {
            return Err(EngineError::Module(ModuleError::Unsupported {
                module: entry.to_string(),
                feature: "module graphs require an enabled VM backend".into(),
            }));
        }
        let entry_key = loader.resolve(None, entry).map_err(|message| {
            EngineError::Module(ModuleError::Resolve {
                referrer: None,
                specifier: entry.to_string(),
                message,
            })
        })?;
        let entry_identity = ModuleIdentity::new(entry_key, ModuleType::JavaScript);
        // Install realm prototypes before loading synthetic module values.
        self.run_module_graph(
            entry_identity,
            loader,
            ModuleGraph::default(),
            &mut self.new_interpreter(),
        )
    }

    pub(crate) fn run_module_graph(
        &self,
        entry_identity: ModuleIdentity,
        loader: &dyn ModuleLoader,
        mut graph: ModuleGraph,
        interpreter: &mut js_vm::Interpreter,
    ) -> Result<RunResult, EngineError> {
        let entry_index = self.load_module_graph(loader, &entry_identity, &mut graph)?;
        let (mut owners, mut code_ids, mut module_instance_ids) =
            self.prepare_module_graph(&mut graph, interpreter, Some(entry_index))?;
        {
            let bytecodes: Vec<_> = owners.iter().map(|module| &*module.bytecode).collect();
            ModuleEvaluator::new(&mut graph, &bytecodes, &code_ids, interpreter)
                .inner_evaluation(entry_index)?;
        }
        loop {
            let needs_host = {
                let bytecodes: Vec<_> = owners.iter().map(|module| &*module.bytecode).collect();
                ModuleEvaluator::new(&mut graph, &bytecodes, &code_ids, interpreter)
                    .drive_until_idle(Some(entry_index))?
            };
            if !needs_host {
                break;
            }
            let mut pending = interpreter.take_dynamic_import_requests();
            self.resolve_dynamic_import_requests(None, loader, &mut graph, &mut pending);
            self.extend_prepared_module_graph(
                &mut graph,
                interpreter,
                &mut owners,
                &mut code_ids,
                &mut module_instance_ids,
            )?;
            interpreter.enqueue_dynamic_import_requests(pending);
        }
        let value = graph.modules[entry_index]
            .evaluation_value
            .clone()
            .unwrap_or_else(Value::undefined);
        Ok(RunResult {
            value,
            mode: self.config.mode,
        })
    }

    /// Link and instantiate every fully-loaded record, then configure one VM
    /// with the graph's stable code/instance identities and live environments.
    /// Both module entries and classic Scripts with host-backed `import()` use
    /// this path so dynamic loading has one module implementation.
    fn prepare_module_graph(
        &self,
        graph: &mut ModuleGraph,
        interpreter: &mut js_vm::Interpreter,
        required_entry: Option<usize>,
    ) -> Result<
        (
            Vec<Rc<CompiledModule>>,
            Vec<js_runtime::code::CodeId>,
            Vec<js_runtime::code::ModuleInstanceId>,
        ),
        EngineError,
    > {
        if let Some(entry) = required_entry {
            link_module(graph, entry).map_err(EngineError::Module)?;
        }
        for index in 0..graph.modules.len() {
            // Skip records whose load did not complete — only a `Loaded`
            // record is linked. A `Loading` record is mid-recursion (cycle) and
            // a `Failed` record is a partial load whose failure is surfaced as a
            // dynamic-import Promise rejection, not a fatal "request was not
            // loaded" link error here.
            if graph.status(index) == ModuleStatus::Unlinked
                && matches!(graph.modules[index].load_state, ModuleLoadState::Loaded)
            {
                // Records reached only through `import()` are allowed to fail
                // linking: HostLoadImportedModule reports that failure by
                // rejecting the import Promise, not by aborting the entry.
                let _ = link_module(graph, index);
            }
        }
        let mut owners = Vec::new();
        let mut code_ids = Vec::new();
        let mut module_instance_ids = Vec::new();
        self.extend_prepared_module_graph(
            graph,
            interpreter,
            &mut owners,
            &mut code_ids,
            &mut module_instance_ids,
        )?;
        Ok((owners, code_ids, module_instance_ids))
    }

    /// Append newly loaded Module Records to an already-running graph without
    /// changing any existing CodeId, ModuleInstanceId, environment cell, or
    /// namespace identity.
    fn extend_prepared_module_graph(
        &self,
        graph: &mut ModuleGraph,
        interpreter: &mut js_vm::Interpreter,
        owners: &mut Vec<Rc<CompiledModule>>,
        code_ids: &mut Vec<js_runtime::code::CodeId>,
        module_instance_ids: &mut Vec<js_runtime::code::ModuleInstanceId>,
    ) -> Result<(), EngineError> {
        let first_new = owners.len();
        debug_assert_eq!(first_new, code_ids.len());
        debug_assert_eq!(first_new, module_instance_ids.len());
        for module in &graph.modules[first_new..] {
            owners.push(module.compiled.clone());
            code_ids.push(
                interpreter
                    .register_code(module.compiled.bytecode.clone())
                    .map_err(|error| {
                        EngineError::Module(ModuleError::Link {
                            module: module.key.clone(),
                            message: format!("code store registration failed: {error}"),
                        })
                    })?,
            );
            module_instance_ids.push(interpreter.allocate_module_instance().map_err(|error| {
                EngineError::Module(ModuleError::Link {
                    module: module.key.clone(),
                    message: format!("module instance id exhausted: {error}"),
                })
            })?);
        }
        for (&code, &instance) in code_ids[first_new..]
            .iter()
            .zip(&module_instance_ids[first_new..])
        {
            self.persistent
                .borrow_mut()
                .bind_module_instance(code, instance);
        }
        interpreter.configure_module_instances(module_instance_ids.clone());
        interpreter.configure_module_realms(
            graph.modules.iter().map(|module| module.realm).collect(),
        );
        instantiate_module_functions_from(
            interpreter,
            graph,
            code_ids,
            module_instance_ids,
            first_new,
        )?;
        materialize_namespaces_from(graph, first_new)?;

        let module_locals = graph
            .modules
            .iter()
            .map(|module| module.environment.snapshot())
            .collect();
        // Per-module top-level-await flag and ALL-phase requested-module
        // adjacency (Eval AND Defer), used by ReadyForSyncExecution: a deferred
        // module is sync-ready only if it (and every requested dependency,
        // including defer-imported ones) has no TLA and is Linked.
        let module_has_tla: Vec<bool> = graph
            .modules
            .iter()
            .map(|module| module.metadata.has_top_level_await)
            .collect();
        let module_requested_deps: Vec<Vec<usize>> = graph
            .modules
            .iter()
            .map(|module| {
                module
                    .metadata
                    .requests
                    .iter()
                    .filter_map(|request| module.dependencies.get(request).copied())
                    .collect()
            })
            .collect();
        // The Eval-phase adjacency used by the actual synchronous deferred
        // evaluation. ReadyForSyncExecution must scan the WHOLE requested cone
        // (all phases) to know the module can be evaluated without suspending,
        // but the evaluation itself only runs the module's ordinary (Eval)
        // dependencies — `import defer` children are NOT evaluated when their
        // parent's namespace is touched (defer delays their evaluation until
        // their own namespace is accessed). For a sync-ready cone this also
        // covers GatherAsynchronousTransitiveDependencies' contribution (empty:
        // ReadyForSync excluded every TLA module from the cone).
        let module_evaluation_deps: Vec<Vec<usize>> = graph
            .modules
            .iter()
            .map(|module| {
                module
                    .metadata
                    .requests
                    .iter()
                    .filter(|request| request.phase == js_syntax::ImportPhase::Eval)
                    .filter_map(|request| module.dependencies.get(request).copied())
                    .collect()
            })
            .collect();
        interpreter.configure_module_graph(
            module_locals,
            module_has_tla,
            module_requested_deps,
            module_evaluation_deps,
        );
        // Share the single source of truth for module status (Engine↔VM) so a
        // deferred-namespace [[Get]] during evaluation reads LIVE status.
        interpreter.configure_preinitialized_modules(
            graph.modules.iter().enumerate().filter_map(|(index, module)| {
                module.default_export_value.as_ref().map(|_| index)
            }),
        );
        interpreter.configure_module_evaluation_state(graph.evaluation_status.clone());
        let dynamic_imports = graph
            .modules
            .iter()
            .map(|module| {
                module
                    .dynamic_dependencies
                    .iter()
                    .map(|resolution| match resolution {
                        DynamicResolution::Resolved(index) => Ok(*index),
                        DynamicResolution::Unresolved(error) => Err(error.clone()),
                    })
                    .collect()
            })
            .collect();
        interpreter.configure_dynamic_imports(dynamic_imports);
        Ok(())
    }

    fn load_module_graph(
        &self,
        loader: &dyn ModuleLoader,
        identity: &ModuleIdentity,
        graph: &mut ModuleGraph,
    ) -> Result<usize, EngineError> {
        if let Some(index) = graph.by_key.get(identity).copied() {
            // The cache entry's transactional load state decides the outcome:
            // a clean hit (`Loaded`) or a true cycle (`Loading`) reuses the
            // slot; a record whose dependency load FAILED reproduces the SAME
            // failure, so a second request for a partially-loaded module is not
            // mis-resolved as a success.
            return match &graph.modules[index].load_state {
                ModuleLoadState::Loading | ModuleLoadState::Loaded => Ok(index),
                ModuleLoadState::Failed(error) => Err(EngineError::Module(error.clone())),
            };
        }
        let context = match identity.realm {
            Some(id) => self.persistent.borrow().resolve_realm(id).ok_or_else(|| {
                EngineError::Module(ModuleError::Load {
                    module: identity.canonical_url.clone(),
                    message: "the target realm is no longer available".into(),
                })
            })?,
            None => self.ctx_realm_clone(),
        };
        let key = identity.canonical_url.as_str();
        let load_error = |message| {
            EngineError::Module(ModuleError::Load {
                module: key.to_string(),
                message,
            })
        };
        // Select and validate the module type up-front (C2). An unsupported
        // `type` attribute becomes a structured link error rather than letting
        // the wrong parser goal run on the source.
        let mut default_export_value: Option<Value> = None;
        let module_text: String = match identity.module_type {
            ModuleType::JavaScript => loader.load(key).map_err(load_error)?.to_string(),
            ModuleType::Json => {
                let source_text = loader.load(key).map_err(load_error)?;
                // `ParseJSONModule`: the default export is the value of parsing
                // the source with the engine's intrinsic JSON parser at load
                // time — never a realm-global `JSON.parse` lookup a dependency
                // could have mutated before this module evaluates. Invalid JSON
                // is a link error. The realm's own prototypes are linked onto
                // arrays/objects in the result. The interpreter created in
                // `run_module` has already installed the per-realm prototypes on
                // the shared realm, so read them straight off `ctx.realm`.
                let (array_proto, object_proto) = {
                    let realm = context.realm.borrow();
                    (
                        realm.array_proto.as_ref().map(|h| Value::object(h.clone())),
                        realm
                            .object_proto
                            .as_ref()
                            .map(|h| Value::object(h.clone())),
                    )
                };
                let value =
                    js_vm::builtins::parse_json_intrinsic(&source_text, array_proto, object_proto)
                        .map_err(|message| {
                            EngineError::Module(ModuleError::Load {
                                module: key.to_string(),
                                message: format!("invalid JSON module source: {message}"),
                            })
                        })?;
                default_export_value = Some(value);
                SYNTHETIC_DEFAULT_MODULE_SOURCE.to_string()
            }
            ModuleType::Text => synthetic_text_module_source(&loader.load(key).map_err(load_error)?),
            ModuleType::Bytes => {
                let bytes = loader.load_bytes(key).map_err(load_error)?;
                let value = js_vm::builtins::immutable_bytes_view(&context.realm.borrow(), bytes)
                    .map_err(load_error)?;
                default_export_value = Some(value);
                SYNTHETIC_DEFAULT_MODULE_SOURCE.to_string()
            }
        };
        // The linker needs the import/export declarations. For a packaged
        // module parse those declarations from its own source, and reuse its
        // verified bytecode verbatim so the entry table stays in sync.
        #[cfg(feature = "aot")]
        let packaged = graph
            .precompiled
            .get(key)
            .filter(|_| identity.module_type == ModuleType::JavaScript);
        #[cfg(not(feature = "aot"))]
        let packaged: Option<&Rc<js_bytecode::BytecodeModule>> = None;
        let compiled = Rc::new(if let Some(bytecode) = packaged {
            let source = bytecode.source.clone().expect("validated module source");
            let sess = js_parser::ParseSess::from_shared(source.clone());
            let program = js_parser::Parser::new(&sess)
                .parse(ProgramKind::Module)
                .map_err(|d| EngineError::Compile(DiagnosticReport::new(source.clone(), d)))?;
            CompiledModule {
                source,
                program,
                bytecode: bytecode.clone(),
                #[cfg(any(feature = "aot", feature = "jit"))]
                native: None,
            }
        } else {
            self.compile_named(key, &module_text, ProgramKind::Module)
                .map_err(EngineError::Compile)?
        });
        let metadata = analyze_module(&compiled).map_err(EngineError::Module)?;
        let requests = metadata.requests.clone();
        let dynamic_requests = metadata.dynamic_requests.clone();
        let index = graph.modules.len();
        graph.by_key.insert(identity.clone(), index);
        let namespace = Value::object(js_runtime::object::ObjectData::module_namespace(
            BTreeMap::new(),
        ));
        let mut environment = fresh_module_environment(&compiled.bytecode, &metadata);
        // Inject each pre-initialized synthetic module's default export into the
        // `*default*` cell before the record is published, so import bindings
        // captured during instantiation resolve to this value. The module's own
        // bytecode is never evaluated (see `start_module`).
        if let Some(value) = &default_export_value {
            if let Some(slot) = compiled
                .bytecode
                .main
                .locals
                .get(js_bytecode::DEFAULT_EXPORT_LOCAL)
            {
                environment.set_local(
                    usize::from(slot),
                    js_runtime::value::Cell::initialized(value.clone(), false),
                );
            }
        }
        graph.modules.push(RuntimeModule {
            realm: identity.realm,
            key: key.to_string(),
            environment,
            compiled,
            metadata,
            dependencies: Default::default(),
            dynamic_dependencies: Default::default(),
            namespace: Some(namespace.clone()),
            namespace_cell: js_runtime::value::Cell::initialized(namespace, false),
            // Every Module Record owns exactly one stable ModuleSource cell.
            // Source-phase imports bind directly to this cell, and two source
            // imports resolving to the same Module Record therefore share
            // cell/value identity (C4).
            module_source_cell: js_runtime::value::Cell::initialized(
                js_vm::builtins::new_module_source(
                    context
                        .realm
                        .borrow()
                        .abstract_module_source_proto
                        .as_ref()
                        .map(|h| Value::object(h.clone())),
                ),
                false,
            ),
            module_source_available: loader.module_source_available(key),
            deferred_namespace: None,
            load_state: ModuleLoadState::Loading,
            // (Evaluation state lives on `ModuleGraph.evaluation_status`,
            // appended below in lockstep with this `modules.push` so the index
            // stays parallel.)
            pending_async_dependencies: 0,
            async_parent_modules: Vec::new(),
            async_evaluation_order: None,
            cycle_root: None,
            evaluation_value: None,
            default_export_value,
            dynamic_import_waiters: Vec::new(),
            module_type: identity.module_type,
        });
        graph
            .evaluation_status
            .borrow_mut()
            .push(ModuleEvaluationState::unlinked());

        // Recursively load every static request (all phases — Eval, Source, and
        // Defer). A failure here FAILS this record transactionally: the record is
        // already published (`by_key` + `modules.push`) as `Loading`, so it is
        // flipped to `Failed(cached)` and the same error propagates — a repeated
        // identical request reproduces the failure instead of being mis-resolved
        // as a clean hit. Dynamic preloads (below) catch their own errors and
        // never fail this record.
        let static_outcome: Result<(), EngineError> = (|| {
            for request in requests {
                // Validate the importer's attribute selection (C2) before
                // resolving the dependency. Unsupported types surface as link
                // errors.
                let dep_module_type = request.resolve_module_type().map_err(|message| {
                    EngineError::Module(ModuleError::Link {
                        module: key.to_string(),
                        message,
                    })
                })?;
                let resolved =
                    loader
                        .resolve(Some(key), &request.specifier)
                        .map_err(|message| {
                            EngineError::Module(ModuleError::Resolve {
                                referrer: Some(key.to_string()),
                                specifier: request.specifier.clone(),
                                message,
                            })
                        })?;
                let dep_identity = ModuleIdentity::new(resolved, dep_module_type)
                    .in_realm(identity.realm);
                let dependency = self.load_module_graph(loader, &dep_identity, graph)?;
                graph.modules[index]
                    .dependencies
                    .insert(request, dependency);
            }
            Ok(())
        })();
        if let Err(error) = static_outcome {
            let cached = match &error {
                EngineError::Module(module_error) => module_error.clone(),
                // Non-module failures (e.g. a compile error surfacing through a
                // dependency) are normalized to a Link error for caching so the
                // repeated request still reproduces a deterministic failure.
                other => ModuleError::Link {
                    module: key.to_string(),
                    message: other.to_string(),
                },
            };
            graph.modules[index].load_state = ModuleLoadState::Failed(cached);
            return Err(error);
        }
        for request in dynamic_requests {
            // Each dynamic-import `ModuleRequest` (specifier + phase + literal
            // attributes from `import(src, { with: { ... } })`) is preloaded as
            // the correct TYPED record (JSON/text/JS). Resolutions are pushed in
            // source order so the per-request index carried by the `DynamicImport`
            // opcode aligns with this Vec — keeping two imports of the same
            // specifier with different attributes distinct, and sharing a record
            // with any static import of the same canonical URL + type.
            let entry = RequestEntry {
                specifier: request.specifier.clone(),
                phase: request.phase,
                attributes: request.attributes.clone(),
            };
            let module_type =
                match entry.resolve_module_type() {
                    Ok(module_type) => module_type,
                    Err(message) => {
                        graph.modules[index].dynamic_dependencies.push(
                            DynamicResolution::Unresolved(js_vm::DynamicImportError::Type(message)),
                        );
                        continue;
                    }
                };
            let resolution = match loader.resolve(Some(key), &request.specifier) {
                Ok(resolved) => {
                    let dyn_identity = ModuleIdentity::new(resolved, module_type)
                        .in_realm(identity.realm);
                    match self.load_module_graph(loader, &dyn_identity, graph) {
                        Ok(dependency) => DynamicResolution::Resolved(dependency),
                        Err(error) => DynamicResolution::Unresolved(dynamic_import_error(error)),
                    }
                }
                Err(message) => {
                    DynamicResolution::Unresolved(js_vm::DynamicImportError::Type(message))
                }
            };
            graph.modules[index].dynamic_dependencies.push(resolution);
        }
        // The record is fully loaded: source parsed, every requested dependency
        // (including defer and dynamic preloads) recursively resolved. A partial
        // record (a transitive load failed mid-recursion) was flipped to `Failed`
        // above and returned early; only a fully loaded record reaches here.
        graph.modules[index].load_state = ModuleLoadState::Loaded;
        Ok(index)
    }

    /// Install host hooks for a realm that evaluates the upstream Test262
    /// JavaScript helpers itself.
    pub fn install_test262_host(&mut self, async_test: bool) {
        let mut realm = self.ctx.realm.borrow_mut();
        realm.test262_done_called = false;
        realm.test262_done_error = None;
        js_vm::builtins::install_test262_host(&mut realm, async_test);
        if self.persistent.borrow().agent.is_some() && realm.intrinsics_initialized {
            js_vm::builtins::install_agent(&realm);
        }
    }

    /// Install the test262 harness globals (`assert`, `Test262Error`, `$DONE`)
    /// into this engine's realm. Persist for the life of the engine (the realm
    /// is shared across `execute` calls). Idempotent.
    pub fn install_test262_harness(&mut self) {
        let mut realm = self.ctx.realm.borrow_mut();
        realm.test262_done_called = false;
        realm.test262_done_error = None;
        js_vm::builtins::install_test262_harness(&mut realm);
        if self.persistent.borrow().agent.is_some() && realm.intrinsics_initialized {
            js_vm::builtins::install_agent(&realm);
        }
    }

    /// Opt into Test262's multi-agent host. The ordinary embedding API
    /// starts no worker threads and disallows blocking waits by default.
    pub fn install_test262_agents(&mut self, can_block: bool, async_test: bool) {
        let config = self.config.clone();
        let agent = js_vm::agent::Agent::new(async_test, move |source, agent| {
            let mut child = Engine::new(config.clone());
            child.install_test262_harness();
            child.attach_agent(agent, true);
            child.run(&source).map(|_| ()).map_err(|e| e.to_string())
        });
        self.attach_agent(agent, can_block);
    }

    fn attach_agent(&mut self, agent: js_vm::agent::Agent, can_block: bool) {
        if self.ctx.realm.borrow().intrinsics_initialized {
            js_vm::builtins::install_agent(&self.ctx.realm.borrow());
        }
        let mut state = self.persistent.borrow_mut();
        state.can_block = can_block;
        state.agent = Some(Rc::new(RefCell::new(agent)));
    }

    pub fn install_test262_regexp_utils(&mut self) {
        js_vm::builtins::install_test262_regexp_utils(&mut self.ctx.realm.borrow_mut());
    }

    /// Whether `$DONE` was observed in this engine's dedicated Test262 realm.
    pub fn test262_done_called(&self) -> bool {
        self.ctx.realm.borrow().test262_done_called
    }

    /// The failure value passed to `$DONE`, if any. When present, the test must
    /// be classified as failed regardless of the top-level completion value,
    /// because the throw is swallowed by the surrounding Promise reaction.
    pub fn test262_done_error(&self) -> Option<Value> {
        self.ctx.realm.borrow().test262_done_error.clone()
    }

    /// Parse + compile + execute with the same failure taxonomy as [`Self::run`].
    pub fn execute(&mut self, src: &str) -> ExecutionOutcome {
        match self.run(src) {
            Ok(result) => ExecutionOutcome::Completed(result.value),
            Err(error) => ExecutionOutcome::Failed(error),
        }
    }

    pub fn execute_named(
        &mut self,
        name: impl Into<String>,
        src: &str,
        kind: ProgramKind,
    ) -> ExecutionOutcome {
        match self.run_named(name, src, kind) {
            Ok(result) => ExecutionOutcome::Completed(result.value),
            Err(error) => ExecutionOutcome::Failed(error),
        }
    }

    pub fn execute_script_with_loader(
        &mut self,
        name: impl Into<String>,
        src: &str,
        loader: &dyn ModuleLoader,
    ) -> ExecutionOutcome {
        match self.run_script_with_loader(name, src, loader) {
            Ok(result) => ExecutionOutcome::Completed(result.value),
            Err(error) => ExecutionOutcome::Failed(error),
        }
    }

    fn ctx_realm_clone(&self) -> RealmContext {
        // Each run gets its own interpreter + realm view. The realm itself is
        // shared via Rc inside RealmContext; cloning the context shares the
        // realm (and therefore its RealmId — never reallocated).
        self.ctx.clone()
    }

    fn run_vm(&self, compiled: &CompiledModule) -> Result<Value, EngineError> {
        self.new_interpreter()
            .run_module_report(compiled.bytecode.clone())
            .map_err(EngineError::from)
    }

    /// Compile a classic script to relocatable object bytes without evaluating it.
    #[cfg(feature = "aot")]
    pub fn compile_aot(&self, name: impl Into<String>, src: &str) -> Result<Vec<u8>, EngineError> {
        let compiled = self
            .compile_named(name, src, ProgramKind::Script)
            .map_err(EngineError::Compile)?;
        self.emit_object(&compiled)
    }

    /// Bundle an ES module and the JavaScript dependencies discovered by
    /// the loader. Graph loading compiles sources without evaluating them.
    #[cfg(feature = "aot")]
    pub fn compile_module_aot(
        &self,
        entry: &str,
        loader: &dyn ModuleLoader,
    ) -> Result<Vec<u8>, EngineError> {
        let key = loader.resolve(None, entry).map_err(|message| {
            EngineError::Module(ModuleError::Resolve {
                referrer: None,
                specifier: entry.into(),
                message,
            })
        })?;
        let mut graph = ModuleGraph::default();
        let root = self.load_module_graph(
            loader,
            &ModuleIdentity::new(key, ModuleType::JavaScript),
            &mut graph,
        )?;
        if graph
            .modules
            .iter()
            .any(|m| m.module_type != ModuleType::JavaScript)
        {
            return Err(EngineError::Module(ModuleError::Unsupported {
                module: entry.into(),
                feature: "AOT bundles require JavaScript sources".into(),
            }));
        }
        let modules: Vec<_> = graph
            .modules
            .iter()
            .map(|m| {
                let mut resolutions = std::collections::BTreeMap::new();
                for (req, idx) in &m.dependencies {
                    resolutions.insert(req.specifier.clone(), graph.modules[*idx].key.clone());
                }
                for (req, result) in m
                    .metadata
                    .dynamic_requests
                    .iter()
                    .zip(&m.dynamic_dependencies)
                {
                    if let DynamicResolution::Resolved(idx) = result {
                        resolutions.insert(req.specifier.clone(), graph.modules[*idx].key.clone());
                    }
                }
                js_codegen::aot::BundleEntry {
                    bytecode: m.compiled.bytecode.as_ref(),
                    resolutions,
                }
            })
            .collect();
        // Resolve direct named imports only. A live export can change
        // during execution, so this supplies hints for guarded codegen.
        let mut hints = Vec::new();
        for (caller,m) in graph.modules.iter().enumerate() {
            for import in &m.metadata.imports {
                let ImportedName::Name(name)=&import.imported else {continue};
                let Some(&target)=m.dependencies.get(&import.request) else {continue};
                let dep=&graph.modules[target];
                let Some(slot)=dep.metadata.exports.iter().find_map(|e|match e{
                    ExportEntry::Local{exported,local_slot} if exported==name=>Some(*local_slot),
                    _=>None,
                }) else {continue};
                if let Some((_,id))=dep.compiled.bytecode.module_function_initializers.iter().find(|(local,_)|*local as usize==slot){
                    hints.push(js_codegen::aot::ImportedFunction{
                        caller,local:import.local_slot,target,index:*id,
                    });
                }
            }
        }
        js_codegen::AotCompiler::new(self.aot_target())
            .compile_linked(&modules,&hints)
            .and_then(js_codegen::ObjectArtifact::finish)
            .map_err(|err| self.compilation_fault(&graph.modules[root].compiled, err))
    }

    /// Emit an object from a previously compiled script or single module.
    #[cfg(feature = "aot")]
    pub fn emit_object(&self, compiled: &CompiledModule) -> Result<Vec<u8>, EngineError> {
        js_codegen::AotCompiler::new(self.aot_target())
            .compile(&compiled.bytecode)
            .and_then(js_codegen::ObjectArtifact::finish)
            .map_err(|err| self.compilation_fault(compiled, err))
    }

    /// The configured object target, defaulting to this host's triple.
    #[cfg(feature = "aot")]
    pub fn aot_target(&self) -> String {
        self.config
            .target_triple
            .clone()
            .unwrap_or_else(js_codegen::isa::host_triple)
    }

    #[cfg(feature = "aot")]
    fn compilation_fault(
        &self,
        compiled: &CompiledModule,
        error: js_codegen::CompileError,
    ) -> EngineError {
        let message = format!("AOT: {error}");
        if let js_codegen::CompileError::Lowering(err) = &error {
            if let Some(site) = err.site() {
                return EngineError::Fault(js_vm::EngineFault::new(
                    message,
                    Some(compiled.source.clone()),
                    vec![js_vm::RuntimeFrame {
                        function: site.function.clone(),
                        span: site.span,
                        source: Some(compiled.source.clone()),
                    }],
                ));
            }
        }
        self.backend_fault(compiled, message)
    }

    fn backend_fault(&self, compiled: &CompiledModule, message: impl Into<String>) -> EngineError {
        let span = compiled.bytecode.main.span;
        EngineError::Fault(js_vm::EngineFault::new(
            message,
            Some(compiled.source.clone()),
            vec![js_vm::RuntimeFrame {
                function: compiled.bytecode.main.name.clone(),
                span,
                source: Some(compiled.source.clone()),
            }],
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_empty_script() {
        let mut engine = Engine::default_interpreter();
        let result = engine.run("").expect("empty script runs");
        assert!(result.value.is_undefined());
    }
}
