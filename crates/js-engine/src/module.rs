//! The compiled-module abstraction: a single type holding whatever a given
//! [`crate::ExecutionMode`] produced.

use js_bytecode::BytecodeModule;
use js_runtime::value::{Cell, Value};
use js_syntax::ast::pat::{ArrayPatElement, ObjectPatProp, Pat};
use js_syntax::ast::stmt::{Decl, ExportSpec, ImportSpec, ModuleRequest, VarKind};
use js_syntax::{ImportPhase, Program, ProgramItem, SourceFile};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

/// The artifact produced by compiling a source program.
///
/// - Always carries the parsed AST and the bytecode (the universal IR).
/// - JIT entries are retained separately by the engine under their CodeId.
pub struct CompiledModule {
    pub source: Arc<SourceFile>,
    pub program: Program,
    pub bytecode: Rc<BytecodeModule>,
    #[cfg(any(feature = "jit", feature = "aot"))]
    pub native: Option<crate::engine::NativeArtifact>,
}

impl CompiledModule {
    pub fn new(
        source: Arc<SourceFile>,
        program: Program,
        bytecode: BytecodeModule,
    ) -> CompiledModule {
        CompiledModule {
            source,
            program,
            bytecode: Rc::new(bytecode),
            #[cfg(any(feature = "jit", feature = "aot"))]
            native: None,
        }
    }
}

/// Host boundary for resolving and loading ECMAScript modules.
pub trait ModuleLoader {
    /// Resolve `specifier` relative to the canonical `referrer` key. The entry
    /// module is resolved with `referrer == None`.
    fn resolve(&self, referrer: Option<&str>, specifier: &str) -> Result<String, String>;

    /// Load the source text identified by a canonical key returned by
    /// [`Self::resolve`].
    fn load(&self, key: &str) -> Result<Arc<str>, String>;

    /// Read a bytes module without decoding it as JavaScript source. Hosts
    /// backed by strings can use their original UTF-8 representation.
    fn load_bytes(&self, key: &str) -> Result<Vec<u8>, String> {
        self.load(key).map(|s| s.as_bytes().to_vec())
    }

    /// Whether this host module provides a source-phase Module Source value.
    /// Source Text Modules return false; hosts may opt specific synthetic
    /// module records in.
    fn module_source_available(&self, _key: &str) -> bool {
        false
    }
}

/// Deterministic in-memory host used by embedders and module unit tests.
#[derive(Default)]
pub struct MemoryModuleLoader {
    modules: HashMap<String, ModuleSource>,
}

enum ModuleSource {
    Text(Arc<str>),
    Bytes(Arc<[u8]>),
}

impl MemoryModuleLoader {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, key: impl Into<String>, source: impl Into<Arc<str>>) {
        self.modules
            .insert(normalize_key(&key.into()), ModuleSource::Text(source.into()));
    }

    pub fn insert_bytes(&mut self, key: impl Into<String>, bytes: impl Into<Arc<[u8]>>) {
        self.modules
            .insert(normalize_key(&key.into()), ModuleSource::Bytes(bytes.into()));
    }
}

impl ModuleLoader for MemoryModuleLoader {
    fn resolve(&self, referrer: Option<&str>, specifier: &str) -> Result<String, String> {
        let key = if specifier.starts_with("./") || specifier.starts_with("../") {
            let base = referrer
                .and_then(|name| Path::new(name).parent())
                .unwrap_or_else(|| Path::new(""));
            normalize_path(base.join(specifier))
        } else {
            normalize_key(specifier)
        };
        self.modules
            .contains_key(&key)
            .then_some(key.clone())
            .ok_or_else(|| format!("module `{key}` is not registered"))
    }

    fn load(&self, key: &str) -> Result<Arc<str>, String> {
        match self.modules.get(key) {
            Some(ModuleSource::Text(s)) => Ok(s.clone()),
            Some(ModuleSource::Bytes(b)) => std::str::from_utf8(b)
                .map(Arc::from)
                .map_err(|error| format!("cannot decode `{key}`: {error}")),
            None => Err(format!("module `{key}` is not registered")),
        }
    }

