//! The end-to-end pipeline: source → AST → bytecode → (interpret | JIT | AOT).

use crate::config::{EngineConfig, ExecutionMode};
use crate::module::{
    analyze_module, fresh_module_environment, synthetic_text_module_source, CompiledModule,
    DynamicDeferredWaiter, DynamicResolution, ExportEntry, ImportedName, ModuleError,
    ModuleEvaluationState, ModuleGraph, ModuleIdentity, ModuleLoadState, ModuleLoader,
    ModuleStatus, ModuleType, RequestEntry, RuntimeModule, SYNTHETIC_JSON_MODULE_SOURCE,
};
use js_diagnostics::DiagnosticReport;
use js_runtime::context::RealmContext;
use js_runtime::value::Value;
use js_syntax::{ProgramKind, SourceMap};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::rc::Rc;
use std::sync::Arc;

/// Snapshot every GC value the [`ModuleGraph`] holds OUTSIDE the interpreter:
/// namespace shells and deferred namespaces, per-module identity/source cells,
/// environment cells, evaluation and default-export values, and the
/// dynamic-import waiter promises. The graph is plain Rust state — invisible
/// to the interpreter's precise GC roots — so the engine installs this
/// snapshot as host roots ([`js_vm::Interpreter::install_host_roots`]) before
/// every round of bytecode execution. Without it a minor GC that fires while
/// such a value is reachable only through the graph collects a LIVE object:
/// the payload's inner allocations are freed and later reused, and reads
/// through the stale handle return subtly corrupted data (observed as flaky
/// module-namespace `@@toStringTag` lookups in the test262
/// `dynamic-import/namespace` suite).
fn module_graph_gc_roots(
    graph: &ModuleGraph,
) -> (Vec<Value>, Vec<js_runtime::value::Cell>) {
    let mut values = Vec::new();
    let mut cells = Vec::new();
    for module in &graph.modules {
        if let Some(namespace) = &module.namespace {
            values.push(namespace.clone());
        }
        if let Some(namespace) = &module.deferred_namespace {
            values.push(namespace.clone());
        }
        if let Some(value) = &module.evaluation_value {
            values.push(value.clone());
        }
        if let Some(value) = &module.default_export_value {
            values.push(value.clone());
        }
        cells.push(module.namespace_cell.clone());
        cells.push(module.module_source_cell.clone());
        cells.extend(module.environment.cells().iter().cloned());
        values.extend(
            module
                .dynamic_import_waiters
                .iter()
                .map(|promise| Value::object(promise.clone())),
        );
    }
    for waiter in &graph.dynamic_deferred_waiters {
        values.push(Value::object(waiter.promise.clone()));
    }
    (values, cells)
}

