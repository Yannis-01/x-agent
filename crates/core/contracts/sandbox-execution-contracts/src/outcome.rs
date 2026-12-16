//! How a sandboxed command ended, independent of which sandbox ran it.

/// Why a sandboxed command stopped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EndReason {
    /// The command exited on its own.
    Exited,
    /// The command used up its time limit.
    Timeout,
    /// The command produced more output than allowed.
    OutputLimit,
    /// The sandbox reported a failure of its own.
    SandboxError(String),
}

/// The result of one sandboxed run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SandboxRunOutcome {
    pub exit_code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    /// Some output was not kept.
    pub truncated: bool,
    pub timed_out: bool,
    pub cancelled: bool,
    pub end_reason: Option<EndReason>,
    /// How long the command ran, when the sandbox measured it.
    pub elapsed_ms: Option<u64>,
    /// Whether the whole process tree was reaped, when the sandbox reported it.
    pub reaped: Option<bool>,
    /// The sandbox's identifier of this run, when it has one.
    pub job_id: Option<String>,
}

impl SandboxRunOutcome {
    /// An outcome for a run the sandbox ended with `reason`.
    pub fn ended(end_reason: EndReason) -> Self {
        Self::with_reason(Some(end_reason))
    }

    fn with_reason(end_reason: Option<EndReason>) -> Self {
        Self {
            exit_code: None,
            stdout: Vec::new(),
            stderr: Vec::new(),
            truncated: false,
            timed_out: matches!(end_reason, Some(EndReason::Timeout)),
            cancelled: false,
            end_reason,
            elapsed_ms: None,
            reaped: None,
            job_id: None,
        }
    }
}