    fn load_bytes(&self, key: &str) -> Result<Vec<u8>, String> {
        match self.modules.get(key) {
            Some(ModuleSource::Text(s)) => Ok(s.as_bytes().to_vec()),
            Some(ModuleSource::Bytes(b)) => Ok(b.to_vec()),
            None => Err(format!("module `{key}` is not registered")),
        }
    }
}

/// Filesystem-backed host. Resolution canonicalizes paths, making graph cache
/// identity independent of `.` and `..` spelling.
#[derive(Default)]
pub struct FileModuleLoader;

impl ModuleLoader for FileModuleLoader {
    fn resolve(&self, referrer: Option<&str>, specifier: &str) -> Result<String, String> {
        let path = if let Some(referrer) = referrer {
            Path::new(referrer)
                .parent()
                .unwrap_or_else(|| Path::new(""))
                .join(specifier)
        } else {
            PathBuf::from(specifier)
        };
        std::fs::canonicalize(&path)
            .map(|path| path.display().to_string())
            .map_err(|error| format!("cannot resolve `{}`: {error}", path.display()))
    }

    fn load_bytes(&self, key: &str) -> Result<Vec<u8>, String> {
        std::fs::read(key).map_err(|error| format!("cannot load `{key}`: {error}"))
    }

    fn load(&self, key: &str) -> Result<Arc<str>, String> {
        std::fs::read_to_string(key)
            .map(Arc::<str>::from)
            .map_err(|error| format!("cannot load `{key}`: {error}"))
    }
}

// `ModuleStatus` / `ModuleEvaluationState` are defined in the VM crate
// (`js_vm`) so the interpreter (ReadyForSyncExecution / deferred-namespace
// evaluation) and the engine evaluation driver share ONE source of truth for a
// module's status (and its cached error). Re-exported here for
// `js_engine::ModuleStatus` / `js_engine::ModuleEvaluationState` callers.
pub use js_vm::{ModuleEvaluationState, ModuleStatus};

/// The transactional load state of a Module Record, tracked alongside the
/// graph cache (`ModuleGraph::by_key`) so a request for a module whose load
/// FAILED midway is NOT mistaken for a successfully loaded record on a later
/// identical request.
///
/// `load_module_graph` inserts the cache entry (`by_key`) and pushes the record
/// as soon as the source is parsed, BEFORE recursively loading its requested
/// dependencies. A transitive load failure (e.g. a `import defer` target whose
/// own dependency is missing) therefore leaves a record behind. The three states:
///
/// - [`ModuleLoadState::Loading`] — the record exists but its dependency load is
///   not yet complete. A re-entrant request for the same identity (a true import
///   cycle) reuses this slot and gets `Ok` (the cycle is resolved by the
///   already-pushed record). The link loop does NOT link a `Loading` record.
/// - [`ModuleLoadState::Loaded`] — every requested dependency recursively
///   loaded. The link loop links only these. A repeated request is a clean
///   cache hit (`Ok`).
/// - [`ModuleLoadState::Failed`] — a dependency failed to resolve/load. A
///   repeated request reproduces the SAME failure (`Err`), so two dynamic
///   imports of a partially-loaded module both reject instead of the second one
///   silently resolving to the partial record.
#[derive(Clone, Debug)]
pub(crate) enum ModuleLoadState {
    Loading,
    Loaded,
    Failed(ModuleError),
}

#[derive(Clone, Debug)]
pub enum ModuleError {
    Resolve {
        referrer: Option<String>,
        specifier: String,
        message: String,
    },
    Load {
        module: String,
        message: String,
    },
    Link {
        module: String,
        message: String,
    },
    Unsupported {
        module: String,
        feature: String,
    },
}

impl fmt::Display for ModuleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ModuleError::Resolve {
                referrer,
                specifier,
                message,
            } => write!(
                f,
                "cannot resolve `{specifier}` from `{}`: {message}",
                referrer.as_deref().unwrap_or("<entry>")
            ),
            ModuleError::Load { module, message } => {
                write!(f, "cannot load module `{module}`: {message}")
            }
            ModuleError::Link { module, message } => {
                write!(f, "cannot link module `{module}`: {message}")
            }
            ModuleError::Unsupported { module, feature } => {
                write!(
                    f,
                    "module `{module}` uses unsupported runtime feature: {feature}"
                )
            }
        }
    }
}

