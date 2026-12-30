//! The runner: walks a directory tree, classifies each test, runs the parser,
//! and aggregates results.

use crate::frontmatter::{FrontMatter, NegativePhase};
use serde::Serialize;
use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Variant {
    Sloppy,
    Strict,
    Module,
    Raw,
}

impl Variant {
    pub fn as_str(self) -> &'static str {
        match self {
            Variant::Sloppy => "sloppy",
            Variant::Strict => "strict",
            Variant::Module => "module",
            Variant::Raw => "raw",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "sloppy" => Some(Variant::Sloppy),
            "strict" => Some(Variant::Strict),
            "module" => Some(Variant::Module),
            "raw" => Some(Variant::Raw),
            _ => None,
        }
    }

    pub(crate) fn source<'a>(self, src: &'a str) -> Cow<'a, str> {
        match self {
            Variant::Strict => Cow::Owned(format!("\"use strict\";\n{src}")),
            _ => Cow::Borrowed(src),
        }
    }
}

pub fn variants(fm: &FrontMatter) -> Vec<Variant> {
    if fm.flags.iter().any(|f| f == "module") {
        vec![Variant::Module]
    } else if fm.flags.iter().any(|f| f == "raw") {
        vec![Variant::Raw]
    } else if fm.flags.iter().any(|f| f == "onlyStrict") {
        vec![Variant::Strict]
    } else if fm.flags.iter().any(|f| f == "noStrict") {
        vec![Variant::Sloppy]
    } else {
        vec![Variant::Sloppy, Variant::Strict]
    }
}

/// What we expect the parser to do for a given test.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Expect {
    /// Source must parse without error.
    Ok,
    /// Source must be rejected by the parser.
    Err,
    /// Not applicable (e.g. early-error phase; we don't implement those).
    Skip,
}

/// The outcome for a single test.
#[derive(Clone, Debug, Serialize)]
#[serde(tag = "status", rename_all = "lowercase")]
pub enum Outcome {
    /// Expectation met.
    Pass,
    /// Expectation violated — an actionable result.
    Fail { reason: String },
    /// The parser or runner could not produce a meaningful conformance result.
    Incomplete { reason: String },
    /// Skipped because the case is outside the selected phase.
    Skip(String),
}

#[derive(Clone, Debug, Serialize)]
pub struct TestResult {
    pub path: PathBuf,
    pub variant: Variant,
    pub features: Vec<String>,
    pub expect: Expect,
    pub outcome: Outcome,
}

/// Aggregated statistics.
#[derive(Default, Debug, Serialize)]
pub struct Stats {
    pub files: usize,
    /// Number of strict/sloppy/module/raw variants that were judged.
    pub total: usize,
    pub pass: usize,
    pub fail: usize,
    pub incomplete: usize,
    pub skip: usize,
    /// False accepts: we returned Ok but the test demanded a parse error.
    pub false_accept: usize,
    /// False rejects on ExpectOk: we returned Err but parse success was required.
    pub false_reject: usize,
}

/// Walk `root`, expand each file into its Test262 variants, and run the parser.
pub fn run(root: &Path) -> (Vec<TestResult>, Stats) {
    let mut results = Vec::new();
    let mut stats = Stats::default();
    let mut files: Vec<PathBuf> = Vec::new();
    collect_js(root, &mut files);
    files.sort();
    stats.files = files.len();

    for path in files {
        let src = match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(_) => {
                stats.skip += 1;
                stats.total += 1;
                results.push(TestResult {
                    path,
                    variant: Variant::Sloppy,
                    features: Vec::new(),
                    expect: Expect::Skip,
                    outcome: Outcome::Skip("unreadable".into()),
                });
                continue;
            }
        };
        let fm = match FrontMatter::parse_result(&src) {
            Ok(fm) => fm.unwrap_or_default(),
            Err(reason) => {
                stats.total += 1;
                stats.incomplete += 1;
                results.push(TestResult {
                    path,
                    variant: Variant::Sloppy,
                    features: Vec::new(),
                    expect: Expect::Skip,
                    outcome: Outcome::Incomplete {
                        reason: format!("metadata: {reason}"),
                    },
                });
                continue;
            }
        };
        let expect = classify(&fm);
        for variant in variants(&fm) {
            stats.total += 1;
            let outcome = run_parse_variant(&src, variant, expect, &mut stats);
            results.push(TestResult {
                path: path.clone(),
                variant,
                features: fm.features.clone(),
                expect,
                outcome,
            });
        }
    }

    (results, stats)
}

fn run_parse_variant(src: &str, variant: Variant, expect: Expect, stats: &mut Stats) -> Outcome {
    if expect == Expect::Skip {
        stats.skip += 1;
        return Outcome::Skip("not a parse-phase test".into());
    }
    let source = variant.source(src);
    let parse_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if variant == Variant::Module {
            js_parser::parse_module(&source)
        } else {
            js_parser::parse(&source)
        }
    }));
    let parse_ok = match parse_res {
        Ok(Ok(_)) => true,
        Ok(Err(diags)) => {
            let reason = diags
                .first()
                .map(|d| d.message.clone())
                .unwrap_or_else(|| "(no diagnostic)".into());
            return match expect {
                Expect::Err => {
                    stats.pass += 1;
                    Outcome::Pass
                }
                Expect::Ok => {
                    stats.fail += 1;
                    stats.false_reject += 1;
                    Outcome::Fail {
                        reason: format!("parse Err: {reason}"),
                    }
                }
                Expect::Skip => unreachable!(),
            };
        }
        Err(_) => {
            stats.incomplete += 1;
            return Outcome::Incomplete {
                reason: "parser PANICKED".into(),
            };
        }
    };
    debug_assert!(parse_ok);
    match expect {
        Expect::Ok => {
            stats.pass += 1;
            Outcome::Pass
        }
        Expect::Err => {
            stats.fail += 1;
            stats.false_accept += 1;
            Outcome::Fail {
                reason: "expected parse Err (invalid syntax), got Ok".into(),
            }
        }
        Expect::Skip => unreachable!(),
    }
}

fn classify(fm: &FrontMatter) -> Expect {
    match &fm.negative_phase {
        Some(NegativePhase::Parse | NegativePhase::Early) => Expect::Err,
        _ => Expect::Ok,
    }
}