/// Opaque native artifact produced by the JIT/AOT backends.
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
    config: EngineConfig,
    ctx: RealmContext,
    sources: RefCell<SourceMap>,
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
        Engine {
            config,
            ctx: RealmContext::fresh(realm_id),
            sources: RefCell::new(SourceMap::new()),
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

    fn new_interpreter(&self) -> js_vm::Interpreter {
        let mut interpreter =
            js_vm::Interpreter::new(self.ctx_realm_clone(), self.persistent.clone());
        interpreter.set_max_steps(self.config.max_steps);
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
        let source = self.sources.borrow_mut().add(name, Arc::<str>::from(src));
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
        let compiled = self
            .compile_named(name, src, kind)
            .map_err(EngineError::Compile)?;
        let value = match self.config.mode {
            ExecutionMode::Interpret | ExecutionMode::AstWalk => {
                let mut interp = self.new_interpreter();
                interp
                    .run_module_report(compiled.bytecode.clone())
                    .map_err(EngineError::from)?
            }
            ExecutionMode::Jit => self.run_jit(&compiled)?,
            ExecutionMode::Aot => {
                self.run_aot(&compiled)?;
                Value::undefined()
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
        if !matches!(
            self.config.mode,
            ExecutionMode::Interpret | ExecutionMode::AstWalk
        ) {
            return Err(EngineError::Module(ModuleError::Unsupported {
                module: "<script>".into(),
                feature: "host-backed dynamic import requires the interpreter backend".into(),
            }));
        }

        let name = name.into();
        let compiled = self
            .compile_named(name.clone(), src, ProgramKind::Script)
            .map_err(EngineError::Compile)?;
        let mut interpreter = self.new_interpreter();
        let mut graph = ModuleGraph::default();
        let mut script_resolutions =
            Vec::with_capacity(compiled.bytecode.dynamic_import_requests.len());
        for request in &compiled.bytecode.dynamic_import_requests {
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
            .run_module_report(compiled.bytecode.clone())
            .map_err(EngineError::from)?;
        let mut pending = interpreter.take_dynamic_import_requests();
        self.resolve_dynamic_import_requests(Some(&name), loader, &mut graph, &mut pending);
        let (mut owners, mut code_ids, mut module_instance_ids) =
            self.prepare_module_graph(&mut graph, &mut interpreter, None)?;
        loop {
            interpreter.enqueue_dynamic_import_requests(pending);
            let needs_host = {
                let bytecodes: Vec<_> = owners.iter().map(|module| &*module.bytecode).collect();
                ModuleEvaluator::new(&mut graph, &bytecodes, &code_ids, &mut interpreter)
                    .evaluate_script_imports()?
            };
            if !needs_host {
                break;
            }
            pending = interpreter.take_dynamic_import_requests();
            self.resolve_dynamic_import_requests(Some(&name), loader, &mut graph, &mut pending);
            self.extend_prepared_module_graph(
                &mut graph,
                &mut interpreter,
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
                                &ModuleIdentity::new(resolved, module_type),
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
        if !matches!(
            self.config.mode,
            ExecutionMode::Interpret | ExecutionMode::AstWalk
        ) {
            return Err(EngineError::Module(ModuleError::Unsupported {
                module: entry.to_string(),
                feature: "module graphs currently require the interpreter backend".into(),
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
        // Create the interpreter before loading the graph: its `Interpreter::new`
        // installs the realm globals and per-realm prototypes on the *shared*
        // realm (`RealmContext.realm` is `Rc<RefCell<Realm>>`), so synthetic
        // modules parsed at load time (JSON) can link their values to the
        // realm's own Array/Object prototypes. The interpreter is configured and
        // driven later, once the graph is linked.
        let mut interpreter = self.new_interpreter();
        let mut graph = ModuleGraph::default();
        let entry_index = self.load_module_graph(loader, &entry_identity, &mut graph)?;
        let (mut owners, mut code_ids, mut module_instance_ids) =
            self.prepare_module_graph(&mut graph, &mut interpreter, Some(entry_index))?;
        {
            let bytecodes: Vec<_> = owners.iter().map(|module| &*module.bytecode).collect();
            ModuleEvaluator::new(&mut graph, &bytecodes, &code_ids, &mut interpreter)
                .inner_evaluation(entry_index)?;
        }
        loop {
            let needs_host = {
                let bytecodes: Vec<_> = owners.iter().map(|module| &*module.bytecode).collect();
                ModuleEvaluator::new(&mut graph, &bytecodes, &code_ids, &mut interpreter)
                    .drive_until_idle(Some(entry_index))?
            };
            if !needs_host {
                break;
            }
            let mut pending = interpreter.take_dynamic_import_requests();
            self.resolve_dynamic_import_requests(None, loader, &mut graph, &mut pending);
            self.extend_prepared_module_graph(
                &mut graph,
                &mut interpreter,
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
        interpreter.configure_module_instances(module_instance_ids.clone());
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
        let key = identity.canonical_url.as_str();
        let source_text = loader.load(key).map_err(|message| {
            EngineError::Module(ModuleError::Load {
                module: key.to_string(),
                message,
            })
        })?;
        // Select and validate the module type up-front (C2). An unsupported
        // `type` attribute becomes a structured link error rather than letting
        // the wrong parser goal run on the source.
        let mut default_export_value: Option<Value> = None;
        let module_text: String = match identity.module_type {
            ModuleType::JavaScript => source_text.to_string(),
            ModuleType::Json => {
                // `ParseJSONModule`: the default export is the value of parsing
                // the source with the engine's intrinsic JSON parser at load
                // time — never a realm-global `JSON.parse` lookup a dependency
                // could have mutated before this module evaluates. Invalid JSON
                // is a link error. The realm's own prototypes are linked onto
                // arrays/objects in the result. The interpreter created in
                // `run_module` has already installed the per-realm prototypes on
                // the shared realm, so read them straight off `ctx.realm`.
                let (array_proto, object_proto) = {
                    let realm = self.ctx.realm.borrow();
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
                SYNTHETIC_JSON_MODULE_SOURCE.to_string()
            }
            ModuleType::Text => synthetic_text_module_source(&source_text),
        };
        let compiled = Rc::new(
            self.compile_named(key, &module_text, ProgramKind::Module)
                .map_err(EngineError::Compile)?,
        );
        let metadata = analyze_module(&compiled).map_err(EngineError::Module)?;
        let requests = metadata.requests.clone();
        let dynamic_requests = metadata.dynamic_requests.clone();
        let index = graph.modules.len();
        graph.by_key.insert(identity.clone(), index);
        let namespace = Value::object(js_runtime::object::ObjectData::module_namespace(
            BTreeMap::new(),
        ));
        let mut environment = fresh_module_environment(&compiled.bytecode, &metadata);
        // Inject a synthetic JSON module's pre-parsed default export into the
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
                    self.ctx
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
                let dep_identity = ModuleIdentity::new(resolved, dep_module_type);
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
                    let dyn_identity = ModuleIdentity::new(resolved, module_type);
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

    /// Install the test262 harness globals (`assert`, `Test262Error`, `$DONE`)
    /// into this engine's realm. Persist for the life of the engine (the realm
    /// is shared across `execute` calls). Idempotent.
    pub fn install_test262_harness(&mut self) {
        let mut realm = self.ctx.realm.borrow_mut();
        realm.test262_done_called = false;
        realm.test262_done_error = None;
        js_vm::builtins::install_test262_harness(&mut realm);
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

    fn run_jit(&self, compiled: &CompiledModule) -> Result<Value, EngineError> {
        #[cfg(feature = "jit")]
        {
            let compiler = js_codegen::JitCompiler::for_host();
            let _jit = compiler
                .compile(&compiled.bytecode)
                .map_err(|e| self.backend_fault(compiled, format!("{e:?}")))?;
            // TODO: invoke the native entry for `<main>` with a runtime trampoline.
            return Ok(Value::undefined());
        }
        #[cfg(not(feature = "jit"))]
        Err(self.backend_fault(
            compiled,
            "JIT backend not enabled (rebuild with `--features jit`)",
        ))
    }

    fn run_aot(&self, compiled: &CompiledModule) -> Result<(), EngineError> {
        #[cfg(feature = "aot")]
        {
            let triple = self
                .config
                .target_triple
                .clone()
                .unwrap_or_else(|| std::env::consts::ARCH.to_string());
            let compiler = js_codegen::AotCompiler::new(triple);
            let artifact = compiler
                .compile(&compiled.bytecode)
                .map_err(|e| self.backend_fault(compiled, format!("{e:?}")))?;
            let _bytes = artifact
                .finish()
                .map_err(|e| self.backend_fault(compiled, format!("{e:?}")))?;
            return Ok(());
        }
        #[cfg(not(feature = "aot"))]
        {
            Err(self.backend_fault(
                compiled,
                "AOT backend not enabled (rebuild with `--features aot`)",
            ))
        }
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

fn instantiate_module_functions_from(
    interpreter: &js_vm::Interpreter,
    graph: &mut ModuleGraph,
    code_ids: &[js_runtime::code::CodeId],
    module_instance_ids: &[js_runtime::code::ModuleInstanceId],
    first: usize,
) -> Result<(), EngineError> {
    for module_index in first..graph.modules.len() {
        if graph.status(module_index) != ModuleStatus::Linked {
            continue;
        }
        let module = &mut graph.modules[module_index];
        for &(slot, function_id) in &module.compiled.bytecode.module_function_initializers {
            let value = interpreter
                .instantiate_module_function(
                    &module.compiled.bytecode,
                    module_index,
                    function_id,
                    module.environment.cells(),
                    code_ids[module_index],
                    Some(module_instance_ids[module_index]),
                )
                .map_err(|message| {
                    EngineError::Module(ModuleError::Link {
                        module: module.key.clone(),
                        message,
                    })
                })?;
            // Hoisted module-level NAMED function declarations are `var`-flavored
            // slots (already-initialized mutable cells): assign via SetMutable.
            // A `*default*` export of an anonymous function/class is a
            // `let`-flavored slot (TDZ until this initializer runs):
            // InitializeBinding. Route through the matching cell method so both
            // kinds link cleanly under the block-aware slot model.
            let binding = module.environment.binding(usize::from(slot));
            let kind = module
                .compiled
                .bytecode
                .main
                .locals
                .kinds()
                .get(usize::from(slot))
                .copied()
                .unwrap_or(js_bytecode::local::BindingKind::Var);
            let result = if matches!(
                kind,
                js_bytecode::local::BindingKind::Let | js_bytecode::local::BindingKind::Const
            ) {
                binding.initialize(value)
            } else {
                binding.set(value)
            };
            result.map_err(|_| {
                EngineError::Module(ModuleError::Link {
                    module: module.key.clone(),
                    message: format!("cannot initialize function slot {slot}"),
                })
            })?;
        }
    }
    Ok(())
}

fn link_module(graph: &mut ModuleGraph, index: usize) -> Result<(), ModuleError> {
    match graph.status(index) {
        ModuleStatus::Linked
        | ModuleStatus::Evaluating
        | ModuleStatus::EvaluatingAsync
        | ModuleStatus::Evaluated => return Ok(()),
        ModuleStatus::Linking => return Ok(()),
        ModuleStatus::Errored => {
            return Err(ModuleError::Link {
                module: graph.modules[index].key.clone(),
                message: "module is already in an errored state".into(),
            })
        }
        ModuleStatus::Unlinked => {}
    }
    graph.set_status(index, ModuleStatus::Linking);

    let dependency_order: Vec<_> = graph.modules[index]
        .metadata
        .requests
        .iter()
        .filter_map(|request| graph.modules[index].dependencies.get(request).copied())
        .collect();
    for dependency in dependency_order {
        if let Err(error) = link_module(graph, dependency) {
            graph.set_status(index, ModuleStatus::Errored);
            return Err(error);
        }
    }

    let imports = graph.modules[index].metadata.imports.clone();
    let mut bindings = Vec::with_capacity(imports.len());
    for import in imports {
        let dependency = *graph.modules[index]
            .dependencies
            .get(&import.request)
            .ok_or_else(|| ModuleError::Link {
                module: graph.modules[index].key.clone(),
                message: format!("request {} was not loaded", import.request.describe()),
            })?;
        let cell = match import.imported {
            ImportedName::Name(name) => {
                resolve_export(graph, dependency, &name, &mut HashSet::new())?.ok_or_else(|| {
                    ModuleError::Link {
                        module: graph.modules[index].key.clone(),
                        message: format!(
                            "module `{}` ({:?}) does not export `{name}`",
                            graph.modules[dependency].key, graph.modules[dependency].module_type
                        ),
                    }
                })?
            }
            // Source-phase import (C4): bind the local immutable import slot
            // directly to the TARGET module's `module_source_cell`. Two source
            // imports resolving to the same Module Record therefore observe
            // cell identity (required for unambiguous star re-export).
            ImportedName::Source => graph.modules[dependency].module_source_cell.clone(),
            ImportedName::Namespace => {
                if import.phase == js_syntax::ImportPhase::Defer {
                    let namespace = module_namespace_deferred(graph, dependency)?;
                    js_runtime::value::Cell::initialized(namespace, false)
                } else {
                    let _ = module_namespace(graph, dependency)?;
                    graph.modules[dependency].namespace_cell.clone()
                }
            }
        };
        bindings.push((import.local_slot, cell));
    }
    for (slot, cell) in bindings {
        graph.modules[index]
            .environment
            .create_import_binding(slot, cell);
    }
    // ModuleDeclarationInstantiation validates every indirect export even when
    // no importer happens to request it.
    let indirect_exports: Vec<String> = graph.modules[index]
        .metadata
        .exports
        .iter()
        .filter_map(|export| match export {
            ExportEntry::Indirect { exported, .. } => Some(exported.clone()),
            _ => None,
        })
        .collect();
    for exported in indirect_exports {
        if resolve_export(graph, index, &exported, &mut HashSet::new())?.is_none() {
            graph.set_status(index, ModuleStatus::Errored);
            return Err(ModuleError::Link {
                module: graph.modules[index].key.clone(),
                message: format!("indirect export `{exported}` cannot be resolved"),
            });
        }
    }
    graph.set_status(index, ModuleStatus::Linked);
    Ok(())
}

/// If `cell` is (or indirectly points at) some runtime module's
/// `module_source_cell`, return that source cell. This is the cell-identity
/// test that lets a source-phase re-export (`import source x; export { x };`)
/// resolve to the underlying ModuleSource. [`Cell::ptr_eq`] already recurses
/// through indirect import cells, so a local binding created via
/// `create_import_binding(slot, target.module_source_cell)` is recognised here.
fn find_module_source_cell(
    graph: &ModuleGraph,
    cell: &js_runtime::value::Cell,
) -> Option<js_runtime::value::Cell> {
    for module in &graph.modules {
        if js_runtime::value::Cell::ptr_eq(cell, &module.module_source_cell) {
            return Some(module.module_source_cell.clone());
        }
    }
    None
}

fn resolve_export(
    graph: &ModuleGraph,
    index: usize,
    name: &str,
    resolve_set: &mut HashSet<(usize, String)>,
) -> Result<Option<js_runtime::value::Cell>, ModuleError> {
    if !resolve_set.insert((index, name.to_string())) {
        return Ok(None);
    }
    let module = &graph.modules[index];
    for export in &module.metadata.exports {
        match export {
            ExportEntry::Local {
                exported,
                local_slot,
            } if exported == name => {
                let local_cell = module.environment.binding(*local_slot);
                // Source-phase re-export (C4): `import source x from "...";
                // export { x };` reclassifies into an indirect ExportEntry
                // whose [[BindingName]] is ~source~. We detect it by cell
                // identity — the local binding was created as an immutable
                // import of the target's `module_source_cell`. Resolving the
                // re-export therefore returns that shared source cell, which is
                // what makes `ns.x` and named re-imports observe the
                // ModuleSource and what lets two star exports of the same
                // source binding agree (unambiguous).
                if let Some(source_cell) = find_module_source_cell(graph, &local_cell) {
                    return Ok(Some(source_cell));
                }
                return Ok(Some(local_cell));
            }
            ExportEntry::Indirect {
                exported,
                request,
                imported,
            } if exported == name => {
                let dependency = module.dependencies[request];
                return resolve_export(graph, dependency, imported, resolve_set);
            }
            ExportEntry::Namespace { exported, request } if exported == name => {
                let dependency = module.dependencies[request];
                return Ok(Some(graph.modules[dependency].namespace_cell.clone()));
            }
            _ => {}
        }
    }
    if name == "default" {
        return Ok(None);
    }
    let mut star_resolution = None;
    for export in &module.metadata.exports {
        let ExportEntry::Star { request } = export else {
            continue;
        };
        let dependency = module.dependencies[request];
        if let Some(cell) = resolve_export(graph, dependency, name, resolve_set)? {
            if let Some(previous) = &star_resolution {
                if !js_runtime::value::Cell::ptr_eq(previous, &cell) {
                    return Err(ModuleError::Link {
                        module: module.key.clone(),
                        message: format!("export `{name}` is ambiguous across star exports"),
                    });
                }
            } else {
                star_resolution = Some(cell);
            }
        }
    }
    Ok(star_resolution)
}

fn module_namespace(graph: &mut ModuleGraph, index: usize) -> Result<Value, ModuleError> {
    if let Some(namespace) = &graph.modules[index].namespace {
        return Ok(namespace.clone());
    }
    let namespace = build_module_namespace(graph, index, None)?;
    graph.modules[index].namespace = Some(namespace.clone());
    Ok(namespace)
}

fn module_namespace_deferred(graph: &mut ModuleGraph, index: usize) -> Result<Value, ModuleError> {
    if let Some(namespace) = &graph.modules[index].deferred_namespace {
        return Ok(namespace.clone());
    }
    // Static defer bindings create their namespace shell before the graph-wide
    // materialization pass. A dynamic `import.defer()` may create it after that
    // pass, so build the live export map immediately instead of returning a
    // permanently-empty late shell.
    let namespace = build_module_namespace(graph, index, Some(index))?;
    graph.modules[index].deferred_namespace = Some(namespace.clone());
    Ok(namespace)
}

fn build_module_namespace(
    graph: &ModuleGraph,
    index: usize,
    deferred_module: Option<usize>,
) -> Result<Value, ModuleError> {
    let mut names = HashSet::new();
    collect_export_names(graph, index, &mut HashSet::new(), &mut names);
    let mut exports = BTreeMap::new();
    for name in names {
        match resolve_export(graph, index, &name, &mut HashSet::new()) {
            Ok(Some(cell)) => {
                exports.insert(name, cell);
            }
            Ok(None) | Err(ModuleError::Link { .. }) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(Value::object(
        js_runtime::object::ObjectData::module_namespace_with_deferred(exports, deferred_module),
    ))
}

fn materialize_namespaces_from(graph: &mut ModuleGraph, first: usize) -> Result<(), EngineError> {
    for index in first..graph.modules.len() {
        if graph.status(index) != ModuleStatus::Linked {
            continue;
        }
        let built = build_module_namespace(graph, index, None).map_err(EngineError::Module)?;
        let exports = match built.data() {
            js_runtime::value::ValueData::Object(object) => {
                object.borrow().module_namespace.clone().unwrap_or_default()
            }
            _ => unreachable!(),
        };
        for namespace in [
            graph.modules[index].namespace.as_ref(),
            graph.modules[index].deferred_namespace.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            if let js_runtime::value::ValueData::Object(object) = namespace.data() {
                object.borrow_mut().module_namespace = Some(exports.clone());
            }
        }
    }
    Ok(())
}

fn collect_export_names(
    graph: &ModuleGraph,
    index: usize,
    visited: &mut HashSet<usize>,
    names: &mut HashSet<String>,
) {
    if !visited.insert(index) {
        return;
    }
    for export in &graph.modules[index].metadata.exports {
        match export {
            ExportEntry::Local { exported, .. }
            | ExportEntry::Indirect { exported, .. }
            | ExportEntry::Namespace { exported, .. } => {
                names.insert(exported.clone());
            }
            ExportEntry::Star { request } => {
                let dependency = graph.modules[index].dependencies[request];
                let mut star_names = HashSet::new();
                collect_export_names(graph, dependency, visited, &mut star_names);
                names.extend(star_names.into_iter().filter(|name| name != "default"));
            }
        }
    }
}

struct ModuleEvaluator<'a, 'b> {
    graph: &'a mut ModuleGraph,
    bytecodes: &'b [&'b js_bytecode::BytecodeModule],
    code_ids: &'b [js_runtime::code::CodeId],
    interpreter: &'a mut js_vm::Interpreter,
    next_async_order: u64,
    evaluation_stack: Vec<usize>,
}

impl<'a, 'b> ModuleEvaluator<'a, 'b> {
    fn new(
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
    fn evaluate_script_imports(&mut self) -> Result<bool, EngineError> {
        self.drive_until_idle(None)
    }

    /// Refresh the interpreter's host roots from the current graph state.
    /// Called before every round of interpreter-driven bytecode execution:
    /// values created or moved into the graph since the last sync (fresh
    /// namespaces, pushed waiters, evaluation values) must become precise
    /// roots before any opcode boundary can trigger a GC.
    fn sync_graph_roots(&mut self) {
        let (values, cells) = module_graph_gc_roots(self.graph);
        self.interpreter.install_host_roots(values, cells);
    }

    /// Returns true when a Script emitted a runtime-specifier request that the
    /// outer host must resolve and append to the graph before driving resumes.
    fn drive_until_idle(&mut self, entry: Option<usize>) -> Result<bool, EngineError> {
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

    fn process_dynamic_imports(&mut self) -> Result<bool, EngineError> {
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
            match self.graph.status(target) {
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
                    let reason = self.graph.cached_error(target).unwrap_or_else(|| {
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
                    self.graph.modules[target]
                        .dynamic_import_waiters
                        .push(request.promise);
                    // Same as the defer arm: the freshly parked promise (and
                    // any namespace built by inner_evaluation's completion
                    // cascade) must be rooted before bytecode runs.
                    self.sync_graph_roots();
                    if self.graph.status(target) == ModuleStatus::Linked {
                        if let Err(error) = self.inner_evaluation(target) {
                            self.fail_module(target, error)?;
                        }
                    }
                }
            }
        }
        Ok(progressed)
    }

    fn process_dynamic_deferred_waiters(&mut self) -> Result<bool, EngineError> {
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

    fn fail_module(&mut self, index: usize, error: EngineError) -> Result<(), EngineError> {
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
    fn reject_async_module_and_parents(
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
        for promise in waiters {
            self.interpreter
                .reject_host_promise(promise, reason.clone());
        }
        let parents = std::mem::take(&mut self.graph.modules[index].async_parent_modules);
        for parent in parents {
            self.reject_async_module_and_parents(parent, reason, visited, observed);
        }
    }

    fn inner_evaluation(&mut self, index: usize) -> Result<(), EngineError> {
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
    fn gather_async_transitive_deps(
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

    fn start_module(&mut self, index: usize) -> Result<(), EngineError> {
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
    fn launch_module(&mut self, index: usize) -> Result<js_vm::ModuleExecution, EngineError> {
        if self.graph.modules[index].module_type == ModuleType::Json
            && self.graph.modules[index].default_export_value.is_some()
        {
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

    fn mark_async(&mut self, index: usize) {
        self.graph.set_status(index, ModuleStatus::EvaluatingAsync);
        if self.graph.modules[index].async_evaluation_order.is_none() {
            self.graph.modules[index].async_evaluation_order = Some(self.next_async_order);
            self.next_async_order += 1;
        }
    }

    fn complete_module(&mut self, index: usize, value: Value) -> Result<(), EngineError> {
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
    fn finish_module(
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

        let namespace = self.graph.modules[index]
            .namespace
            .clone()
            .unwrap_or_else(Value::undefined);
        let waiters = std::mem::take(&mut self.graph.modules[index].dynamic_import_waiters);
        for promise in waiters {
            self.interpreter
                .resolve_host_promise_report(self.bytecodes, index, promise, namespace.clone())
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
