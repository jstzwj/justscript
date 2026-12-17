//! Engine configuration.

/// Which backend a program is run with.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
pub enum ExecutionMode {
    /// Parse + AST-walk (TODO): the slowest but simplest path.
    AstWalk,
    /// Parse + compile to bytecode + interpret. The default baseline.
    #[default]
    Interpret,
    /// Parse + compile to bytecode + JIT-compile hot functions.
    Jit,
    /// Ahead-of-time compile to an object file (no execution).
    Aot,
}

/// Engine-wide configuration.
#[derive(Clone, Debug)]
pub struct EngineConfig {
    pub mode: ExecutionMode,
    /// For AOT: the target triple to emit for (`None` = host).
    pub target_triple: Option<String>,
    /// Whether to print diagnostics to stderr as they're produced.
    pub emit_diagnostics: bool,
    /// Maximum bytecode instructions executed by one interpreter run. The
    /// default bounds accidental infinite loops; conformance/stress hosts may
    /// raise it while retaining their own wall-clock timeout.
    pub max_steps: u64,
    /// In JIT mode, compile an ordinary function on this invocation.
    /// Zero and one both mean the first call. Script entries are always eager.
    pub jit_threshold: u64,
}

impl Default for EngineConfig {
    fn default() -> EngineConfig {
        EngineConfig {
            mode: ExecutionMode::Interpret,
            target_triple: None,
            emit_diagnostics: true,
            max_steps: 10_000_000,
            jit_threshold: 16,
        }
    }
}