fn collect_js(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            // Skip test262 fixture directories: anything literally named
            // "fixture" or hidden dirs.
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name == "fixture" || name.starts_with('.') {
                continue;
            }
            collect_js(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("js")
            && !path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with("_FIXTURE.js"))
        {
            out.push(path);
        }
    }
}

// ---- runtime (execution) phase -------------------------------------------

/// A runtime-phase expectation derived from the frontmatter.
#[derive(Clone, Debug, Serialize)]
#[serde(tag = "kind", content = "error", rename_all = "lowercase")]
pub enum RuntimeExpect {
    /// Run to completion without throwing.
    CleanRun,
    /// Throw an error whose `.name` matches this.
    Throws(String),
    /// A module must fail during resolution/linking with the named error type.
    ResolutionThrows(String),
}

/// Backends that can execute Test262 scripts with the host harness.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RuntimeMode {
    #[default]
    Interpret,
    #[cfg(feature = "jit")]
    Jit,
    #[cfg(all(feature = "aot", target_os = "linux"))]
    Aot,
}

impl RuntimeMode {
    pub fn parse(name: &str) -> Result<Self, String> {
        match name {
            "interpret" => Ok(Self::Interpret),
            #[cfg(feature = "jit")]
            "jit" => Ok(Self::Jit),
            #[cfg(not(feature = "jit"))]
            "jit" => Err("JIT runner disabled, rebuild js-test262 with --features jit".into()),
            #[cfg(all(feature = "aot", target_os = "linux"))]
            "aot" => Ok(Self::Aot),
            #[cfg(not(all(feature = "aot", target_os = "linux")))]
            "aot" => Err("AOT tests require Linux and js-test262 --features aot".into()),
            _ => Err(format!(
                "unsupported runtime mode {name:?}, expected interpret, jit or aot"
            )),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Interpret => "interpret",
            #[cfg(feature = "jit")]
            Self::Jit => "jit",
            #[cfg(all(feature = "aot", target_os = "linux"))]
            Self::Aot => "aot",
        }
    }
}

/// Counts from a linked test object, excluding the host harness.
/// A resolution error can precede execution of a module body.
#[derive(Clone, Copy, Debug, Serialize, serde::Deserialize)]
pub struct AotCounts {
    pub object_bytes: usize,
    pub compiled_bodies: usize,
    pub root_entries: u64,
    pub native_entries: u64,
}

#[derive(Clone, Copy, Debug)]
pub enum NativeCounts {
    Jit(JitCounts),
    Aot(AotCounts),
}

/// Totals for one isolated realm, including its Test262 harness scripts.
#[derive(Clone, Copy, Debug, Default, Serialize, serde::Deserialize)]
pub struct JitCounts {
    /// Entries with the test's own source identity. Harness scripts, evals
    /// and imported fixtures remain visible only in the full realm totals.
    #[serde(default)]
    pub test_native_entries: u64,
    #[serde(default)]
    pub test_root_entries: u64,
    pub compilation_attempts: u64,
    pub native_entries: u64,
    pub interpreted_calls: u64,
    pub numeric_slow_paths: u64,
    #[serde(default)]
    pub osr_entries: u64,
    #[serde(default)]
    pub deoptimizations: u64,
    #[serde(default)]
    pub ic_load_hits: u64,
    #[serde(default)]
    pub ic_store_hits: u64,
    #[serde(default)]
    pub ic_dense_hits: u64,
    #[serde(default)]
    pub ic_misses: u64,
    #[serde(default)]
    pub ic_fills: u64,
    #[serde(default)]
    pub call_ic_hits: u64,
    #[serde(default)]
    pub call_ic_misses: u64,
    #[serde(default)]
    pub call_ic_fills: u64,
    #[serde(default)]
    pub leaf_calls: u64,
    #[serde(default)]
    pub compact_methods: u64,
    #[serde(default)]
    pub inlined_calls: u64,
    #[serde(default)]
    pub initializer_inlines: u64,
    #[serde(default)]
    pub loop_iterations: u64,
    #[serde(default)]
    pub integer_branches: u64,
    #[serde(default)]
    pub field_updates: u64,
    #[serde(default)]
    pub element_adds: u64,
    #[serde(default)]
    pub field_adds: u64,
    #[serde(default)]
    pub elided_allocations: u64,
}

impl JitCounts {
    fn collect(engine: &js_engine::Engine, path: &Path) -> Option<Self> {
        #[cfg(feature = "jit")]
        if engine.config().mode == js_engine::ExecutionMode::Jit {
            let mut counts = Self::default();
            for f in engine.jit_stats() {
                if f.source.as_deref().map(Path::new) == Some(path) {
                    counts.test_native_entries += f.native_entries;
                    if f.function_index == 0 {
                        counts.test_root_entries += f.native_entries;
                    }
                }
                counts.compilation_attempts += f.compilation_attempts;
                counts.native_entries += f.native_entries;
                counts.interpreted_calls += f.interpreted_calls;
                counts.numeric_slow_paths += f.numeric_slow_paths;
                counts.osr_entries += f.osr_entries;
                counts.deoptimizations += f.deoptimizations;
                counts.ic_load_hits += f.property_ic.load_hits;
                counts.ic_store_hits += f.property_ic.store_hits;
                counts.ic_dense_hits += f.property_ic.dense_hits;
                counts.ic_misses += f.property_ic.misses;
                counts.ic_fills += f.property_ic.fills;
                counts.call_ic_hits += f.call_ic.hits;
                counts.call_ic_misses += f.call_ic.misses;
                counts.call_ic_fills += f.call_ic.fills;
                counts.leaf_calls += f.call_ic.leaf_calls;
                counts.compact_methods += f.call_ic.compact_methods;
                counts.inlined_calls += f.optimizations.inlined_calls;
                counts.initializer_inlines += f.optimizations.initializer_inlines;
                counts.loop_iterations += f.optimizations.loop_iterations;
                counts.integer_branches += f.optimizations.integer_branches;
                counts.field_updates += f.optimizations.field_updates;
                counts.element_adds += f.optimizations.element_adds;
                counts.field_adds += f.optimizations.field_adds;
                counts.elided_allocations += f.optimizations.elided_allocations;
            }
            return Some(counts);
        }
        #[cfg(not(feature = "jit"))]
        let _ = (engine, path);
        None
    }
}

