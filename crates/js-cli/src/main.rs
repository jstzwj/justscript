//! The JustScript command-line: `run <file>` / `eval <code>` / `repl`, with an
//! `--mode` flag selecting the execution backend.

#[cfg(feature = "aot")]
mod aot;
mod repl;

use clap::{Parser, Subcommand, ValueEnum};
use js_engine::{Engine, EngineConfig, EngineError, ExecutionMode};
use js_syntax::ProgramKind;
use std::path::PathBuf;

// 全局分配器:引擎的属性表/字符串/数组元素 churn + GC 析构 free 链在
// glibc malloc 下占 ~16%(perf 画像);mimalloc 的 thread-local free list
// 显著更快。只装在 CLI 二进制 —— js-runtime 保持可嵌入、不绑定分配器。
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[derive(Parser)]
#[command(name = "justscript", version, about = "Run JavaScript with JustScript")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,

    /// Select the backend. Run info to see which backends are available.
    #[arg(long, value_enum, global = true, default_value_t = ModeArg::Interpret)]
    mode: ModeArg,

    /// Per-invocation instruction-step budget (infinite-loop guard).
    /// `0` keeps the engine default; pass a large value to lift the guard
    /// (e.g. for benchmark workloads such as the V8 benchmark suite).
    #[arg(long, global = true, default_value_t = 0)]
    max_steps: u64,

    /// Write an AOT object to this path (required for AOT run and eval).
    #[arg(short = 'o', long, global = true)]
    output: Option<PathBuf>,

    /// Full AOT target triple. Defaults to this host.
    #[arg(long, global = true)]
    target: Option<String>,

    /// Compile ordinary functions on the Nth call in JIT mode (default 16).
    #[cfg(feature = "jit")]
    #[arg(long, global = true)]
    jit_threshold: Option<u64>,

    /// Print engine setup, frontend, JIT compilation and execution times on stderr.
    #[arg(long, global = true)]
    timings: bool,

    /// Print cumulative per-function JIT statistics to stderr on exit.
    #[cfg(feature = "jit")]
    #[arg(long, global = true)]
    jit_stats: bool,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run or compile a JavaScript file.
    Run {
        path: String,
        /// Use the Module goal and resolve imports relative to this file.
        #[arg(long)]
        module: bool,
    },
    /// Evaluate or compile a source string.
    Eval { source: String },
    /// Evaluate successive inputs in one engine until EOF.
    Repl,
    /// Print version and backend info.
    Info,
}

#[derive(Copy, Clone, Debug, ValueEnum)]
enum ModeArg {
    Interpret,
    Jit,
    Aot,
}

impl ModeArg {
    fn to_mode(self) -> ExecutionMode {
        match self {
            ModeArg::Interpret => ExecutionMode::Interpret,
            ModeArg::Jit => ExecutionMode::Jit,
            ModeArg::Aot => ExecutionMode::Aot,
        }
    }
}

