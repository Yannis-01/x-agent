//! Shared foreground command mechanism, consumed by both real language definitions.
use cordis_plugin_sdk::GenerationCancellation;
use core_contracts::CancellationToken;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use shell_contracts::{ShellError, ShellExecutor, ShellExecutorService, ShellKind, ShellRequest};
use std::{
    num::NonZeroUsize,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use subprocess_contracts::SubprocessEnvironment;
use tool_execution_contracts::{
    ToolBodyOutput, ToolCapability, ToolDefinition, ToolExecution, ToolName, ToolRawOutput,
    ToolResult, ToolRuntimeError,
};

fn tool_name(kind: ShellKind) -> &'static str {
    match kind {
        ShellKind::Bash => crate::bash::BASH_TOOL_NAME,
        ShellKind::PowerShell => crate::powershell::POWERSHELL_TOOL_NAME,
    }
}
fn timeout_limits(kind: ShellKind) -> (u64, u64) {
    match kind {
        ShellKind::Bash => (
            crate::bash::BASH_DEFAULT_TIMEOUT_MS,
            crate::bash::BASH_MAX_TIMEOUT_MS,
        ),
        ShellKind::PowerShell => (
            crate::powershell::POWERSHELL_DEFAULT_TIMEOUT_MS,
            crate::powershell::POWERSHELL_MAX_TIMEOUT_MS,
        ),
    }
}

