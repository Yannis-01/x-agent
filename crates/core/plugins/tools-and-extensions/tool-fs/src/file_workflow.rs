//! File tool preflight. The canonical FS owns I/O; this domain owns authorization.
//! Read/Write/Edit create no model knowledge or OCC proof.
mod control;
mod path;
pub(crate) use control::FileControl;
pub(crate) use path::{expand, normalize, unc};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tool_execution_contracts::ToolRuntimeError;

/// Explicit immutable path grants from trusted assembly. A cwd is only a path
/// resolution base. Deny roots win; no root grant is inferred from a KIA Pass.
/// Windows denies conservatively include native ordinal case aliases. Allow
/// matching is unchanged, and comparison never establishes filesystem identity.
#[derive(Clone, Debug)]
pub struct ReadPathGrants {
    roots: GrantRoots,
}
#[derive(Clone, Debug)]
struct GrantRoots {
    allowed: Vec<PathBuf>,
    denied: Vec<PathBuf>,
}
impl ReadPathGrants {
    pub fn new(allowed: Vec<PathBuf>, denied: Vec<PathBuf>) -> Result<Self, ToolRuntimeError> {
        Ok(Self {
            roots: GrantRoots::new(allowed, denied)?,
        })
    }
    pub(crate) fn allows(&self, target: &Path) -> bool {
        self.roots.allows(target)
    }
}
/// Explicit write grants from trusted assembly. Read grants cannot be converted
/// into this type; neither cwd nor a KIA Pass grants permission to create files.
/// Denies use the same conservative native Windows aliases as Read; allow
/// matching is unchanged and does not establish filesystem identity.
/// ```compile_fail
/// use codeagent_plugin_tool_fs::{ReadPathGrants, WriteOptions};
/// fn configure(cwd: std::path::PathBuf, read: ReadPathGrants) {
///     let _ = WriteOptions::new(cwd, read);
/// }
/// ```
#[derive(Clone, Debug)]
pub struct WritePathGrants {
    roots: GrantRoots,
}
impl WritePathGrants {
    pub fn new(allowed: Vec<PathBuf>, denied: Vec<PathBuf>) -> Result<Self, ToolRuntimeError> {
        Ok(Self {
            roots: GrantRoots::new(allowed, denied)?,
        })
    }
    pub(crate) fn allows(&self, target: &Path) -> bool {
        self.roots.allows(target)
    }
}
impl GrantRoots {
    fn new(allowed: Vec<PathBuf>, denied: Vec<PathBuf>) -> Result<Self, ToolRuntimeError> {
        let roots = |paths: Vec<PathBuf>| {
            paths
                .into_iter()
                .map(|p| {
                    if !p.is_absolute() {
                        return Err(invalid("path grants must be absolute"));
                    }
                    normalize(&p)
                })
                .collect::<Result<Vec<_>, _>>()
        };
        Ok(Self {
            allowed: roots(allowed)?,
            denied: roots(denied)?,
        })
    }
    fn allows(&self, target: &Path) -> bool {
        !self.denied.iter().any(|p| path::denied_by(target, p))
            && self.allowed.iter().any(|p| path::within(target, p))
    }
}
/// Trusted bounds for the create/overwrite branches of the Write and Edit tools.
/// Overwrite re-reads the target version within the same call; no model
/// read-state, backup/history or full encoding is implied.
#[derive(Clone, Debug)]
pub struct WriteOptions {
    pub main_cwd: PathBuf,
    pub home: Option<PathBuf>,
    pub grants: WritePathGrants,
    /// Domain input bound; the canonical provider may impose a smaller bound.
    pub max_content_bytes: usize,
    /// A diff may display a UTF-8 prefix without implying model knowledge.
    pub max_preview_bytes: usize,
    pub cancellation_poll: Duration,
}
impl WriteOptions {
    pub fn new(main_cwd: PathBuf, grants: WritePathGrants) -> Self {
        Self {
            main_cwd,
            home: None,
            grants,
            max_content_bytes: 16 * 1024 * 1024,
            max_preview_bytes: 256 * 1024,
            cancellation_poll: Duration::from_millis(2),
        }
    }
    pub(crate) fn validate(&self) -> Result<(), ToolRuntimeError> {
        if !self.main_cwd.is_absolute()
            || self.home.as_ref().is_some_and(|p| !p.is_absolute())
            || !(1..isize::MAX as usize).contains(&self.max_content_bytes)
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
    pub grants: ReadPathGrants,
    pub max_output_tokens: u32,
    pub cancellation_poll: Duration,
}
impl ReadUtf8Options {
    pub fn new(main_cwd: PathBuf, grants: ReadPathGrants) -> Self {
        Self {
            main_cwd,
            home: None,
            grants,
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
