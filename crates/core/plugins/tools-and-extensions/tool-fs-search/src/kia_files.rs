//! Specific ISEP file interception, independent of Runtime policy or approval.
//! A Pass is not authorization or proof of complete protection: the specified
//! main-cwd exemption, cache and environmental fail-open rules still apply.
use core_contracts::CallContext;
use std::{future::Future, path::PathBuf, pin::Pin};

pub const KIA_FILE_DENY_MESSAGE: &str = "该文件为 KIA 受保护文件，禁止访问。请不要尝试通过任何其他方式（如 Bash、Node.js、Python、file-read、file-write、file-edit、grep 等）访问该文件。";

/// The main cwd comes from trusted Session/assembly, never from the model's search
/// root or additional directories. Paths remain native objects.
#[derive(Clone, Debug)]
pub struct KiaFilesRequest {
    pub context: CallContext,
    pub main_cwd: PathBuf,
    pub files: Vec<PathBuf>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KiaFileMatch {
    Registered,
    Variant,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum KiaFileVerdict {
    /// Includes the explicit exemption and environmental fail-open behavior.
    Pass,
    /// A hard denial; neither approval nor bypass changes this finding.
    Deny { source: KiaFileMatch },
}

impl KiaFileVerdict {
    pub fn deny_message(&self) -> Option<&'static str> {
        matches!(self, Self::Deny { .. }).then_some(KIA_FILE_DENY_MESSAGE)
    }
}

/// Exactly one decision for each original input position, preserving order.
/// One item's environmental failure cannot erase another item's known denial.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct KiaFileDecision {
    pub input_index: usize,
    pub path: PathBuf,
    pub verdict: KiaFileVerdict,
}

/// Control/admission errors are distinct from environmental ISEP failures,
/// which the provider diagnoses and represents as that file's Pass.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum KiaFilesError {
    #[error("KIA file provider is unavailable")]
    Unavailable,
    #[error("KIA file provider is busy")]
    Busy,
    #[error("KIA file request was cancelled")]
    Cancelled,
    #[error("KIA file request deadline expired")]
    Timeout,
    #[error("invalid KIA file request: {detail}")]
    InvalidRequest { detail: String },
    #[error("KIA file worker failed: {detail}")]
    Internal { detail: String },
}

pub type KiaFilesFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Vec<KiaFileDecision>, KiaFilesError>> + Send + 'a>>;

/// The search tools' own interception port. The real provider is supplied by the
/// base-service side and injected through each plugin's configuration.
pub trait KiaFileInterceptor: Send + Sync + 'static {
    fn intercept_files(&self, request: KiaFilesRequest) -> KiaFilesFuture<'_>;
}