/// Aggregated runtime statistics.
#[derive(Default, Debug, Serialize)]
pub struct RuntimeStats {
    pub files: usize,
    /// Number of expanded Test262 variants.
    pub total: usize,
    /// Tests that were actually executed (not skipped up front).
    pub executed: usize,
    pub pass: usize,
    /// Wrong outcome: threw when it shouldn't, didn't throw, or wrong type.
    pub fail: usize,
    /// The VM couldn't run it (unimplemented feature / VM bug). Not a real fail.
    pub incomplete: usize,
    pub skip: usize,
}

/// Per-test runtime outcome.
#[derive(Clone, Debug, Serialize)]
pub struct RuntimeResult {
    pub path: PathBuf,
    pub variant: Variant,
    pub features: Vec<String>,
    pub expect: Option<RuntimeExpect>,
    pub outcome: RuntimeOutcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jit: Option<JitCounts>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aot: Option<AotCounts>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "status", content = "reason", rename_all = "lowercase")]
pub enum RuntimeOutcome {
    Pass,
    Fail(String),
    Incomplete(String),
    Skip(String),
}

fn test262_engine(mode: RuntimeMode) -> js_engine::Engine {
    js_engine::Engine::new(js_engine::EngineConfig {
        mode: match mode {
            RuntimeMode::Interpret => js_engine::ExecutionMode::Interpret,
            #[cfg(feature = "jit")]
            RuntimeMode::Jit => js_engine::ExecutionMode::Jit,
            // Harness includes use the host VM. Only the test itself is
            // compiled and entered through the linked object ABI.
            #[cfg(all(feature = "aot", target_os = "linux"))]
            RuntimeMode::Aot => js_engine::ExecutionMode::Interpret,
        },
        // Legacy URI/Unicode conformance tests deliberately enumerate more
        // than one million scalar values. Keep the VM's deterministic budget,
        // but give the isolated Test262 worker enough room; the parent still
        // enforces a 60-second wall-clock timeout per test.
        max_steps: 250_000_000,
        ..js_engine::EngineConfig::default()
    })
}

/// A real checkout supplies the reference assertion library. Small standalone
/// fixtures can still run without it. Never substitute a native assertion for
/// one being tested by the upstream harness self-tests.
pub fn use_js_harness(root: &Path, path: &Path) -> bool {
    if path.starts_with(root.join("test/harness")) {
        return true;
    }
    match std::env::var_os("JUSTSCRIPT_TEST262_JS_HARNESS") {
        Some(value) => value != "0",
        None => root.join("harness").is_dir(),
    }
}

/// Additional harness files evaluated as independent Scripts in include order.
const PREAMBLE_INCLUDES: &[&str] = &[
    "compareIterator.js",
    "fnGlobalObject.js",
    "nativeFunctionMatcher.js",
    "byteConversionValues.js",
    "testIntl.js",
    "tcoHelper.js",
    "regExpUtils.js",
    "asyncHelpers.js",
    "testTypedArray.js",
    "testIntlNumberFormat.js",
    "resizableArrayBufferUtils.js",
    "decimalToHexString.js",
    "propertyHelper.js",
    "isConstructor.js",
    "deepEqual.js",
    "testAtomics.js",
    "atomicsHelper.js",
    "nans.js",
    "nativeErrors.js",
    "temporalHelpers.js",
    "detachArrayBuffer.js",
    "promiseHelper.js",
    "dateConstants.js",
    "assertRelativeDateMs.js",
    "wellKnownIntrinsicObjects.js",
    "iteratorZipUtils.js",
    "proxyTrapsHelper.js",
    "sm/assertThrowsValue.js",
    "sm/non262-Date-shell.js",
    "sm/non262-JSON-shell.js",
    "sm/non262-Math-shell.js",
    "sm/non262-Reflect-shell.js",
    "sm/non262-Set-shell.js",
    "sm/non262-Temporal-PlainMonthDay-shell.js",
    "sm/non262-TypedArray-shell.js",
    "sm/non262-expressions-shell.js",
    "sm/non262-generators-shell.js",
    "sm/non262-strict-shell.js",
];

/// Whether `include` names a harness file that must run as a JS preamble before
/// the test source.
pub fn is_preamble_include(include: &str) -> bool {
    PREAMBLE_INCLUDES.contains(&include)
}

/// The Test262 host-only specifier convention documented in
/// `test262/INTERPRETING.md`: implementers resolve `<module source>` to a
/// module that provides a valid Module Source (e.g. a WebAssembly module).
/// The Test262 host opts this one synthetic Module Record into providing an
/// `%AbstractModuleSource%`. Ordinary Source Text Modules do not provide one
/// and dynamic `import.source()` rejects with SyntaxError. The sentinel is
/// intentionally NOT handled by the generic `FileModuleLoader`.
const MODULE_SOURCE_SENTINEL: &str = "<module source>";

/// A Test262-specific module host: delegates ordinary specifiers to the
/// filesystem loader and resolves the `<module source>` virtual specifier to
/// one stable empty module. The stable identity is what lets two fixtures
/// importing `<module source>` share the same Module Record (and therefore
/// the same `module_source_cell`), which the source-phase ambiguity tests
/// rely on.
///
/// The entry module and every imported fixture load verbatim from disk.
/// Harness helpers (`includes`) run as independent Scripts in the test realm
/// BEFORE the module (see `execute_test_file`), so this loader never rewrites
/// source.
struct Test262ModuleLoader {
    fs: js_engine::FileModuleLoader,
}

impl Test262ModuleLoader {
    fn new() -> Self {
        Self {
            fs: js_engine::FileModuleLoader,
        }
    }
}

impl js_engine::ModuleLoader for Test262ModuleLoader {
    fn resolve(&self, referrer: Option<&str>, specifier: &str) -> Result<String, String> {
        if specifier == MODULE_SOURCE_SENTINEL {
            // Canonical key is the sentinel itself — every importer observes
            // the same identity, so the graph cache deduplicates the request.
            return Ok(MODULE_SOURCE_SENTINEL.to_string());
        }
        self.fs.resolve(referrer, specifier)
    }