impl std::error::Error for ModuleError {}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) struct RequestEntry {
    pub specifier: String,
    pub phase: ImportPhase,
    /// Canonicalized import attributes; source order is not part of request
    /// identity.
    pub attributes: Vec<(String, String)>,
}

impl RequestEntry {
    fn from_request(request: &ModuleRequest) -> Self {
        let mut attributes: Vec<_> = request
            .attributes
            .iter()
            .map(|attribute| (attribute.key.clone(), attribute.value.clone()))
            .collect();
        attributes.sort();
        Self {
            specifier: request.specifier.clone(),
            phase: request.phase,
            attributes,
        }
    }

    pub fn module_type(&self) -> Option<&str> {
        self.attributes
            .iter()
            .find_map(|(key, value)| (key == "type").then_some(value.as_str()))
    }

    /// Render the request for diagnostics: the specifier plus its attributes
    /// explicitly, so phase/attribute identity is never silently dropped. We do
    /// NOT implement `Display` because that would invite misleading prints that
    /// elide the very fields that distinguish requests.
    pub fn describe(&self) -> String {
        if self.attributes.is_empty() {
            format!("`{}` (no attributes)", self.specifier)
        } else {
            let attrs: Vec<String> = self
                .attributes
                .iter()
                .map(|(key, value)| format!("{key}: {value:?}"))
                .collect();
            format!("`{}` with {{ {} }}", self.specifier, attrs.join(", "))
        }
    }
}

/// The module type derived from normalized import attributes.
///
/// Per `ParseJSONModule` / `CreateTextModule`, only the `type` attribute
/// selects a non-JavaScript module record; everything else is plain JavaScript.
#[derive(Copy, Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) enum ModuleType {
    JavaScript,
    Json,
    Text,
    Bytes,
}

impl ModuleType {
    /// Select the module type from a normalized `type` attribute value.
    ///
    /// - no `type` attribute → [`ModuleType::JavaScript`];
    /// - `type: "json"` → [`ModuleType::Json`];
    /// - `type: "bytes"` → [`ModuleType::Bytes`];
    /// - `type: "text"` → [`ModuleType::Text`];
    /// - any other value → an `Err` carrying the structured diagnostic. The
    ///   caller surfaces this as a module link error (a SyntaxError-like
    ///   outcome), never an internal VM fault.
    fn from_type_attribute(value: Option<&str>) -> Result<ModuleType, String> {
        match value {
            None => Ok(ModuleType::JavaScript),
            Some("json") => Ok(ModuleType::Json),
            Some("text") => Ok(ModuleType::Text),
            Some("bytes") => Ok(ModuleType::Bytes),
            Some(other) => Err(format!("unsupported import attribute `type: {other:?}`")),
        }
    }
}

impl RequestEntry {
    /// Resolve this request's module type from its normalized attributes.
    pub(crate) fn resolve_module_type(&self) -> Result<ModuleType, String> {
        ModuleType::from_type_attribute(self.module_type())
    }
}

/// Graph/cache identity for a loaded Module Record.
///
/// Identity is the canonical URL **plus** the derived [`ModuleType`], so the
/// same canonical URL requested once as JavaScript and once as
/// `{ type: "text" }` produces two distinct Module Records (e.g. the
/// `text-self.js` entry loaded as JavaScript vs the same file self-imported as
/// text). This mirrors `FinishLoadingImportedModule`'s requirement that the
/// cache key carry the full ModuleRequest identity.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) struct ModuleIdentity {
    /// A ShadowRealm owns a distinct module map, including static dependencies.
    /// None denotes the host engine's original realm.
    pub realm: Option<js_runtime::code::RealmId>,
    pub canonical_url: String,
    pub module_type: ModuleType,
}

impl ModuleIdentity {
    pub fn new(canonical_url: impl Into<String>, module_type: ModuleType) -> Self {
        Self {
            realm: None,
            canonical_url: canonical_url.into(),
            module_type,
        }
    }

    pub fn in_realm(mut self, realm: Option<js_runtime::code::RealmId>) -> Self {
        self.realm = realm;
        self
    }
}

#[derive(Clone)]
pub(crate) enum ImportedName {
    Name(String),
    Namespace,
    Source,
}

