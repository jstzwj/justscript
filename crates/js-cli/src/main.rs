//! The JustScript command-line: `run <file>` / `eval <code>` / `repl`, with an
//! `--mode` flag selecting the execution backend.

mod repl;

use clap::{Parser, Subcommand, ValueEnum};
use js_engine::{Engine, EngineConfig, EngineError, ExecutionMode};
use js_syntax::ProgramKind;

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
    /// Run a classic JavaScript file (Script goal).
    Run { path: String },
    /// Evaluate a source string.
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
    let mut config = EngineConfig {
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
    let mut engine = Engine::new(config);
    let result: Result<(), Box<dyn std::error::Error>> = match cli.cmd {
        Cmd::Run { path } => {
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
                "jit {:?}/{} {} calls={} compile_attempts={} native={} interpreted={} numeric_slow_paths={} fallbacks={:?}",
                f.code_id, f.function_index, f.name, f.calls, f.compilation_attempts,
                f.native_entries, f.interpreted_calls, f.numeric_slow_paths, f.fallbacks,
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
    if cfg!(feature = "jit") {
        println!("available backends: interpret (default), jit");
        println!("jit: feature enabled, native execution available");
    } else {
        println!("available backends: interpret (default)");
        println!("jit: feature disabled");
    }
    if cfg!(feature = "aot") {
        println!("aot: feature enabled, Cranelift IR available, object emission not implemented");
    } else {
        println!("aot: feature disabled");
    }
}