    fn load(&self, key: &str) -> Result<std::sync::Arc<str>, String> {
        if key == MODULE_SOURCE_SENTINEL {
            // An empty host-backed module. `module_source_available` below
            // opts this stable record into exposing its Module Source value.
            return Ok(std::sync::Arc::<str>::from(""));
        }
        self.fs.load(key)
    }

    fn load_bytes(&self, key: &str) -> Result<Vec<u8>, String> {
        self.fs.load_bytes(key)
    }

    fn module_source_available(&self, key: &str) -> bool {
        key == MODULE_SOURCE_SENTINEL
    }
}

/// Walk `root`, execute every runnable test in a **dedicated child process**
/// (so a single test's crash — stack overflow, OOM, hang — can't take the whole
/// runner down), and classify each outcome. Tests that are pure front-end cases
/// (parse/early negatives) or tests needing unsupported harness
/// helpers are skipped up front (no child spawned). Module tests execute with
/// a filesystem-backed host rooted at the test file's directory.
pub fn run_runtime(root: &Path, test262_root: &Path) -> (Vec<RuntimeResult>, RuntimeStats) {
    let jobs = std::thread::available_parallelism()
        .map(|parallelism| parallelism.get())
        .unwrap_or(1)
        .min(8);
    run_runtime_with_jobs(root, test262_root, jobs)
}

/// Runtime runner with an explicit bound on simultaneously executing isolated
/// child processes. Results are always returned in source/variant order,
/// independent of completion order.
pub fn run_runtime_with_jobs(
    root: &Path,
    test262_root: &Path,
    jobs: usize,
) -> (Vec<RuntimeResult>, RuntimeStats) {
    run_runtime_with_mode(root, test262_root, jobs, RuntimeMode::Interpret)
}

pub fn run_runtime_with_mode(
    root: &Path,
    test262_root: &Path,
    jobs: usize,
    mode: RuntimeMode,
) -> (Vec<RuntimeResult>, RuntimeStats) {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("js-test262"));
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    // `test262_root` is the top-level Test262 checkout (with `harness/`), which
    // the child `execute-one` needs to inject `asyncHelpers.js`. `root` may be a
    // subdirectory (e.g. `test/language/statements/await-using`).
    let test262_root = test262_root
        .canonicalize()
        .unwrap_or_else(|_| test262_root.to_path_buf());
    let mut results = Vec::new();
    let mut tasks = Vec::new();
    let mut stats = RuntimeStats::default();
    let mut files: Vec<PathBuf> = Vec::new();
    collect_js(&root, &mut files);
    files.sort();
    stats.files = files.len();

    for path in files {
        let src = match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(_) => {
                stats.total += 1;
                results.push(RuntimeResult {
                    jit: None,
                    aot: None,
                    path,
                    variant: Variant::Sloppy,
                    features: Vec::new(),
                    expect: None,
                    outcome: RuntimeOutcome::Skip("unreadable".into()),
                });
                continue;
            }
        };
        let fm = match FrontMatter::parse_result(&src) {
            Ok(fm) => fm.unwrap_or_default(),
            Err(reason) => {
                stats.total += 1;
                results.push(RuntimeResult {
                    jit: None,
                    aot: None,
                    path,
                    variant: Variant::Sloppy,
                    features: Vec::new(),
                    expect: None,
                    outcome: RuntimeOutcome::Incomplete(format!("metadata: {reason}")),
                });
                continue;
            }
        };
        let (expect, skip_reason) = classify_runtime(&Some(fm.clone()));
        for variant in variants(&fm) {
            stats.total += 1;
            let outcome = skip_reason.as_ref().map_or_else(
                || {
                    stats.executed += 1;
                    RuntimeOutcome::Incomplete("runtime worker has not completed".into())
                },
                |reason| RuntimeOutcome::Skip(reason.clone()),
            );
            let result_index = results.len();
            results.push(RuntimeResult {
                jit: None,
                aot: None,
                path: path.clone(),
                variant,
                features: fm.features.clone(),
                expect: expect.clone(),
                outcome,
            });
            if skip_reason.is_none() {
                tasks.push((result_index, path.clone(), variant));
            }
        }
    }

    let outcomes = parallel_map_ordered(&tasks, jobs, |(_, path, variant)| {
        spawn_execute_one(&exe, &test262_root, path, *variant, mode)
    });
    for ((result_index, _, _), (outcome, counters)) in tasks.into_iter().zip(outcomes) {
        match counters {
            Some(NativeCounts::Jit(c)) => results[result_index].jit=Some(c),
            Some(NativeCounts::Aot(c)) => results[result_index].aot=Some(c),
            None => (),
        }
        results[result_index].outcome = outcome;
    }
    for result in &results {
        match &result.outcome {
            RuntimeOutcome::Pass => stats.pass += 1,
            RuntimeOutcome::Fail(_) => stats.fail += 1,
            RuntimeOutcome::Incomplete(_) => stats.incomplete += 1,
            RuntimeOutcome::Skip(_) => stats.skip += 1,
        }
    }

    (results, stats)
}

fn parallel_map_ordered<T, R, F>(items: &[T], jobs: usize, operation: F) -> Vec<R>
where
    T: Sync,
    R: Send,
    F: Fn(&T) -> R + Sync,
{
    if items.is_empty() {
        return Vec::new();
    }
    // Keep an explicit hard ceiling even for programmatic callers or a typo
    // such as `--jobs 100000`; process isolation is valuable only while the
    // parent stays below ordinary file-descriptor and scheduler limits.
    let worker_count = jobs.max(1).min(64).min(items.len());
    let next = AtomicUsize::new(0);
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        for _ in 0..worker_count {
            let sender = sender.clone();
            let operation = &operation;
            let next = &next;
            scope.spawn(move || loop {
                let index = next.fetch_add(1, Ordering::Relaxed);
                let Some(item) = items.get(index) else {
                    break;
                };
                if sender.send((index, operation(item))).is_err() {
                    break;
                }
            });
        }
        drop(sender);
        let mut ordered: Vec<Option<R>> = (0..items.len()).map(|_| None).collect();
        for (index, result) in receiver {
            ordered[index] = Some(result);
        }
        ordered
            .into_iter()
            .map(|result| result.expect("runtime worker did not return an outcome"))
            .collect()
    })
}