#[derive(Clone)]
pub(crate) struct ImportEntry {
    pub request: RequestEntry,
    pub phase: ImportPhase,
    pub imported: ImportedName,
    pub local_slot: usize,
}

#[derive(Clone)]
pub(crate) enum ExportEntry {
    Local {
        exported: String,
        local_slot: usize,
    },
    Indirect {
        exported: String,
        request: RequestEntry,
        imported: String,
    },
    Star {
        request: RequestEntry,
    },
    Namespace {
        exported: String,
        request: RequestEntry,
    },
}

#[derive(Default)]
pub(crate) struct ModuleMetadata {
    pub requests: Vec<RequestEntry>,
    pub imports: Vec<ImportEntry>,
    pub exports: Vec<ExportEntry>,
    /// Lexical slots start in the temporal dead zone until their declaration's
    /// bytecode performs the first store.
    pub uninitialized_slots: HashSet<usize>,
    pub immutable_slots: HashSet<usize>,
    pub has_top_level_await: bool,
    pub dynamic_requests: Vec<js_bytecode::DynamicModuleRequest>,
}

#[derive(Clone)]
pub(crate) enum DynamicResolution {
    Resolved(usize),
    Unresolved(js_vm::DynamicImportError),
}

pub(crate) struct RuntimeModule {
    pub realm: Option<js_runtime::code::RealmId>,
    pub key: String,
    pub compiled: Rc<CompiledModule>,
    pub metadata: ModuleMetadata,
    pub dependencies: HashMap<RequestEntry, usize>,
    /// Dynamic-import resolutions, indexed by the request index stored in the
    /// `DynamicImport` opcode (which aligns 1:1 with `metadata.dynamic_requests`
    /// in source order). Indexing by request — not specifier — keeps two imports
    /// of the same specifier with different attributes distinct.
    pub dynamic_dependencies: Vec<DynamicResolution>,
    pub environment: ModuleEnvironment,
    pub namespace: Option<Value>,
    pub namespace_cell: Cell,
    /// Per-Module-Record identity exposed by source-phase imports.
    pub module_source_cell: Cell,
    pub module_source_available: bool,
    pub deferred_namespace: Option<Value>,
    /// Transactional load state — see [`ModuleLoadState`]. Replaces a bare
    /// `loaded: bool`, which could not distinguish "loading" (cycle reuse) from
    /// "loaded" (cache hit) from "failed" (reproduce the same error), so a
    /// second request for a partially-loaded module was mis-resolved.
    pub load_state: ModuleLoadState,
    /// (Status + cached error live on `ModuleGraph.evaluation_status`, shared
    /// Engine↔VM.)
    pub pending_async_dependencies: usize,
    pub async_parent_modules: Vec<usize>,
    pub async_evaluation_order: Option<u64>,
    /// `[[CycleRoot]]` for a non-root member of a cyclic evaluation SCC. `None`
    /// means this record is its own cycle root (including acyclic modules).
    pub cycle_root: Option<usize>,
    pub evaluation_value: Option<Value>,
    /// The intrinsic parser's JSON value or an immutable bytes view.
    /// Both are installed before linking and bypass placeholder bytecode.
    pub default_export_value: Option<Value>,
    /// Stored on the cycle root. A fulfilled import must still expose the
    /// requested member's namespace, not the root's namespace.
    pub dynamic_import_waiters: Vec<(usize, js_runtime::object::JsObject)>,
    /// The type selected for this Module Record from its importer's normalized
    /// attributes (or [`ModuleType::JavaScript`] for the entry). Synthetic
    /// JSON/text records carry [`ModuleType::Json`] / [`ModuleType::Text`] so
    /// the linker, evaluator, and namespace builder can specialize them
    /// without re-deriving from attributes.
    pub module_type: ModuleType,
}

pub(crate) struct DynamicDeferredWaiter {
    pub target: usize,
    pub dependencies: Vec<usize>,
    pub promise: js_runtime::object::JsObject,
}

/// Slot-backed Module Environment Record.
///
/// Bytecode addresses bindings by slot, while linking operates on live cells.
/// This type is the boundary between those representations: direct bindings
/// are allocated when the module record is created and import bindings replace
/// their reserved slot with an immutable indirect cell during instantiation.
#[derive(Clone)]
pub(crate) struct ModuleEnvironment {
    bindings: Vec<Cell>,
}

