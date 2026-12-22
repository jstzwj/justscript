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
    let mut engine = Engine::new(config);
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
            run_once(&mut engine, &path, &src).map_err(Into::into)
        }
        Cmd::Eval { source } => run_once(&mut engine, "<eval>", &source).map_err(Into::into),
        Cmd::Repl => repl::run(&mut engine).map_err(Into::into),
        Cmd::Info => unreachable!(),
    };

    #[cfg(feature = "jit")]
    if cli.jit_stats {
        for f in engine.jit_stats() {
            eprintln!(
                "jit {:?}/{} {} calls={} compile_attempts={} native={} interpreted={} numeric_slow_paths={} ic_load_hits={} ic_store_hits={} ic_dense_hits={} ic_misses={} ic_fills={} call_ic_hits={} call_ic_misses={} call_ic_fills={} leaf_calls={} inlined_calls={} loop_iterations={} integer_branches={} field_updates={} element_adds={} field_adds={} elided_allocations={} osr_entries={} deoptimizations={} shared_code_hits={} fallbacks={:?}",
                f.code_id, f.function_index, f.name, f.calls, f.compilation_attempts,
                f.native_entries, f.interpreted_calls, f.numeric_slow_paths,
                f.property_ic.load_hits, f.property_ic.store_hits, f.property_ic.dense_hits,
                f.property_ic.misses, f.property_ic.fills, f.call_ic.hits, f.call_ic.misses, f.call_ic.fills, f.call_ic.leaf_calls,
                f.optimizations.inlined_calls, f.optimizations.loop_iterations,
                f.optimizations.integer_branches, f.optimizations.field_updates, f.optimizations.element_adds, f.optimizations.field_adds, f.optimizations.elided_allocations, f.osr_entries, f.deoptimizations, f.shared_code_hits, f.fallbacks,
            );
        }
    }

    if let Err(error) = result {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

fn run_once(engine: &mut Engine, name: &str, src: &str) -> Result<(), EngineError> {
    let result = engine.run_named(name, src, ProgramKind::Script)?;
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