/// Immutable trusted cwd/environment and output bound. The Shell provider owns
/// explicit executable selection. The model cannot supply any of these fields.
#[derive(Clone, Debug)]
pub struct ShellForegroundOptions {
    pub cwd: PathBuf,
    pub env: SubprocessEnvironment,
    pub output_limit_bytes: NonZeroUsize,
}
impl ShellForegroundOptions {
    pub(crate) fn validate(&self, kind: ShellKind) -> Result<(), ToolRuntimeError> {
        if !self.cwd.is_absolute()
            || self.cwd.as_os_str().as_encoded_bytes().contains(&0)
            || self.env.iter().any(|(key, value)| {
                key.is_empty()
                    || key
                        .as_encoded_bytes()
                        .iter()
                        .any(|byte| matches!(byte, 0 | b'='))
                    || value
                        .as_ref()
                        .is_some_and(|value| value.as_encoded_bytes().contains(&0))
            })
        {
            return Err(ToolRuntimeError::InvalidDefinition {
                detail: format!(
                    "{} requires an absolute trusted cwd and valid explicit environment entries",
                    tool_name(kind)
                ),
            });
        }
        Ok(())
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    command: String,
    timeout: Option<Value>,
    description: Option<String>,
    #[serde(rename = "dangerouslyDisableSandbox")]
    disable_sandbox: Option<bool>,
}
fn invalid(kind: ShellKind, detail: impl Into<String>) -> ToolRuntimeError {
    ToolRuntimeError::InvalidInput {
        name: ToolName::new(tool_name(kind)).expect("constant tool name"),
        detail: detail.into(),
    }
}
fn parse(kind: ShellKind, value: &Value) -> Result<Input, ToolRuntimeError> {
    for field in ["timeout", "description", "dangerouslyDisableSandbox"] {
        if value.get(field).is_some_and(Value::is_null) {
            return Err(invalid(
                kind,
                format!("{field} must have its declared type when present"),
            ));
        }
    }
    let input: Input = serde_json::from_value(value.clone()).map_err(|_| {
        invalid(kind,
            "expected command, optional numeric timeout, description and dangerouslyDisableSandbox only",
        )
    })?;
    if input.command.is_empty()
        || input.command.contains('\0')
        || input.command.chars().take(10_001).count() > 10_000
    {
        return Err(invalid(
            kind,
            "command must contain 1..=10000 Unicode scalar values and no NUL",
        ));
    }
    if input
        .timeout
        .as_ref()
        .is_some_and(|value| !value.is_number())
    {
        return Err(invalid(kind, "timeout must be a number when present"));
    }
    if input.disable_sandbox == Some(true) {
        return Err(invalid(
            kind,
            format!(
                "sandbox override is unavailable in this foreground {} assembly",
                tool_name(kind)
            ),
        ));
    }
    Ok(input)
}
pub(crate) fn prepare(kind: ShellKind, value: Value) -> Result<Value, ToolRuntimeError> {
    let input = parse(kind, &value)?;
    let (default_timeout, max_timeout) = timeout_limits(kind);
    // Invalid numeric timeout values mean unspecified, as in the command spec.
    // Type/shape errors are still rejected and the normalized value is frozen.
    let timeout = input
        .timeout
        .as_ref()
        .and_then(|value| {
            value
                .as_u64()
                .filter(|ms| *ms > 0)
                .map(|ms| ms.min(max_timeout))
                .or_else(|| {
                    value
                        .as_f64()
                        .filter(|ms| *ms > 0.0 && ms.fract() == 0.0)
                        .map(|ms| ms.min(max_timeout as f64) as u64)
                })
        })
        .unwrap_or(default_timeout);
    let mut prepared =
        json!({"command":input.command,"timeout":timeout,"dangerouslyDisableSandbox":false});
    if let Some(description) = input.description {
        prepared["description"] = json!(description);
    }
    Ok(prepared)
}
pub(crate) fn definition(
    declaration: (ShellKind, &'static str),
    options: Arc<ShellForegroundOptions>,
    shell: Arc<ShellExecutorService>,
    generation: GenerationCancellation,
    capabilities: Vec<ToolCapability>,
    rewrite: tool_execution_contracts::ToolInputRewriteRegistration,
) -> Result<ToolDefinition, ToolRuntimeError> {
    let (kind, description) = declaration;
    let definition = ToolDefinition::new(
        ToolName::new(tool_name(kind))?,
        description,
        json!({"type":"object","additionalProperties":false,"required":["command"],"properties":{
            "command":{"type":"string","minLength":1,"maxLength":10000},
            "timeout":{"type":"number"},"description":{"type":"string"},"dangerouslyDisableSandbox":{"type":"boolean"}
        }}),
        capabilities,
        None,
        Arc::new(move |execution| {
            let (options, shell, generation) = (options.clone(), shell.clone(), generation.clone());
            Box::pin(async move { execute(kind, &options, &shell, &generation, execution).await })
        }),
        Arc::new(move |raw| describe_output(kind, raw)),
    )?;
    Ok(definition
        .with_required_rewrites(vec![rewrite])
        .with_validate_input(Arc::new(move |value| parse(kind, value).map(|_| ()))))
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Output {
    #[serde(default, skip_serializing_if = "is_false")]
    preflight_unavailable: bool,
    exit_code: Option<i32>,
    signal: Option<String>,
    stdout: String,
    stderr: String,
    truncated: bool,
    timed_out: bool,
    cancelled: bool,
    // This is display-only exit interpretation, never an authorization verdict.
    command_name: Option<String>,
}
fn is_false(value: &bool) -> bool {
    !*value
}
fn command_name(script: &str) -> Option<String> {
    // shlex only splits literal words; it does not validate shell syntax. Reject
    // every unsupported operator/expansion/comment/control character first.
    // Rejecting even quoted metacharacters is deliberately conservative here.
    if script
        .chars()
        .any(|c| ";&|<>()[*?]{}~$`#".contains(c) || (c.is_control() && c != '\t'))
    {
        return None;
    }
    let words = shlex::split(script)?;
    let command = words.first()?;
    if command.contains('=') {
        return None;
    }
    let name = command.rsplit(['/', '\\']).next()?.to_ascii_lowercase();
    Some(name.strip_suffix(".exe").unwrap_or(&name).to_owned())
}
fn shell_error(error: ShellError) -> ToolRuntimeError {
    match error {
        ShellError::Unavailable => ToolRuntimeError::Unavailable,
        ShellError::Cancelled => ToolRuntimeError::Cancelled,
        error => ToolRuntimeError::Execution {
            detail: error.to_string(),
        },
    }
}
fn stopped(
    execution: &ToolExecution,
    generation: &GenerationCancellation,
) -> Option<ToolRuntimeError> {
    if generation.is_cancelled() {
        Some(ToolRuntimeError::Unavailable)
    } else if execution.prepared().context().request().is_cancelled() {
        Some(ToolRuntimeError::Cancelled)
    } else if Instant::now() >= execution.prepared().context().request().deadline {
        Some(ToolRuntimeError::Timeout)
    } else {
        None
    }
}
struct StopOnDrop(CancellationToken);
impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}
async fn execute(
    kind: ShellKind,
    options: &ShellForegroundOptions,
    shell: &ShellExecutorService,
    generation: &GenerationCancellation,
    execution: ToolExecution,
) -> Result<ToolBodyOutput, ToolRuntimeError> {
    let input = parse(kind, execution.prepared().effective_arguments())?;
    if let Some(error) = stopped(&execution, generation) {
        return Err(error);
    }
    let timeout = input
        .timeout
        .as_ref()
        .and_then(Value::as_u64)
        .ok_or_else(|| invalid(kind, "prepared timeout is missing"))?;
    let stop = CancellationToken::new();
    let _stop_on_drop = StopOnDrop(stop.clone());
    let result = shell.execute(ShellRequest {
        kind,
        script: input.command.clone(),
        cwd: options.cwd.clone(),
        env: options.env.clone(),
        timeout: Some(Duration::from_millis(timeout)),
        output_limit_bytes: options.output_limit_bytes.get(),
        output_file: None,
        cancellation: stop.clone(),
    });
    tokio::pin!(result);
    let deadline = execution.prepared().context().request().deadline;
    let outcome = tokio::select! {
        biased;
        returned=&mut result=>match returned {
            Ok(outcome) => outcome,
            Err(ShellError::Unavailable) if kind == ShellKind::PowerShell => return Ok(ToolBodyOutput::Produced(ToolRawOutput::new(serde_json::to_value(Output {
                preflight_unavailable: true, exit_code: None, signal: None, stdout: String::new(), stderr: String::new(), truncated: false, timed_out: false, cancelled: false, command_name: None,
            }).map_err(|_| ToolRuntimeError::Execution { detail: "unable to describe preflight result".into() })?))),
            Err(error) => return Err(shell_error(error)),
        },
        _=generation.cancelled()=>{
            stop.cancel();result.await.map_err(shell_error)?;return Err(ToolRuntimeError::Unavailable);
        },
        _=tokio::time::sleep_until(deadline.into())=>{
            stop.cancel();result.await.map_err(shell_error)?;return Err(ToolRuntimeError::Timeout);
        },
        _=execution.prepared().context().request().cancellation_token.cancelled()=>{
            stop.cancel();result.await.map_err(shell_error)?;return Err(ToolRuntimeError::Cancelled);
        }
    };
    let output = Output {
        preflight_unavailable: false,
        exit_code: outcome.exit_code,
        signal: outcome.signal,
        stdout: outcome.stdout,
        stderr: outcome.stderr,
        truncated: outcome.truncated,
        timed_out: outcome.timed_out,
        cancelled: outcome.cancelled,
        command_name: (kind == ShellKind::Bash)
            .then(|| command_name(&input.command))
            .flatten(),
    };
    let raw = serde_json::to_value(output).map_err(|error| ToolRuntimeError::Execution {
        detail: error.to_string(),
    })?;
    Ok(ToolBodyOutput::Produced(ToolRawOutput::new(raw)))
}
fn describe_output(kind: ShellKind, raw: &ToolRawOutput) -> Result<ToolResult, ToolRuntimeError> {
    let output: Output =
        serde_json::from_value(raw.value().clone()).map_err(|_| ToolRuntimeError::Execution {
            detail: format!("invalid raw {} output", tool_name(kind)),
        })?;
    if output.preflight_unavailable {
        if kind != ShellKind::PowerShell
            || output.exit_code.is_some()
            || output.signal.is_some()
            || !output.stdout.is_empty()
            || !output.stderr.is_empty()
            || output.truncated
            || output.timed_out
            || output.cancelled
            || output.command_name.is_some()
        {
            return Err(ToolRuntimeError::Execution {
                detail: "invalid preflight output".into(),
            });
        }
        return Ok(ToolResult {
            content: "PowerShell execution is currently unavailable; no command was started."
                .into(),
            structured: Some(
                json!({"status":"preflight_unavailable","executed":false,"exit_code":null,"stdout":"","stderr":""}),
            ),
            truncated: false,
            is_error: false,
        });
    }
    // 命令自身的退出码语义：这些命令的 exit 1 表示“无匹配 / 条件为假 / 有差异 /
    // 部分成功”，不是执行失败。对齐 cli 仓的 commandSemantics 规则。
    let exit_one_is_not_error = kind == ShellKind::Bash
        && !output.timed_out
        && !output.cancelled
        && output.signal.is_none()
        && matches!(
            output.command_name.as_deref(),
            Some("grep" | "rg" | "findstr" | "find" | "diff" | "test" | "[")
        )
        && output.exit_code == Some(1);
    let success = output.exit_code == Some(0)
        || exit_one_is_not_error
        || kind == ShellKind::Bash
            && output.command_name.as_deref() == Some("robocopy")
            && output.exit_code.is_some_and(|code| (0..8).contains(&code));
    // 对齐参考实现 commandSemantics：仅 exit 0 为成功，非零即失败（grep/robocopy 等命令级例外见 success）。
    let is_error = !output.cancelled && (output.timed_out || !success || output.signal.is_some());
    let mut content = output.stdout.clone();
    if !output.stderr.is_empty() {
        if !content.is_empty() && !content.ends_with('\n') {
            content.push('\n');
        }
        content.push_str(&output.stderr);
    }
    if content.is_empty() {
        content = if exit_one_is_not_error {
            match output.command_name.as_deref() {
                Some("find") => "Some directories were inaccessible",
                Some("diff") => "Files differ",
                Some("test" | "[") => "Condition is false",
                _ => "No matches found",
            }
        } else {
            "No output"
        }
        .into();
    }
    if is_error {
        if !content.ends_with('\n') {
            content.push('\n');
        }
        if output.timed_out {
            content.push_str("Command timed out.");
        } else if let Some(code) = output.exit_code {
            content.push_str(&format!("Exit code {code}"));
        } else {
            content.push_str("Command terminated without an exit code.");
        }
    }
    Ok(ToolResult {
        content,
        structured: Some(
            json!({"stdout":output.stdout,"stderr":output.stderr,"exit_code":output.exit_code,"signal":output.signal,
        "truncated":output.truncated,"timed_out":output.timed_out,"cancelled":output.cancelled}),
        ),
        truncated: output.truncated,
        is_error,
    })
}

#[cfg(test)]
#[path = "../tests/unit/foreground.rs"]
mod tests;