impl ModuleEnvironment {
    pub fn binding(&self, slot: usize) -> Cell {
        self.bindings[slot].clone()
    }

    pub fn cells(&self) -> &[Cell] {
        &self.bindings
    }

    /// Mutable view for module-function instantiation. The cells here are
    /// born Shared (`fresh_module_environment`), so `ensure_shared` at the
    /// capture site is an idempotent pass-through — the `&mut` only satisfies
    /// the shared-promotion contract of inline frame locals.
    pub fn cells_mut(&mut self) -> &mut [Cell] {
        &mut self.bindings
    }

    pub fn snapshot(&self) -> Vec<Cell> {
        self.bindings.clone()
    }

    pub fn create_import_binding(&mut self, slot: usize, target: Cell) {
        self.bindings[slot] = Cell::immutable_import(target);
    }

    /// Replace a direct local's cell with `cell`. Used to inject a host-prepared
    /// value (e.g. a synthetic JSON module's default export) before instantiation
    /// links import bindings, so importers capture the injected cell.
    pub fn set_local(&mut self, slot: usize, cell: Cell) {
        self.bindings[slot] = cell;
    }
}

#[derive(Default)]
pub(crate) struct ModuleGraph {
    /// Verified, immutable bodies packaged with a linked invocation.
    #[cfg(feature = "aot")]
    pub precompiled: HashMap<String, Rc<BytecodeModule>>,
    pub modules: Vec<RuntimeModule>,
    /// Graph cache keyed by full [`ModuleIdentity`] (canonical URL + module
    /// type). The same URL loaded as both JavaScript and
    /// `{ type: "text" }` therefore occupies two distinct slots.
    pub by_key: HashMap<ModuleIdentity, usize>,
    /// The SINGLE source of truth for each module's evaluation state (status
    /// PLUS cached error), indexed by graph slot (parallel to `modules`).
    /// Shared by `Rc` into every `Interpreter` so a deferred-namespace `[[Get]]`
    /// reads the LIVE status while a module is mid-(async-)evaluation — no
    /// competing boolean table, and the engine (`fail_module`) and the VM
    /// (`evaluate_deferred_sync`) cache the SAME error for later re-throw. An
    /// entry (`unlinked()`) is appended in `load_module_graph` next to each
    /// `modules.push`; access goes through [`status`](Self::status) /
    /// [`set_status`](Self::set_status) / [`cached_error`](Self::cached_error)
    /// / [`set_errored`](Self::set_errored) so the `RefCell` borrow never
    /// crosses a VM-dispatch boundary.
    pub evaluation_status: Rc<RefCell<Vec<ModuleEvaluationState>>>,
    pub dynamic_deferred_waiters: Vec<DynamicDeferredWaiter>,
}

impl ModuleGraph {
    /// Read a module's status (Copy out; the `RefCell` borrow is released
    /// before return).
    pub fn status(&self, index: usize) -> ModuleStatus {
        self.evaluation_status.borrow()[index].status
    }

    /// Write a module's status (the `RefCell` borrow_mut is released before
    /// return).
    pub fn set_status(&self, index: usize, status: ModuleStatus) {
        self.evaluation_status.borrow_mut()[index].status = status;
    }

    /// Read a module's cached evaluation error (`None` unless `Errored`).
    pub fn cached_error(&self, index: usize) -> Option<Value> {
        self.evaluation_status.borrow()[index].error.clone()
    }

    /// Atomically mark a module `Errored` and cache the original thrown value,
    /// so a later namespace `[[Get]]` or `dynamic import(...)` re-throws /
    /// rejects the SAME error object. The single source for both the status
    /// transition and the cached error (no separate `evaluation_error` field).
    pub fn set_errored(&self, index: usize, error: Value) {
        let mut state = self.evaluation_status.borrow_mut();
        state[index].status = ModuleStatus::Errored;
        state[index].error = Some(error);
    }
}

