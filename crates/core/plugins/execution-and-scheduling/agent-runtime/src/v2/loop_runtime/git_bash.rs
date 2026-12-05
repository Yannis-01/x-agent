//! AgentLoop 内置的前台 Bash 工具。

use agent_runtime_contracts::execution_and_scheduling::ToolResult;
use core_contracts::CancellationToken;
use model_access_contracts::inference::ToolSchema;
use serde_json::{Value, json};
use std::{ffi::OsString, io, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
};

pub(super) const NAME: &str = "git-bash";
const TIMEOUT: Duration = Duration::from_secs(120);
const OUTPUT_LIMIT: u64 = 32 * 1024;

pub(super) fn definition() -> ToolSchema {
    ToolSchema {
        name: NAME.into(),
        description: Some("Run a Bash command in the agent process working directory.".into()),
        input_schema: json!({
            "type": "object",
            "properties": { "command": { "type": "string" } },
            "required": ["command"],
            "additionalProperties": false
        }),
        cache_control: None,
        allowed_callers: None,
        defer_loading: None,
        eager_input_streaming: None,
        strict: None,
    }
}

pub(super) async fn execute(input: &Value, cancellation: &CancellationToken) -> ToolResult {
    let Some(command) = input
        .get("command")
        .and_then(Value::as_str)
        .filter(|command| !command.trim().is_empty())
    else {
        return ToolResult::Failed("command must be a non-empty string".into());
    };
    let result = tokio::select! {
        biased;
        () = cancellation.cancelled() => return ToolResult::Cancelled,
        result = tokio::time::timeout(TIMEOUT, run(command)) => result,
    };
    match result {
        Ok(Ok(result)) => result,
        Ok(Err(error)) => ToolResult::Failed(format!("Could not run Bash: {error}")),
        Err(_) => ToolResult::Failed("Bash command timed out".into()),
    }
}

async fn run(command: &str) -> io::Result<ToolResult> {
    let mut child = Command::new(bash_program()?)
        .args(["-c", command])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let stdout = child.stdout.take().expect("stdout is piped");
    let stderr = child.stderr.take().expect("stderr is piped");
    let (status, mut stdout, stderr) =
        tokio::try_join!(child.wait(), read_output(stdout), read_output(stderr))?;
    if !stderr.is_empty() {
        if !stdout.is_empty() && !stdout.ends_with('\n') {
            stdout.push('\n');
        }
        stdout.push_str(&stderr);
    }
    if status.success() {
        return Ok(ToolResult::Completed(stdout));
    }
    if !stdout.is_empty() && !stdout.ends_with('\n') {
        stdout.push('\n');
    }
    stdout.push_str(&format!("Bash exited with {status}"));
    Ok(ToolResult::Failed(stdout))
}

async fn read_output(mut pipe: impl AsyncRead + Unpin) -> io::Result<String> {
    let mut bytes = Vec::new();
    (&mut pipe)
        .take(OUTPUT_LIMIT)
        .read_to_end(&mut bytes)
        .await?;
    let mut output = String::from_utf8_lossy(&bytes).into_owned();
    if tokio::io::copy(&mut pipe, &mut tokio::io::sink()).await? > 0 {
        output.push_str("\n[output truncated]");
    }
    Ok(output)
}

#[cfg(windows)]
fn bash_program() -> io::Result<OsString> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    for directory in std::env::split_paths(&path) {
        if !directory.is_absolute() || !directory.join("git.exe").is_file() {
            continue;
        }
        if let Some(root) = directory.parent() {
            let bash = root.join("bin/bash.exe");
            if bash.is_file() {
                return Ok(bash.into_os_string());
            }
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "Git Bash was not found on PATH",
    ))
}

#[cfg(not(windows))]
fn bash_program() -> io::Result<OsString> {
    Ok("bash".into())
}

#[cfg(test)]
#[path = "../../../tests/unit/v2/loop_runtime/git_bash.rs"]
mod tests;