/// Spawn `<exe> execute-one <root> <relpath>` with a per-test timeout, and parse
/// its single-line outcome. A crash, timeout, or malformed reply is an
/// `Incomplete` — never a panic in the parent.
fn spawn_execute_one(
    exe: &Path,
    root: &Path,
    path: &Path,
    variant: Variant,
    mode: RuntimeMode,
) -> (RuntimeOutcome, Option<NativeCounts>) {
    let relpath = match path.strip_prefix(root) {
        Ok(r) => r.to_path_buf(),
        Err(_) => path.to_path_buf(),
    };
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("execute-one")
        .arg(root)
        .arg(&relpath)
        .arg(variant.as_str())
        .arg("--mode")
        .arg(mode.name())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        // GC 诊断(JUSTSCRIPT_GC_AUDIT / JUSTSCRIPT_GC_TRACE / GC_DEBUG)时
        // 透传子进程 stderr,否则静音保持输出紧凑。
        .stderr(
            if std::env::var_os("JUSTSCRIPT_GC_AUDIT").is_some()
                || std::env::var_os("JUSTSCRIPT_GC_TRACE").is_some()
                || std::env::var_os("GC_DEBUG").is_some()
            {
                std::process::Stdio::inherit()
            } else {
                std::process::Stdio::null()
            },
        );
    let child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return (
                RuntimeOutcome::Incomplete(format!("could not spawn child: {e}")),
                None,
            )
        }
    };
    // Most tests complete in well under a second, but coercion stress tests in
    // newer proposals deliberately execute thousands of observable conversion
    // and view-allocation combinations. Keep isolation while leaving enough
    // headroom for an unoptimized test build; genuine infinite loops are still
    // killed deterministically.
    const TIMEOUT_SECS: u64 = 60;
    let outcome = wait_with_timeout(child, TIMEOUT_SECS);
    let result = parse_child_reply(&outcome);
    // Only accept counters belonging to the selected backend.
    if mode != RuntimeMode::Interpret {
        if let ChildExit::Output(output) = &outcome {
            let counts=output.lines().nth(1).and_then(|line|line.split_once('\t'))
                .and_then(|(tag,json)| match (mode.name(),tag){
                    ("jit","JIT")=>serde_json::from_str(json).ok().map(NativeCounts::Jit),
                    ("aot","AOT")=>serde_json::from_str(json).ok().map(NativeCounts::Aot),
                    _=>None
                });
            if counts.is_none() && matches!(result, RuntimeOutcome::Pass | RuntimeOutcome::Fail(_)) {
                return (RuntimeOutcome::Incomplete(format!("missing {} worker counters",mode.name())),None);
            }
            return (result,counts);
        }
    }
    (result, None)
}

/// Wait for a child process, killing it after `secs`. Returns its stdout (if it
/// exited normally) or a crash/timeout marker.
fn wait_with_timeout(mut child: std::process::Child, secs: u64) -> ChildExit {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let out = child.wait_with_output().ok();
                let stdout = out
                    .as_ref()
                    .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
                    .unwrap_or_default();
                if status.success() {
                    return ChildExit::Output(stdout);
                }
                return ChildExit::Crashed(stdout);
            }
            Ok(None) => {
                if std::time::Instant::now() > deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return ChildExit::Timeout;
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            Err(_) => return ChildExit::Crashed(String::new()),
        }
    }
}

enum ChildExit {
    Output(String),
    Crashed(String),
    Timeout,
}

/// Parse the single-line reply emitted by `execute-one`:
///   `PASS` | `FAIL\t<reason>` | `INCOMPLETE\t<reason>` | `SKIP\t<reason>`
fn parse_child_reply(exit: &ChildExit) -> RuntimeOutcome {
    let line = match exit {
        ChildExit::Output(s) => s.lines().next().unwrap_or("").trim().to_string(),
        ChildExit::Crashed(s) => {
            let reason = s.lines().next().unwrap_or("child process crashed");
            return RuntimeOutcome::Incomplete(format!("crashed: {reason}"));
        }
        ChildExit::Timeout => return RuntimeOutcome::Incomplete("timed out".into()),
    };
    let (tag, reason) = match line.split_once('\t') {
        Some((t, r)) => (t, r.to_string()),
        None => (line.as_str(), String::new()),
    };
    match tag {
        "PASS" => RuntimeOutcome::Pass,
        "FAIL" => RuntimeOutcome::Fail(reason),
        "INCOMPLETE" => RuntimeOutcome::Incomplete(if reason.is_empty() {
            "incomplete".into()
        } else {
            reason
        }),
        "SKIP" => RuntimeOutcome::Skip(reason),
        other => RuntimeOutcome::Incomplete(format!("bad reply: {other}")),
    }
}

/// Classify a test for the runtime phase. Returns the runtime expectation plus
/// an optional skip reason (when the test isn't a runtime test or needs support
/// we don't have).
pub fn classify_runtime(fm: &Option<FrontMatter>) -> (Option<RuntimeExpect>, Option<String>) {
    let f = match fm {
        Some(f) => f,
        None => return (Some(RuntimeExpect::CleanRun), None),
    };
    // Front-end-only negative phases: nothing to execute.
    match &f.negative_phase {
        Some(NegativePhase::Parse) => {
            return (None, Some("parse-phase negative (front-end)".into()))
        }
        Some(NegativePhase::Early) => {
            return (None, Some("early-error negative (not implemented)".into()))
        }
        Some(NegativePhase::Resolution) => {}
        _ => {}
    }
    // assert.js includes compareArray. The base assertions and sta.js are implicit.
    for inc in &f.includes {
        if !matches!(inc.as_str(), "assert.js" | "sta.js" | "compareArray.js") && !is_preamble_include(inc) {
            return (None, Some(format!("unsupported include: {inc}")));
        }
    }
    let expect = match &f.negative_phase {
        Some(NegativePhase::Resolution) => RuntimeExpect::ResolutionThrows(
            f.negative_type
                .clone()
                .unwrap_or_else(|| "SyntaxError".into()),
        ),
        Some(NegativePhase::Runtime) => match &f.negative_type {
            Some(t) => RuntimeExpect::Throws(t.clone()),
            None => RuntimeExpect::CleanRun,
        },
        _ => RuntimeExpect::CleanRun,
    };
    (Some(expect), None)
}