pub(crate) fn analyze_module(compiled: &CompiledModule) -> Result<ModuleMetadata, ModuleError> {
    let mut metadata = ModuleMetadata::default();
    metadata.dynamic_requests = compiled.bytecode.dynamic_import_requests.clone();
    metadata.has_top_level_await = compiled
        .bytecode
        .main
        .code
        .iter()
        .any(|instruction| instruction.op == js_bytecode::Opcode::Await);
    for item in &compiled.program.body {
        let ProgramItem::Decl(decl) = item else {
            continue;
        };
        match decl {
            Decl::Import { spec, .. } => analyze_import(
                spec,
                &compiled.bytecode,
                &compiled.source.name,
                &mut metadata,
            )?,
            Decl::Export { spec, .. } => analyze_export(
                spec,
                &compiled.bytecode,
                &compiled.source.name,
                &mut metadata,
            )?,
            other => analyze_lexical_bindings(other, &compiled.bytecode, &mut metadata),
        }
    }
    Ok(metadata)
}

fn analyze_import(
    spec: &ImportSpec,
    bytecode: &BytecodeModule,
    module: &str,
    metadata: &mut ModuleMetadata,
) -> Result<(), ModuleError> {
    let request = match spec {
        ImportSpec::Bare { request }
        | ImportSpec::Namespace { request, .. }
        | ImportSpec::Named { request, .. }
        | ImportSpec::Default { request, .. } => request,
    };
    push_request(metadata, request);
    match spec {
        ImportSpec::Bare { .. } => {}
        ImportSpec::Namespace { ns, .. } => metadata.imports.push(ImportEntry {
            request: RequestEntry::from_request(request),
            phase: request.phase,
            imported: ImportedName::Namespace,
            local_slot: local_slot(bytecode, module, ns)?,
        }),
        ImportSpec::Named { items, .. } => {
            for item in items {
                metadata.imports.push(ImportEntry {
                    request: RequestEntry::from_request(request),
                    phase: request.phase,
                    imported: ImportedName::Name(item.imported.value().to_string()),
                    local_slot: local_slot(bytecode, module, &item.local)?,
                });
            }
        }
        ImportSpec::Default {
            local,
            namespace,
            named,
            ..
        } => {
            metadata.imports.push(ImportEntry {
                request: RequestEntry::from_request(request),
                phase: request.phase,
                imported: if request.phase == ImportPhase::Source {
                    ImportedName::Source
                } else {
                    ImportedName::Name("default".into())
                },
                local_slot: local_slot(bytecode, module, local)?,
            });
            if let Some(namespace) = namespace {
                metadata.imports.push(ImportEntry {
                    request: RequestEntry::from_request(request),
                    phase: request.phase,
                    imported: ImportedName::Namespace,
                    local_slot: local_slot(bytecode, module, namespace)?,
                });
            }
            for item in named {
                metadata.imports.push(ImportEntry {
                    request: RequestEntry::from_request(request),
                    phase: request.phase,
                    imported: ImportedName::Name(item.imported.value().to_string()),
                    local_slot: local_slot(bytecode, module, &item.local)?,
                });
            }
        }
    }
    Ok(())
}

fn analyze_export(
    spec: &ExportSpec,
    bytecode: &BytecodeModule,
    module: &str,
    metadata: &mut ModuleMetadata,
) -> Result<(), ModuleError> {
    match spec {
        ExportSpec::Named { items } => {
            for item in items {
                metadata.exports.push(ExportEntry::Local {
                    exported: item.exported.value().to_string(),
                    local_slot: local_slot(bytecode, module, item.local.value())?,
                });
            }
        }
        ExportSpec::Default(_) => {
            let slot = local_slot(bytecode, module, js_bytecode::DEFAULT_EXPORT_LOCAL)?;
            metadata.exports.push(ExportEntry::Local {
                exported: "default".into(),
                local_slot: slot,
            });
            metadata.uninitialized_slots.insert(slot);
        }
        ExportSpec::DefaultDecl(decl) => {
            let local = declaration_names(decl)
                .into_iter()
                .next()
                .unwrap_or_else(|| js_bytecode::DEFAULT_EXPORT_LOCAL.to_string());
            let local_slot = local_slot(bytecode, module, &local)?;
            metadata.exports.push(ExportEntry::Local {
                exported: "default".into(),
                local_slot,
            });
            // An anonymous default class uses the synthetic `*default*`
            // binding, which is created during instantiation but remains in
            // the TDZ until ClassDeclaration evaluation. Anonymous default
            // functions are initialized earlier by declaration instantiation.
            if matches!(decl.as_ref(), Decl::Class(class) if class.name.is_none()) {
                metadata.uninitialized_slots.insert(local_slot);
            }
            analyze_lexical_bindings(decl, bytecode, metadata);
        }
        ExportSpec::Decl(decl) => {
            for name in declaration_names(decl) {
                metadata.exports.push(ExportEntry::Local {
                    exported: name.clone(),
                    local_slot: local_slot(bytecode, module, &name)?,
                });
            }
            analyze_lexical_bindings(decl, bytecode, metadata);
        }
        ExportSpec::ReExport { items, request } => {
            push_request(metadata, request);
            for item in items {
                metadata.exports.push(ExportEntry::Indirect {
                    exported: item.exported.value().to_string(),
                    request: RequestEntry::from_request(request),
                    imported: item.local.value().to_string(),
                });
            }
        }
        ExportSpec::All { exported, request } => {
            push_request(metadata, request);
            if let Some(exported) = exported {
                metadata.exports.push(ExportEntry::Namespace {
                    exported: exported.value().to_string(),
                    request: RequestEntry::from_request(request),
                });
            } else {
                metadata.exports.push(ExportEntry::Star {
                    request: RequestEntry::from_request(request),
                });
            }
        }
    }
    Ok(())
}

