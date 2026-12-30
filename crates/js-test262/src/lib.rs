//! test262 parse-phase conformance harness.
//!
//! Walks a directory of test262 tests, reads each test's frontmatter, and
//! checks that [`js_parser`] agrees with the expected parse outcome:
//! - `negative.phase: parse` → the source must fail to parse (ExpectErr),
//! - everything else (including `runtime`/`resolution` negatives, which only
//!   fail at runtime) → the source must parse successfully (ExpectOk),
//! - `negative.phase: early` → the source must fail static-semantic checks,
//!
//! The result distinguishes **false accepts** (we parse code that must be
//! rejected — pure correctness bugs) from **false rejects** (gaps + bugs in
//! constructs we don't yet support).

#[cfg(all(feature = "aot", target_os = "linux"))]
mod aot;
pub mod frontmatter;
pub mod runner;

pub use frontmatter::{FrontMatter, NegativePhase};
pub use runner::{
    classify_runtime, execute_test_file, execute_test_source, is_preamble_include, run,
    run_runtime, run_runtime_with_jobs, run_runtime_with_mode, AotCounts, Expect, JitCounts, NativeCounts, Outcome,
    RuntimeExpect, RuntimeMode, RuntimeOutcome, RuntimeResult, RuntimeStats, Stats, TestResult,
    Variant,
};