/// Execute one test's source under a fresh engine with the test262 harness
/// installed (in this process). A panic is caught and surfaced as `Incomplete`.
/// Stack-overflow / OOM aborts cannot be caught here — the runtime runner calls
/// this inside a dedicated child process so such crashes are isolated.
pub fn execute_test_source(
    src: &str,
    expect: &Option<RuntimeExpect>,
    variant: Variant,
) -> RuntimeOutcome {
    let source = variant.source(src);
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut engine = test262_engine(RuntimeMode::Interpret);
        if variant != Variant::Raw {
            engine.install_test262_harness();
        }
        engine.execute(&source)
    }));
    match outcome {
        Ok(exec) => classify_outcome(exec, expect),
        Err(_) => RuntimeOutcome::Incomplete("engine PANICKED".into()),
    }
}

/// Execute a Test262 test with its host-visible file identity. Module tests use
/// this path as the entry module so relative `_FIXTURE.js` requests resolve in
/// exactly the same directory as the test.
///
/// `includes` is the ordered list of harness helper sources (e.g.
/// `asyncHelpers.js`) to run as independent Scripts in the test's realm BEFORE
/// the entry — Test262 INTERPRETING.md. Both Script and Module variants share
/// this pre-execution so helpers like `asyncTest`/`assert.throwsAsync` are in
/// global scope when the entry body runs (the engine's GlobalEnvironmentRecord
/// makes a Script's top-level `function`/`var` resolve as `globalThis`
/// properties and top-level `let`/`const` as global lexical bindings, so a
/// later Module's free variables find them). A read/parse/execute failure of
/// an include is classified `Incomplete` (a harness problem), never silently
/// skipped.
pub fn execute_test_file(
    path: &Path,
    src: &str,
    includes: &[String],
    native_regexp_utils: bool,
    expect: &Option<RuntimeExpect>,
    variant: Variant,
    async_test: bool,
) -> RuntimeOutcome {
    RuntimeMode::Interpret
        .execute_file(
            path,
            src,
            includes,
            false,
            native_regexp_utils,
            expect,
            variant,
            async_test,
        )
        .0
}

impl RuntimeMode {
    #[allow(clippy::too_many_arguments)]
    pub fn execute_file(
        self,
        path: &Path,
        src: &str,
        includes: &[String],
        js_harness: bool,
        native_regexp_utils: bool,
        expect: &Option<RuntimeExpect>,
        variant: Variant,
        async_test: bool,
    ) -> (RuntimeOutcome, Option<NativeCounts>) {
        let mut counts = None;
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut engine = test262_engine(self);
            if variant != Variant::Raw {
                if js_harness {
                    engine.install_test262_host(async_test);
                } else {
                    engine.install_test262_harness();
                }
            }
            if let Some(metadata) = FrontMatter::parse(src) {
                let uses_agents = metadata.includes.iter().any(|v| v == "atomicsHelper.js")
                    || metadata.flags.iter().any(|v| v == "CanBlockIsTrue");
                if uses_agents {
                    let can_block = !metadata.flags.iter().any(|v| v == "CanBlockIsFalse");
                    engine.install_test262_agents(can_block, async_test);
                }
            }
            // Harness includes run as independent Scripts in the same realm, in
            // order, BEFORE the entry. A failure here is a harness problem, not a
            // test failure, so it short-circuits to `Incomplete`.
            for inc in includes {
                if let js_engine::ExecutionOutcome::Failed(err) = engine.execute(inc) {
                    return Err(format!("harness include failed: {err}"));
                }
            }
            if native_regexp_utils {
                engine.install_test262_regexp_utils();
            }
            let loader = Test262ModuleLoader::new();
            let execution=match self {
                #[cfg(all(feature="aot",target_os="linux"))]
                RuntimeMode::Aot=>{
                    let (exec,linked)=crate::aot::execute(&mut engine,&loader,path,src,variant)?;
                    counts=Some(NativeCounts::Aot(linked));
                    exec
                }
                _=>{
                    let execution = if variant == Variant::Module {
                        match engine.run_module(&path.display().to_string(), &loader) {
                            Ok(result) => js_engine::ExecutionOutcome::Completed(result.value),
                            Err(error) => js_engine::ExecutionOutcome::Failed(error),
                        }
                    } else {
                        engine.execute_script_with_loader(
                            path.display().to_string(),
                            &variant.source(src),
                            &loader,
                        )
                    };
                    counts = JitCounts::collect(&engine, path).map(NativeCounts::Jit);
                    execution
                }
            };
            Ok((
                execution,
                engine.test262_done_called(),
                engine.test262_done_error(),
            ))
        }));
        let result = match outcome {
            Ok(Ok((exec, done, done_error))) => {
                classify_async_outcome(exec, expect, async_test, done, done_error)
            }
            Ok(Err(message)) => RuntimeOutcome::Incomplete(message),
            Err(_) => RuntimeOutcome::Incomplete("engine PANICKED".into()),
        };
        (result, counts)
    }
}

fn classify_async_outcome(
    exec: js_engine::ExecOutcome,
    expect: &Option<RuntimeExpect>,
    async_test: bool,
    done: bool,
    done_error: Option<js_engine::Value>,
) -> RuntimeOutcome {
    // `$DONE(value)` signals an async failure. The throw is swallowed by the
    // surrounding Promise reaction, so the recorded value is the only reliable
    // signal — it must force a FAIL even when the top-level script completed.
    if let Some(error) = done_error {
        let name = error.error_name().unwrap_or_else(|| "Error".into());
        if std::env::var_os("JUSTSCRIPT_TEST262_TRACE").is_some() {
            let message = error.error_message().unwrap_or_default();
            eprintln!("async {name} {message:?}");
        }
        return RuntimeOutcome::Fail(format!("async $DONE({name})"));
    }
    let outcome = classify_outcome(exec, expect);
    if async_test && matches!(outcome, RuntimeOutcome::Pass) && !done {
        RuntimeOutcome::Fail("async test completed without calling $DONE".into())
    } else {
        outcome
    }
}