fn analyze_lexical_bindings(decl: &Decl, bytecode: &BytecodeModule, metadata: &mut ModuleMetadata) {
    let is_lexical = match decl {
        Decl::Var { kind, .. } => !matches!(kind, VarKind::Var),
        Decl::Class(_) => true,
        _ => false,
    };
    if is_lexical {
        for name in declaration_names(decl) {
            if let Some(slot) = bytecode.main.locals.get(&name) {
                metadata.uninitialized_slots.insert(usize::from(slot));
                if matches!(
                    decl,
                    Decl::Var {
                        kind: VarKind::Const | VarKind::Using | VarKind::AwaitUsing,
                        ..
                    }
                ) {
                    metadata.immutable_slots.insert(usize::from(slot));
                }
            }
        }
    }
}

fn push_request(metadata: &mut ModuleMetadata, request: &ModuleRequest) {
    let request = RequestEntry::from_request(request);
    if !metadata.requests.contains(&request) {
        metadata.requests.push(request);
    }
}

fn local_slot(bytecode: &BytecodeModule, module: &str, name: &str) -> Result<usize, ModuleError> {
    bytecode
        .main
        .locals
        .get(name)
        .map(usize::from)
        .ok_or_else(|| ModuleError::Link {
            module: module.to_string(),
            message: format!("module binding `{name}` has no bytecode local slot"),
        })
}

fn declaration_names(decl: &Decl) -> Vec<String> {
    match decl {
        Decl::Var { declarations, .. } => declarations
            .iter()
            .flat_map(|declaration| pattern_names(&declaration.name))
            .collect(),
        Decl::Function(function) => function.name.iter().cloned().collect(),
        Decl::Class(class) => class.name.iter().cloned().collect(),
        Decl::Export {
            spec: ExportSpec::Decl(decl) | ExportSpec::DefaultDecl(decl),
            ..
        } => declaration_names(decl),
        _ => Vec::new(),
    }
}

fn pattern_names(pattern: &Pat) -> Vec<String> {
    let mut names = Vec::new();
    collect_pattern_names(pattern, &mut names);
    names
}

fn collect_pattern_names(pattern: &Pat, names: &mut Vec<String>) {
    match pattern {
        Pat::Ident { name, .. } => names.push(name.clone()),
        Pat::Array { elements, .. } => {
            for element in elements.iter().flatten() {
                if let ArrayPatElement::Pat(pattern) = element {
                    collect_pattern_names(pattern, names);
                }
            }
        }
        Pat::Object { properties, .. } => {
            for property in properties {
                match property {
                    ObjectPatProp::KeyValue { value, .. } => collect_pattern_names(value, names),
                    ObjectPatProp::Rest { arg, .. } => collect_pattern_names(arg, names),
                }
            }
        }
        Pat::Rest { arg, .. } => collect_pattern_names(arg, names),
        Pat::Assignment { left, .. } => collect_pattern_names(left, names),
        Pat::Member(_) => {}
    }
}

