//! Host CPU detection for JIT and portable, explicitly named AOT targets.

use cranelift_codegen::{isa, settings, settings::Configurable};
use std::fmt;
use target_lexicon::Triple;

pub use cranelift_codegen::isa::OwnedTargetIsa as Target;

#[derive(Debug, Clone, Eq, PartialEq)]
pub enum TargetError {
    InvalidTriple(String),
    Unavailable { triple: String, reason: String },
    Configuration { triple: String, reason: String },
}

impl fmt::Display for TargetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidTriple(s) => write!(f, "invalid or incomplete target triple {s:?}"),
            Self::Unavailable { triple, reason } => {
                write!(f, "unavailable target {triple}: {reason}")
            }
            Self::Configuration { triple, reason } => {
                write!(f, "cannot configure {triple}: {reason}")
            }
        }
    }
}

impl std::error::Error for TargetError {}

pub fn host_triple() -> String {
    Triple::host().to_string()
}

pub fn host_target() -> Result<Target, TargetError> {
    host_with_speed(false)
}

#[cfg(feature = "jit")]
pub(crate) fn optimized_host() -> Result<Target, TargetError> {
    host_with_speed(true)
}

fn host_with_speed(speed: bool) -> Result<Target, TargetError> {
    let builder = cranelift_native::builder().map_err(|reason| TargetError::Unavailable {
        triple: host_triple(),
        reason: reason.into(),
    })?;
    finish(builder, false, speed, false)
}

pub fn named_target(name: &str) -> Result<Target, TargetError> {
    // target-lexicon also accepts a lone architecture or an omitted OS.
    let triple = name
        .parse::<Triple>()
        .map_err(|_| TargetError::InvalidTriple(name.into()))?;
    if name.split('-').count() < 3
        || triple.architecture == target_lexicon::Architecture::Unknown
        || triple.operating_system == target_lexicon::OperatingSystem::Unknown
    {
        return Err(TargetError::InvalidTriple(name.into()));
    }
    let builder = isa::lookup(triple).map_err(|e| TargetError::Unavailable {
        triple: name.into(),
        reason: e.to_string(),
    })?;
    // AOT references the runtime and read-only data through relocations.
    finish(builder, true, true, false)
}

/// Very large top-level scripts have long overlapping live ranges for
/// their entry arguments. Backtracking can dominate startup on these.
#[cfg(feature = "jit")]
pub(crate) fn large_script_target() -> Result<Target, TargetError> {
    let builder = cranelift_native::builder().map_err(|reason| TargetError::Unavailable {
        triple: host_triple(),
        reason: reason.into(),
    })?;
    finish(builder, false, false, true)
}

fn finish(
    builder: isa::Builder,
    pic: bool,
    speed: bool,
    single_pass: bool,
) -> Result<Target, TargetError> {
    let mut flags = settings::builder();
    if single_pass {
        flags
            .set("regalloc_algorithm", "single_pass")
            .map_err(|e| TargetError::Configuration {
                triple: builder.triple().to_string(),
                reason: e.to_string(),
            })?;
    }
    if speed {
        flags
            .set("opt_level", "speed")
            .map_err(|e| TargetError::Configuration {
                triple: builder.triple().to_string(),
                reason: e.to_string(),
            })?;
    }
    if pic {
        flags
            .enable("is_pic")
            .map_err(|e| TargetError::Configuration {
                triple: builder.triple().to_string(),
                reason: e.to_string(),
            })?;
    }
    builder
        .finish(settings::Flags::new(flags))
        .map_err(|e| TargetError::Configuration {
            triple: builder.triple().to_string(),
            reason: e.to_string(),
        })
}