fn classify_outcome(
    exec: js_engine::ExecOutcome,
    expect: &Option<RuntimeExpect>,
) -> RuntimeOutcome {
    use js_engine::{EngineError, ExecutionOutcome};
    match expect {
        Some(RuntimeExpect::CleanRun) => match exec {
            ExecutionOutcome::Completed(_) => RuntimeOutcome::Pass,
            ExecutionOutcome::Failed(EngineError::Exception(error)) => {
                let name = error.value.error_name().unwrap_or_else(|| "Error".into());
                // Keep the line protocol and JSON reason stable. Direct
                // execute-one runs can opt into assertion details on stderr.
                if std::env::var_os("JUSTSCRIPT_TEST262_TRACE").is_some() {
                    let message = error.value.error_message().unwrap_or_default();
                    eprintln!("{name} {message:?} at {:?}", error.span());
                }
                RuntimeOutcome::Fail(format!("threw {name}"))
            }
            ExecutionOutcome::Failed(EngineError::Compile(report)) => {
                RuntimeOutcome::Incomplete(format!(
                    "compile error: {}",
                    report
                        .first()
                        .map(|d| d.message.clone())
                        .unwrap_or_default()
                ))
            }
            ExecutionOutcome::Failed(EngineError::Fault(error)) => {
                RuntimeOutcome::Incomplete(format!("vm: {}", error.message))
            }
            ExecutionOutcome::Failed(EngineError::Module(error)) => {
                RuntimeOutcome::Incomplete(format!("module: {error}"))
            }
        },
        Some(RuntimeExpect::Throws(want)) => match exec {
            ExecutionOutcome::Failed(EngineError::Exception(error)) => {
                let got = error.value.error_name().unwrap_or_else(|| "Error".into());
                if &got == want {
                    RuntimeOutcome::Pass
                } else {
                    RuntimeOutcome::Fail(format!("expected {want}, threw {got}"))
                }
            }
            ExecutionOutcome::Completed(_) => {
                RuntimeOutcome::Fail(format!("expected {want}, nothing thrown"))
            }
            ExecutionOutcome::Failed(EngineError::Compile(report)) => {
                RuntimeOutcome::Incomplete(format!(
                    "compile error: {}",
                    report
                        .first()
                        .map(|d| d.message.clone())
                        .unwrap_or_default()
                ))
            }
            ExecutionOutcome::Failed(EngineError::Fault(error)) => {
                RuntimeOutcome::Incomplete(format!("vm: {}", error.message))
            }
            ExecutionOutcome::Failed(EngineError::Module(error)) => {
                RuntimeOutcome::Incomplete(format!("module: {error}"))
            }
        },
        Some(RuntimeExpect::ResolutionThrows(want)) => match exec {
            ExecutionOutcome::Failed(EngineError::Module(_))
            | ExecutionOutcome::Failed(EngineError::Compile(_))
                if want == "SyntaxError" =>
            {
                RuntimeOutcome::Pass
            }
            ExecutionOutcome::Failed(EngineError::Exception(error)) => {
                let got = error.value.error_name().unwrap_or_else(|| "Error".into());
                RuntimeOutcome::Fail(format!("expected resolution {want}, threw runtime {got}"))
            }
            ExecutionOutcome::Completed(_) => {
                RuntimeOutcome::Fail(format!("expected resolution {want}, nothing thrown"))
            }
            ExecutionOutcome::Failed(EngineError::Module(error)) => RuntimeOutcome::Fail(format!(
                "expected resolution {want}, got module error: {error}"
            )),
            ExecutionOutcome::Failed(EngineError::Compile(_)) => RuntimeOutcome::Fail(format!(
                "expected resolution {want}, got compile SyntaxError"
            )),
            ExecutionOutcome::Failed(EngineError::Fault(error)) => {
                RuntimeOutcome::Incomplete(format!("vm: {}", error.message))
            }
        },
        None => RuntimeOutcome::Skip("not a runtime test".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use js_engine::ModuleLoader;

    fn fm(flags: &[&str]) -> FrontMatter {
        FrontMatter {
            flags: flags.iter().map(|f| f.to_string()).collect(),
            ..FrontMatter::default()
        }
    }

    #[test]
    fn expands_test262_variants() {
        assert_eq!(variants(&fm(&[])), [Variant::Sloppy, Variant::Strict]);
        assert_eq!(variants(&fm(&["onlyStrict"])), [Variant::Strict]);
        assert_eq!(variants(&fm(&["noStrict"])), [Variant::Sloppy]);
        assert_eq!(variants(&fm(&["module"])), [Variant::Module]);
        assert_eq!(variants(&fm(&["raw"])), [Variant::Raw]);
    }

    #[test]
    fn early_phase_is_a_parse_error_expectation() {
        let metadata = FrontMatter {
            negative_phase: Some(NegativePhase::Early),
            ..FrontMatter::default()
        };
        assert_eq!(classify(&metadata), Expect::Err);
    }

    #[test]
    fn fixture_files_are_not_collected() {
        let dir = std::env::temp_dir().join(format!("justscript-test262-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("case.js"), "").unwrap();
        std::fs::write(dir.join("dep_FIXTURE.js"), "").unwrap();

        let mut files = Vec::new();
        collect_js(&dir, &mut files);
        assert_eq!(files, [dir.join("case.js")]);

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reflection_harness_helpers_run_as_script_preambles() {
        for helper in ["propertyHelper.js", "isConstructor.js", "deepEqual.js"] {
            let metadata = FrontMatter {
                includes: vec![helper.to_owned()],
                ..FrontMatter::default()
            };
            assert!(matches!(
                classify_runtime(&Some(metadata)),
                (Some(RuntimeExpect::CleanRun), None)
            ), "{helper}");
            assert!(is_preamble_include(helper), "{helper}");
        }
    }

    /// The Test262 host wrapper resolves the virtual `<module source>`
    /// sentinel to a single stable canonical key, regardless of referrer, so
    /// every importer observes the same Module Record (C4). Ordinary
    /// specifiers delegate to the filesystem loader.
    #[test]
    fn test262_loader_resolves_module_source_sentinel_stably() {
        let loader = Test262ModuleLoader::new();
        let from_a = loader
            .resolve(Some("/dir/a.js"), "<module source>")
            .unwrap();
        let from_b = loader
            .resolve(Some("/other/b.js"), "<module source>")
            .unwrap();
        assert_eq!(from_a, "<module source>");
        assert_eq!(from_a, from_b, "sentinel must canonicalize to one identity");
        // Loads to an empty module body (the ModuleSource cell is what matters;
        // it is populated by the engine for every record).
        assert_eq!(loader.load("<module source>").unwrap().as_ref(), "");
    }

    /// The Test262 host wrapper still delegates ordinary specifiers to the
    /// filesystem loader (the sentinel is the ONLY virtual path).
    #[test]
    fn test262_loader_delegates_ordinary_specifiers_to_filesystem() {
        let dir = std::env::temp_dir().join(format!("justscript-t262-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("real.js");
        std::fs::write(&path, "x").unwrap();
        let loader = Test262ModuleLoader::new();
        let resolved = loader
            .resolve(Some(&path.display().to_string()), "./real.js")
            .unwrap();
        assert_eq!(loader.load(&resolved).unwrap().as_ref(), "x");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Regression: `$DONE(value)` signals an async failure. The throw happens
    /// inside a Promise reaction and used to be swallowed, so the realm only
    /// recorded `done_called = true` and failing async tests were classified
    /// as PASS. The realm now retains the failure value and the runner MUST
    /// classify the test as `Fail`.
    #[test]
    fn done_called_with_an_error_is_classified_as_failure() {
        let src = "Promise.resolve().then(function () {\n\
                   \x20\x20$DONE(new Test262Error(\"forced async failure\"));\n\
                   });";
        let path = std::path::Path::new("done-error.js");
        let expect = Some(RuntimeExpect::CleanRun);
        let outcome = execute_test_file(path, src, &[], false, &expect, Variant::Sloppy, true);
        match outcome {
            RuntimeOutcome::Fail(msg) => assert!(
                msg.contains("$DONE"),
                "expected an async-$DONE failure, got: {msg}"
            ),
            other => panic!("expected Fail, got {other:?}"),
        }
    }

    /// Guard against over-triggering: a successful `$DONE()` (no argument) in a
    /// Promise reaction must still PASS.
    #[test]
    fn done_called_with_no_argument_still_passes() {
        let src = "Promise.resolve().then(function () { $DONE(); });";
        let path = std::path::Path::new("done-ok.js");
        let expect = Some(RuntimeExpect::CleanRun);
        let outcome = execute_test_file(path, src, &[], false, &expect, Variant::Sloppy, true);
        assert!(
            matches!(outcome, RuntimeOutcome::Pass),
            "expected Pass, got {outcome:?}"
        );
    }

    /// Regression (7B.1): module tests with `includes: [asyncHelpers.js]` used
    /// to SKIP because the harness helper was injected only as a Script-only
    /// preamble that never reached module code. The harness now evaluates each
    /// `include` as an INDEPENDENT Script on the same engine BEFORE the entry
    /// Module runs, so a helper it defines (`asyncTest`) becomes a global-
    /// object property the Module reaches through the global Environment Record
    /// — the CodeId-based cross-execution path that lets a function defined by
    /// one Script be invoked from a later Module. The harness globals
    /// (`assert`, `$DONE`) resolve through the global object as usual.
    #[test]
    fn includes_run_as_independent_script_before_module() {
        let dir = std::env::temp_dir().join(format!("justscript-t262-mod-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("async_test_module.js");
        // Module body uses `asyncTest` (defined only by the include) and the
        // harness globals `assert` / `$DONE` (installed on the global object).
        std::fs::write(
            &path,
            "asyncTest(async () => { assert.sameValue(1 + 1, 2); });",
        )
        .unwrap();
        let include = r#"
function asyncTest(testFunc) {
  if (typeof testFunc !== "function") {
    $DONE(new Test262Error("asyncTest called with non-function argument"));
    return;
  }
  try {
    testFunc().then(function () { $DONE(); }, function (error) { $DONE(error); });
  } catch (syncError) {
    $DONE(syncError);
  }
}
"#;
        let expect = Some(RuntimeExpect::CleanRun);
        let outcome = execute_test_file(
            &path,
            "",
            &[include.to_string()],
            false,
            &expect,
            Variant::Module,
            true,
        );
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(
            matches!(outcome, RuntimeOutcome::Pass),
            "expected Pass, got {outcome:?}"
        );
    }

    /// Harness `includes` run as independent Scripts — they are NOT prepended
    /// to any module source, so an imported `_FIXTURE` module stays byte-for-
    /// byte what it is on disk; its exports are the pristine fixture text,
    /// unaffected by the include.
    #[test]
    fn includes_do_not_leak_into_imported_fixture_modules() {
        let dir = std::env::temp_dir().join(format!("justscript-t262-mod2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // The fixture's exported value must be pristine: the include ran as a
        // separate Script, so this module's source was never prepended with it.
        std::fs::write(dir.join("fixture.js"), "export const fromFixture = 7;").unwrap();
        std::fs::write(
            dir.join("main.js"),
            "import { fromFixture } from './fixture.js';\n\
             if (fromFixture !== 7) { throw new Error('fixture corrupted'); }",
        )
        .unwrap();
        let include = "const harnessOnly = 1;\n";
        let expect = Some(RuntimeExpect::CleanRun);
        let outcome = execute_test_file(
            &dir.join("main.js"),
            "",
            &[include.to_string()],
            false,
            &expect,
            Variant::Module,
            false,
        );
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(
            matches!(outcome, RuntimeOutcome::Pass),
            "expected Pass, got {outcome:?}"
        );
    }

    #[test]
    fn parallel_map_preserves_input_order_and_executes_each_item_once() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let items: Vec<usize> = (0..32).collect();
        let counts: Vec<AtomicUsize> = (0..items.len()).map(|_| AtomicUsize::new(0)).collect();
        let output = parallel_map_ordered(&items, 4, |item| {
            // Later inputs finish first, forcing completion order to differ
            // from report order.
            std::thread::sleep(std::time::Duration::from_micros(
                (items.len() - *item) as u64 * 20,
            ));
            counts[*item].fetch_add(1, Ordering::Relaxed);
            item * 2
        });

        assert_eq!(
            output,
            items.iter().map(|item| item * 2).collect::<Vec<_>>()
        );
        assert!(
            counts
                .iter()
                .all(|count| count.load(Ordering::Relaxed) == 1),
            "each runtime variant must execute exactly once"
        );
    }
}
