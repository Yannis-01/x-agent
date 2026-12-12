//! File tool preflight. The canonical FS owns I/O; this domain owns path
//! normalization and KIA interception. Directory authorization belongs to the
//! permission module. Read/Write/Edit create no model knowledge or OCC proof.
mod control;
mod path;
pub(crate) use control::FileControl;
pub(crate) use path::{expand, normalize, unc};
use std::{path::PathBuf, time::Duration};
use tool_execution_contracts::ToolRuntimeError;

/// Trusted bounds for the create/overwrite branches of the Write and Edit tools.
/// Overwrite re-reads the target version within the same call; no model
/// read-state, backup/history or full encoding is implied.
#[derive(Clone, Debug)]
pub struct WriteOptions {
    pub main_cwd: PathBuf,
    pub home: Option<PathBuf>,
    /// A diff may display a UTF-8 prefix without implying model knowledge.
    pub max_preview_bytes: usize,
    pub cancellation_poll: Duration,
}
impl WriteOptions {
    pub fn new(main_cwd: PathBuf) -> Self {
        Self {
            main_cwd,
            home: None,
            max_preview_bytes: 256 * 1024,
            cancellation_poll: Duration::from_millis(2),
        }
    }
    pub(crate) fn validate(&self) -> Result<(), ToolRuntimeError> {
        if !self.main_cwd.is_absolute()
            || self.home.as_ref().is_some_and(|p| !p.is_absolute())
            || !(1..isize::MAX as usize).contains(&self.max_preview_bytes)
            || self.cancellation_poll.is_zero()
            || self.cancellation_poll > Duration::from_secs(1)
        {
            return Err(invalid(
                "Write requires absolute trusted directories and finite positive limits",
            ));
        }
        normalize(&self.main_cwd)?;
        if let Some(home) = &self.home {
            normalize(home)?;
        }
        Ok(())
    }
}
/// Text reader limits come from trusted assembly, never model parameters.
#[derive(Clone, Debug)]
pub struct ReadUtf8Options {
    pub main_cwd: PathBuf,
    pub home: Option<PathBuf>,
    pub max_output_tokens: u32,
    pub cancellation_poll: Duration,
}
impl ReadUtf8Options {
    pub fn new(main_cwd: PathBuf) -> Self {
        Self {
            main_cwd,
            home: None,
            max_output_tokens: 25_000,
            cancellation_poll: Duration::from_millis(2),
        }
    }
    pub(crate) fn validate(&self) -> Result<(), ToolRuntimeError> {
        if !self.main_cwd.is_absolute()
            || self.home.as_ref().is_some_and(|p| !p.is_absolute())
            || !(1..=100_000).contains(&self.max_output_tokens)
            || self.cancellation_poll.is_zero()
            || self.cancellation_poll > Duration::from_secs(1)
        {
            return Err(invalid(
                "Read requires absolute trusted directories and finite positive limits",
            ));
        }
        normalize(&self.main_cwd)?;
        if let Some(home) = &self.home {
            normalize(home)?;
        }
        Ok(())
    }
}
fn invalid(detail: &str) -> ToolRuntimeError {
    ToolRuntimeError::InvalidDefinition {
        detail: detail.into(),
    }
}
