//! Reading what WinRestrictedSandbox returns.
//!
//! The command's standard output is followed by one run-end record on its own
//! last line. Everything before that line belongs to the command.

use sandbox_execution_contracts::{EndReason, SandboxRunOutcome};
use serde::Deserialize;

/// The record the sandbox appends as the last line of standard output.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct EndRecord {
    pub job_id: Option<String>,
    pub reason: Reason,
    pub exit_code: Option<i32>,
    pub elapsed_ms: Option<u64>,
    pub reaped: Option<bool>,
    pub audit_log: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Reason {
    pub kind: String,
}

/// Standard output split into the command's part and the run-end record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitOutput {
    pub command_output: Vec<u8>,
    pub end_record: Option<EndRecord>,
}

/// The sandbox's exit codes that mean the command never started.
pub const EXIT_REJECTED: i32 = 126;
/// The mode the request named needs the administrator-installed service,
/// which is not set up; nothing ran.
pub const EXIT_MODE_UNAVAILABLE: i32 = 130;
/// The command was not found; nothing ran.
pub const EXIT_NOT_FOUND: i32 = 127;
/// The command used up its time limit.
pub const EXIT_TIMEOUT: i32 = 124;

/// The end reason of a record, as the contract names it.
pub fn end_reason(record: &EndRecord) -> Option<EndReason> {
    match record.reason.kind.as_str() {
        "exited" => Some(EndReason::Exited),
        "timeout" => Some(EndReason::Timeout),
        "output_limit" => Some(EndReason::OutputLimit),
        other => Some(EndReason::SandboxError(other.to_owned())),
    }
}

/// Separate the command's output from the run-end record.
pub fn split_stdout(stdout: &[u8]) -> SplitOutput {
    let Some(line_start) = last_line_start(stdout) else {
        return SplitOutput {
            command_output: stdout.to_vec(),
            end_record: None,
        };
    };
    let last = stdout[line_start..].strip_suffix(b"\n").unwrap_or(&stdout[line_start..]);
    match serde_json::from_slice::<EndRecord>(last.trim_ascii()) {
        Ok(record) if last_is_end_record(last) => SplitOutput {
            command_output: stdout[..line_start].to_vec(),
            end_record: Some(record),
        },
        _ => SplitOutput {
            command_output: stdout.to_vec(),
            end_record: None,
        },
    }
}

fn last_is_end_record(line: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(line.trim_ascii())
        .ok()
        .and_then(|value| value.get("event").and_then(serde_json::Value::as_str).map(str::to_owned))
        .is_some_and(|event| event == "SandboxExited")
}

/// Start of the last line. A single trailing newline after it is ignored.
fn last_line_start(bytes: &[u8]) -> Option<usize> {
    let body = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    if body.is_empty() {
        return None;
    }
    let start = body
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map(|position| position + 1)
        .unwrap_or(0);
    Some(start)
}
/// The outcome of a finished run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunResult {
    pub exit_code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub end_record: Option<EndRecord>,
    pub timed_out_by_caller: bool,
    pub cancelled: bool,
}

/// Turn a finished run into the contract's outcome.
pub fn outcome(result: RunResult) -> SandboxRunOutcome {
    let record = result.end_record.as_ref();
    let exit_code = record.and_then(|record| record.exit_code).or(result.exit_code);
    let mut timed_out = result.timed_out_by_caller || result.exit_code == Some(EXIT_TIMEOUT);
    let mut truncated = false;
    let mut end_reason = record.and_then(end_reason);
    if let Some(reason) = &end_reason {
        timed_out |= matches!(reason, EndReason::Timeout);
        truncated |= matches!(reason, EndReason::OutputLimit);
    }
    if result.timed_out_by_caller {
        end_reason = Some(EndReason::Timeout);
    } else if result.cancelled {
        end_reason = None;
    }
    SandboxRunOutcome {
        exit_code,
        stdout: result.stdout,
        stderr: result.stderr,
        truncated,
        timed_out,
        cancelled: result.cancelled,
        end_reason,
        elapsed_ms: record.and_then(|record| record.elapsed_ms),
        reaped: record.and_then(|record| record.reaped),
        job_id: record.and_then(|record| record.job_id.clone()),
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/backend/wrsb/result.rs"]
mod tests;