pub(crate) fn fresh_module_environment(
    bytecode: &BytecodeModule,
    metadata: &ModuleMetadata,
) -> ModuleEnvironment {
    // Build each slot's cell from the compiler's per-slot binding kinds, exactly
    // as the script-frame path (`build_locals`) does. This is correct under the
    // block-aware slot model: a block-scoped `let`/`const`/`using`/`await using`
    // gets its OWN slot, distinct from any same-name binding in an enclosing
    // scope, and the compiler tags that slot with the declaration flavor — so
    // `kinds()` already distinguishes a TDZ-uninitialized lexical slot from a
    // plain `var`/scratch slot. The legacy `uninitialized_slots`/`immutable_slots`
    // metadata sets were name-keyed and could not disambiguate two same-name
    // slots in different scopes (they resolved to the LAST mapping, mis-tagging
    // the outer binding's slot). `metadata` is still consulted elsewhere (import
    // bindings, `*default*`, exports) so it is kept as a parameter.
    let _ = metadata;
    use js_bytecode::local::BindingKind;
    let kinds = bytecode.main.locals.kinds();
    let slot_count = bytecode.main.locals.slot_count();
    let bindings = (0..slot_count)
        .map(|slot| {
            let kind = kinds
                .get(slot as usize)
                .copied()
                .unwrap_or(BindingKind::Var);
            match kind {
                BindingKind::Var => Cell::mutable(Value::undefined()),
                // Module top-level has no parameters (the entry is `<main>` with
                // no formal parameters); a Parameter kind should not appear, but
                // honor it defensively as a mutable cell.
                BindingKind::Parameter => Cell::mutable(Value::undefined()),
                BindingKind::Let => Cell::uninitialized(true),
                BindingKind::Const => Cell::uninitialized(false),
                BindingKind::FunctionName => Cell::uninitialized_immutable(false),
            }
        })
        .collect();
    ModuleEnvironment { bindings }
}

fn normalize_key(key: &str) -> String {
    normalize_path(PathBuf::from(key))
}

/// Source text for a synthetic JSON Module Record.
///
/// Per `ParseJSONModule`, the default export is the value of parsing the source
/// with the engine's intrinsic JSON parser — *not* a realm-global `JSON.parse`
/// lookup that a dependency could have mutated before the module evaluates. The
/// pipeline therefore parses the source at load time
/// (`js_vm::builtins::parse_json_intrinsic`) and injects the value into the
/// `*default*` cell; the module's bytecode is never evaluated.
///
/// This skeleton only exists so the compiler allocates the `*default*` local and
/// a default-export entry (the AST analysis and linker need them). Its literal
/// value is irrelevant because evaluation is skipped.
pub(crate) const SYNTHETIC_DEFAULT_MODULE_SOURCE: &str = "export default null;\n";

/// Build the source text of a synthetic text Module Record.
///
/// Per `CreateTextModule`: `CreateDefaultExportSyntheticModule(source)`. The
/// entire file contents become the single `default` export, never parsed as
/// JavaScript. Empty text yields `""`.
pub(crate) fn synthetic_text_module_source(original_source: &str) -> String {
    match serde_json::to_string(original_source) {
        Ok(quoted) => format!("export default {quoted};\n"),
        // serde_json only fails on non-UTF strings, which we already hold as a
        // Rust `str`; fall back to a hand encoding that escapes the characters
        // `to_string` would (defensive — not expected to trigger).
        Err(_) => format!(
            "export default {};\n",
            serde_json::to_string(&String::from_utf8_lossy(original_source.as_bytes()))
                .unwrap_or_else(|_| "\"\"".into())
        ),
    }
}

fn normalize_path(path: PathBuf) -> String {
    let absolute = path.is_absolute();
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => parts.push(prefix.as_os_str().to_owned()),
            Component::RootDir => {}
            Component::CurDir => {}
            Component::ParentDir => {
                parts.pop();
            }
            Component::Normal(part) => parts.push(part.to_owned()),
        }
    }
    let mut normalized = PathBuf::new();
    if absolute {
        normalized.push(Path::new("/"));
    }
    for part in parts {
        normalized.push(part);
    }
    normalized.display().to_string()
}
