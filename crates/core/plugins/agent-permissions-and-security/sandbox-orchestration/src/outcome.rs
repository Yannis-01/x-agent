//! 把沙箱返回的结果整理成命令工具的输出。
//!
//! 输出的格式来自共享契约，与命令工具自己执行时返回的完全相同，所以模型
//! 和客户端不需要区分命令是在哪里执行的。

use sandbox_execution_contracts::{EndReason, SandboxRunOutcome};
use shell_contracts::{ShellOutcome, ShellToolOutput};

/// 沙箱结果对应的命令工具输出。
pub fn tool_output(outcome: &SandboxRunOutcome, command_name: Option<String>) -> ShellToolOutput {
    ShellToolOutput::foreground(&shell_outcome(outcome), command_name)
}

/// 沙箱结果对应的 Shell 结果。
pub fn shell_outcome(outcome: &SandboxRunOutcome) -> ShellOutcome {
    ShellOutcome {
        exit_code: outcome.exit_code,
        signal: None,
        stdout: String::from_utf8_lossy(&outcome.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&outcome.stderr).into_owned(),
        truncated: outcome.truncated,
        timed_out: outcome.timed_out,
        cancelled: outcome.cancelled,
    }
}

/// 随结果返回的执行说明：用了哪种沙箱和模式，哪些规则没有生效。
pub fn execution_summary(summary: ExecutionSummary<'_>) -> serde_json::Value {
    let mut value = serde_json::json!({
        "sandboxed": summary.sandboxed,
        "dropped": summary.dropped.iter().copied().map(kind_name).collect::<Vec<_>>(),
    });
    if let Some(implementation) = summary.implementation {
        value["implementation"] = serde_json::json!(implementation);
    }
    if let Some(mode) = summary.mode {
        value["mode"] = serde_json::json!(mode);
    }
    if let Some(reason) = summary.end_reason {
        value["endReason"] = serde_json::json!(reason);
    }
    value
}

/// 沙箱不可用、命令改为在沙箱外执行时的说明：没有进沙箱，以及原因。
pub fn outside_summary() -> serde_json::Value {
    serde_json::json!({
        "sandboxed": false,
        "reason": "sandbox_unavailable",
    })
}

/// 一次执行的说明材料。
#[derive(Debug, Default)]
pub struct ExecutionSummary<'a> {
    pub sandboxed: bool,
    pub implementation: Option<&'a str>,
    pub mode: Option<&'a str>,
    pub dropped: &'a [sandbox_execution_contracts::RestrictionKind],
    pub end_reason: Option<&'a str>,
}

impl<'a> ExecutionSummary<'a> {
    /// 一次在 `assessment` 所选沙箱里的执行。
    pub fn sandboxed(
        assessment: &'a SandboxAssessment,
        outcome: &'a SandboxRunOutcome,
    ) -> Self {
        Self {
            sandboxed: true,
            implementation: Some(match assessment.implementation {
                sandbox_execution_contracts::Implementation::HyperShell => "hypershell",
                sandbox_execution_contracts::Implementation::WinRestricted => "win_restricted",
            }),
            mode: assessment.required_mode.map(|mode| match mode {
                sandbox_execution_contracts::Mode::Elevated => "elevated",
                sandbox_execution_contracts::Mode::Unelevated => "unelevated",
            }),
            dropped: &assessment.unsupported,
            end_reason: outcome.end_reason.as_ref().map(end_reason_name),
        }
    }
}

fn kind_name(kind: sandbox_execution_contracts::RestrictionKind) -> &'static str {
    use sandbox_execution_contracts::RestrictionKind::*;
    match kind {
        DenyRead => "deny_read",
        DenyWrite => "deny_write",
        ReadOnlyPaths => "read_only_paths",
        NetworkAllowlist => "network_allowlist",
        NetworkBlocked => "network_blocked",
    }
}

fn end_reason_name(reason: &EndReason) -> &'static str {
    match reason {
        EndReason::Exited => "exited",
        EndReason::Timeout => "timeout",
        EndReason::OutputLimit => "output_limit",
        EndReason::SandboxError(_) => "sandbox_error",
    }
}

use sandbox_execution_contracts::SandboxAssessment;

#[cfg(test)]
#[path = "../tests/unit/outcome.rs"]
mod tests;