fn main() {
    let cli = Cli::parse();
    if (cli.output.is_some() || cli.target.is_some())
        && !(matches!(cli.mode, ModeArg::Aot)
            && matches!(cli.cmd, Cmd::Run { .. } | Cmd::Eval { .. }))
    {
        eprintln!("error: --output and --target require --mode aot with run or eval");
        std::process::exit(1);
    }
    if cli.timings
        && (matches!(cli.mode, ModeArg::Aot)
            || !matches!(cli.cmd, Cmd::Eval { .. } | Cmd::Run { module: false, .. }))
    {
        eprintln!("error: --timings requires eval or a classic script in interpreter or JIT mode");
        std::process::exit(1);
    }
    let mut config = EngineConfig {
        target_triple: cli.target,
        mode: cli.mode.to_mode(),
        ..EngineConfig::default()
    };
    if cli.max_steps > 0 {
        config.max_steps = cli.max_steps;
    }

    #[cfg(feature = "jit")]
    if let Some(threshold) = cli.jit_threshold {
        config.jit_threshold = threshold;
    }
    if matches!(cli.cmd, Cmd::Info) {
        print_info();
        return;
    }
    #[cfg(feature = "aot")]
    if matches!(cli.mode, ModeArg::Aot) && !matches!(cli.cmd, Cmd::Repl) {
        if let Err(error) = aot::emit(&Engine::new(config), cli.cmd, cli.output.as_deref()) {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    let setup = cli.timings.then(std::time::Instant::now);
    let mut engine = Engine::new(config);
    let setup = setup.map(|s| s.elapsed());
    let result: Result<(), Box<dyn std::error::Error>> = match cli.cmd {
        Cmd::Run { path, module: true } => engine
            .run_module(&path, &js_engine::FileModuleLoader)
            .map(|result| println!("{:?}", result.value))
            .map_err(Into::into),
        Cmd::Run {
            path,
            module: false,
        } => {
            let src = match std::fs::read_to_string(&path) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("error: cannot read {path}: {e}");
                    std::process::exit(1);
                }
            };
            run_once(&mut engine, &path, &src, setup).map_err(Into::into)
        }
        Cmd::Eval { source } => run_once(&mut engine, "<eval>", &source, setup).map_err(Into::into),
        Cmd::Repl => repl::run(&mut engine).map_err(Into::into),
        Cmd::Info => unreachable!(),
    };

    #[cfg(feature = "jit")]
    if cli.jit_stats {
        for f in engine.jit_stats() {
            eprintln!(
                "jit {:?}/{} {} calls={} compile_attempts={} native={} interpreted={} numeric_slow_paths={} ic_load_hits={} ic_store_hits={} ic_dense_hits={} ic_misses={} ic_fills={} call_ic_hits={} call_ic_misses={} call_ic_fills={} leaf_calls={} compact_methods={} inlined_calls={} initializer_inlines={} loop_iterations={} integer_branches={} field_updates={} element_adds={} field_adds={} elided_allocations={} osr_entries={} deoptimizations={} shared_code_hits={} region_entries={} region_iterations={} type_samples={} trace_compilations={} trace_compile_failures={} trace_entries={} trace_iterations={} trace_deopts={} trace_widenings={} function_compilations={} function_compile_failures={} function_entries={} function_bailouts={} function_inlines={} frame_elisions={} shape_hits={} argument_compilations={} argument_entries={} argument_bailouts={} resident_calls={} forwarded_calls={} prototype_hits={} polymorphic_inlines={} method_calls={} trace_stores={} fold_iterations={} fallbacks={:?}",
                f.code_id, f.function_index, f.name, f.calls, f.compilation_attempts,
                f.native_entries, f.interpreted_calls, f.numeric_slow_paths,
                f.property_ic.load_hits, f.property_ic.store_hits, f.property_ic.dense_hits,
                f.property_ic.misses, f.property_ic.fills, f.call_ic.hits, f.call_ic.misses, f.call_ic.fills, f.call_ic.leaf_calls, f.call_ic.compact_methods,
                f.optimizations.inlined_calls, f.optimizations.initializer_inlines, f.optimizations.loop_iterations,
                f.optimizations.integer_branches, f.optimizations.field_updates, f.optimizations.element_adds, f.optimizations.field_adds, f.optimizations.elided_allocations, f.osr_entries, f.deoptimizations, f.shared_code_hits, f.region_entries, f.region_iterations, f.type_samples, f.trace_compilations, f.trace_compile_failures, f.trace_entries, f.trace_iterations, f.trace_deopts, f.trace_widenings, f.function_compilations, f.function_compile_failures, f.function_entries, f.function_bailouts, f.function_inlines, f.frame_elisions, f.shape_hits, f.argument_compilations, f.argument_entries, f.argument_bailouts, f.resident_calls, f.forwarded_calls, f.property_ic.prototype_hits, f.polymorphic_inlines, f.method_calls, f.trace_stores, f.optimizations.fold_iterations, f.fallbacks,
            );
        }
    }

    if let Err(error) = result {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

fn run_once(
    engine: &mut Engine,
    name: &str,
    src: &str,
    setup: Option<std::time::Duration>,
) -> Result<(), EngineError> {
    let result = if let Some(setup) = setup {
        let start = std::time::Instant::now();
        let (result, frontend) = engine.run_script_timed(name, src)?;
        let total = start.elapsed();
        // This CLI path creates a fresh engine for exactly one script.
        #[cfg(feature = "jit")]
        let jit: std::time::Duration = engine.jit_stats().iter().map(|f| f.compilation_time).sum();
        #[cfg(not(feature = "jit"))]
        let jit = std::time::Duration::ZERO;
        let execution = total.saturating_sub(frontend + jit);
        eprintln!(
            "timings setup_ns={} frontend_ns={} jit_ns={} execution_ns={}",
            setup.as_nanos(),
            frontend.as_nanos(),
            jit.as_nanos(),
            execution.as_nanos()
        );
        result
    } else {
        engine.run_named(name, src, ProgramKind::Script)?
    };
    println!("{:?}", result.value);
    Ok(())
}

fn print_info() {
    println!("justscript {}", env!("CARGO_PKG_VERSION"));
    let mut backends = vec!["interpret (default)"];
    if cfg!(feature = "jit") {
        backends.push("jit");
    }
    if cfg!(feature = "aot") {
        backends.push("aot");
    }
    println!("available backends: {}", backends.join(", "));
    if cfg!(feature = "jit") {
        println!("jit: feature enabled, native execution available");
    } else {
        println!("jit: feature disabled");
    }
    if cfg!(feature = "aot") {
        println!("aot: feature enabled, object emission available");
    } else {
        println!("aot: feature disabled");
    }
}
