//! Shared foreground command mechanism, consumed by both real language definitions.
use cordis_plugin_sdk::GenerationCancellation;
use core_contracts::CancellationToken;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use shell_contracts::{
    ShellCallOrigin, ShellError, ShellExecution, ShellExecutor, ShellExecutorService, ShellKind,
    ShellProcess, ShellRequest,
};
use std::{
    num::NonZeroUsize,
    path::PathBuf,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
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
    /// Which PowerShell interpreter the host selected; only the PowerShell
    /// prompt reads it.
    pub powershell_edition: crate::powershell::PowerShellEdition,
    /// Whether the host also registered the PowerShell tool; only the Bash
    /// prompt reads it.
    pub powershell_available: bool,
    /// The entry point the host identified, such as `cli` or `sdk-ts`. Only
    /// the Bash prompt reads it. Plugins must not read the process
    /// environment themselves, so the host supplies the value.
    pub entrypoint: Option<String>,
    /// Raw `EMBEDDED_SEARCH_TOOLS` value supplied by the host; `Some` with a
    /// falsy string still means off. Only the Bash prompt reads it.
    pub embedded_search_tools: Option<String>,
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
    #[serde(default, rename = "run_in_background")]
    run_in_background: bool,
}
fn invalid(kind: ShellKind, detail: impl Into<String>) -> ToolRuntimeError {
    ToolRuntimeError::InvalidInput {
        name: ToolName::new(tool_name(kind)).expect("constant tool name"),
        detail: detail.into(),
    }
}
/// `background_available` 是装配事实：没有注册表时该参数在输入校验阶段
/// 被拒绝，不会到达策略与执行器。
fn parse(
    kind: ShellKind,
    background_available: bool,
    value: &Value,
) -> Result<Input, ToolRuntimeError> {
    for field in ["timeout", "description"] {
        if value.get(field).is_some_and(Value::is_null) {
            return Err(invalid(
                kind,
                format!("{field} must have its declared type when present"),
            ));
        }
    }
    let input: Input = serde_json::from_value(value.clone()).map_err(|_| {
        invalid(
            kind,
            "expected command, optional numeric timeout, description and run_in_background only",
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
    if input.run_in_background && kind != ShellKind::Bash {
        return Err(invalid(
            kind,
            "run_in_background is only available for Bash",
        ));
    }
    if input.run_in_background && !background_available {
        return Err(invalid(
            kind,
            "run_in_background is unavailable: no task registry is mounted",
        ));
    }
    Ok(input)
}
pub(crate) fn prepare(
    kind: ShellKind,
    background_available: bool,
    value: Value,
) -> Result<Value, ToolRuntimeError> {
    let input = parse(kind, background_available, &value)?;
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
    let mut prepared = json!({"command":input.command,"timeout":timeout});
    prepared["run_in_background"] = json!(input.run_in_background);
    if let Some(description) = input.description {
        prepared["description"] = json!(description);
    }
    Ok(prepared)
}
/// The arguments every command tool accepts. Closed: a name the model invents
/// is rejected here instead of reaching a policy or the executor.
fn command_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["command"],"properties":{
        "command":{"type":"string","minLength":1,"maxLength":10000},
        "timeout":{"type":"number"},"description":{"type":"string"},
        "run_in_background":{"type":"boolean"}
    }})
}

pub(crate) fn definition(
    declaration: (ShellKind, String),
    options: Arc<ShellForegroundOptions>,
    shell: Arc<ShellExecutorService>,
    jobs: Option<Arc<dyn task_jobs_contracts::TaskJobs>>,
    generation: GenerationCancellation,
    capabilities: Vec<ToolCapability>,
    rewrite: tool_execution_contracts::ToolInputRewriteRegistration,
) -> Result<ToolDefinition, ToolRuntimeError> {
    let (kind, description) = declaration;
    let background_available = jobs.is_some();
    let definition = ToolDefinition::new(
        ToolName::new(tool_name(kind))?,
        description,
        command_schema(),
        capabilities,
        None,
        Arc::new(move |execution| {
            let (options, shell, jobs, generation) = (
                options.clone(),
                shell.clone(),
                jobs.clone(),
                generation.clone(),
            );
            Box::pin(async move {
                execute(
                    kind,
                    &options,
                    &shell,
                    jobs.as_ref(),
                    &generation,
                    execution,
                )
                .await
            })
        }),
        Arc::new(move |raw| describe_output(kind, raw)),
    )?;
    Ok(definition
        .with_required_rewrites(vec![rewrite])
        .with_validate_input(Arc::new(move |value| {
            parse(kind, background_available, value).map(|_| ())
        })))
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Output {
    #[serde(default, skip_serializing_if = "is_false")]
    preflight_unavailable: bool,
    /// 后台启动成功后的任务编号；前台结果没有这个字段。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    task_id: Option<String>,
    /// 后台任务的输出文件；注册表创建它，进程直接写入。前台结果没有这个字段。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    output_file: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "is_false")]
    background: bool,
    exit_code: Option<i32>,
    signal: Option<String>,
    stdout: String,
    stderr: String,
    truncated: bool,
    timed_out: bool,
    cancelled: bool,
    // This is display-only exit interpretation, never an authorization verdict.
    command_name: Option<String>,
    /// This call hit the foreground timeout and the command was restarted as a
    /// background task. Internal to the tool; it never reaches the structured
    /// result the model reads.
    #[serde(default, skip_serializing_if = "is_false")]
    restarted_after_timeout: bool,
    /// `local`, `confined` or `fallback`: which host started the process.
    /// Internal to the tool; it never reaches the structured result the model
    /// reads, so a sandbox stays invisible to the model.
    #[serde(default)]
    execution: ShellExecution,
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

/// Correlation the trusted runtime already holds for this call.
fn working_directory(execution: &ToolExecution, options: &ShellForegroundOptions) -> PathBuf {
    execution
        .prepared()
        .context()
        .request()
        .workspace_id
        .as_ref()
        .map(|id| PathBuf::from(id.as_str()))
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| options.cwd.clone())
}

fn call_origin(execution: &ToolExecution) -> ShellCallOrigin {
    let request = execution.prepared().context().request();
    ShellCallOrigin {
        session_id: request.session_id.as_ref().map(|id| id.as_str().to_owned()),
        turn_id: request.turn_id.as_ref().map(|id| id.as_str().to_owned()),
        tool_call_id: Some(execution.prepared().call().call_id.to_string()),
        job_id: None,
    }
}

/// The environment the tool was given by its host, with what the environment
/// contributors added for this call over it. A contributor cannot replace the
/// host's entries: a name the host set explicitly keeps the host's value.
fn request_environment(
    execution: &ToolExecution,
    base: &SubprocessEnvironment,
) -> SubprocessEnvironment {
    tool_execution_contracts::apply_environment(execution.prepared().context().environment(), base)
}

fn jobs_error(error: task_jobs_contracts::JobsError) -> ToolRuntimeError {
    match error {
        task_jobs_contracts::JobsError::InvalidSpec => ToolRuntimeError::InvalidInput {
            name: ToolName::new("Bash").expect("constant tool name"),
            detail: "background task spec is invalid".into(),
        },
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

/// A progress snapshot is published at this interval while the command runs.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(300);
/// The retained tail of the combined output, in bytes.
const PROGRESS_WINDOW_BYTES: usize = 4 * 1024;
/// The retained tail of the combined output, in lines.
const PROGRESS_WINDOW_LINES: usize = 100;
/// The tool-runtime progress channel that carries shell output snapshots.
const PROGRESS_CHANNEL: &str = "output";

/// Running output of one foreground command, shared between the provider's
/// reader task and the reporting loop. The delta keeps everything that arrived
/// since the preceding report; only the tail of the whole output is retained.
#[derive(Default)]
struct OutputWindow {
    tail: Mutex<Vec<u8>>,
    delta: Mutex<Vec<u8>>,
    total_bytes: AtomicU64,
    total_lines: AtomicU64,
    /// Whether the output so far ends inside a line, i.e. without a newline.
    open_line: AtomicBool,
}

impl OutputWindow {
    /// Append a chunk observed by the reader task.
    fn append(&self, bytes: &[u8]) {
        {
            let mut delta = self.delta.lock().expect("output delta poisoned");
            delta.extend_from_slice(bytes);
        }
        let mut tail = self.tail.lock().expect("output window poisoned");
        tail.extend_from_slice(bytes);
        let excess = tail.len().saturating_sub(PROGRESS_WINDOW_BYTES * 2);
        if excess > 0 {
            tail.drain(..excess);
        }
        let newlines = bytes.iter().filter(|&&byte| byte == 10).count() as u64;
        self.total_bytes
            .fetch_add(bytes.len() as u64, Ordering::Relaxed);
        self.total_lines.fetch_add(newlines, Ordering::Relaxed);
        // 末尾未换行的一行也计一行；收到它的换行符时，这一行改为按换行符计数。
        if let Some(last) = bytes.last() {
            let open = *last != 10;
            let was_open = self.open_line.swap(open, Ordering::Relaxed);
            if open && !was_open {
                self.total_lines.fetch_add(1, Ordering::Relaxed);
            } else if !open && was_open {
                self.total_lines.fetch_sub(1, Ordering::Relaxed);
            }
        }
    }

    /// Lines produced so far, including a trailing line that is not terminated.
    fn total_lines(&self) -> u64 {
        self.total_lines.load(Ordering::Relaxed)
    }

    /// The output added since the preceding report, and the current tail.
    fn snapshot(&self) -> (String, String) {
        let delta = {
            let mut delta = self.delta.lock().expect("output delta poisoned");
            std::mem::take(&mut *delta)
        };
        let full = {
            let tail = self.tail.lock().expect("output window poisoned");
            tail_window(&tail)
        };
        (String::from_utf8_lossy(&delta).into_owned(), full)
    }
}

/// Keep the last `PROGRESS_WINDOW_LINES` lines within `PROGRESS_WINDOW_BYTES`.
fn tail_window(tail: &[u8]) -> String {
    let mut start = 0;
    if tail.len() > PROGRESS_WINDOW_BYTES {
        start = tail.len() - PROGRESS_WINDOW_BYTES;
    }
    let lines = tail[start..]
        .iter()
        .rev()
        .filter(|&&byte| byte == b'\n')
        .count();
    if lines > PROGRESS_WINDOW_LINES {
        // Start after the newline that precedes the last `PROGRESS_WINDOW_LINES`
        // lines, so the window holds exactly that many complete lines.
        start = tail[start..]
            .iter()
            .enumerate()
            .filter(|(_, byte)| **byte == b'\n')
            .map(|(index, _)| start + index + 1)
            .nth(lines - PROGRESS_WINDOW_LINES - 1)
            .unwrap_or(start);
    }
    String::from_utf8_lossy(&tail[start..]).into_owned()
}

/// Publish one progress snapshot through the tool runtime.
fn report_progress(execution: &ToolExecution, window: &OutputWindow, started: Instant) {
    let (output, full_output) = window.snapshot();
    if output.is_empty() && full_output.is_empty() {
        return;
    }
    let elapsed = started.elapsed();
    let _ = execution.report_progress(
        PROGRESS_CHANNEL,
        json!({
            "output": output,
            "fullOutput": full_output,
            "elapsedTime": elapsed.as_secs_f64(),
            "lineCount": window.total_lines(),
            "byteCount": window.total_bytes.load(Ordering::Relaxed),
        }),
    );
}

/// Commands whose only effect is to wait. They never qualify for automatic
/// backgrounding: moving a sleep to the background only hides the wait, so the
/// foreground timeout terminates them and reports a timeout.
fn is_pure_wait(script: &str) -> bool {
    let Some(name) = command_name(script) else {
        return false;
    };
    matches!(name.as_str(), "sleep" | "start-sleep")
}

/// Whether this call may hand work to a background task. It is decided per
/// call by the caller through [`core_contracts::CallContext::allow_background`]
/// and by the assembly through the presence of a task registry.
fn background_allowed(
    execution: &ToolExecution,
    jobs: Option<&Arc<dyn task_jobs_contracts::TaskJobs>>,
) -> bool {
    execution.prepared().context().request().allow_background && jobs.is_some()
}

async fn execute(
    kind: ShellKind,
    options: &ShellForegroundOptions,
    shell: &ShellExecutorService,
    jobs: Option<&Arc<dyn task_jobs_contracts::TaskJobs>>,
    generation: &GenerationCancellation,
    execution: ToolExecution,
) -> Result<ToolBodyOutput, ToolRuntimeError> {
    let input = parse(kind, true, execution.prepared().effective_arguments())?;
    if let Some(error) = stopped(&execution, generation) {
        return Err(error);
    }
    if input.run_in_background && !background_allowed(&execution, jobs) {
        return Err(invalid(
            kind,
            "run_in_background is unavailable for this call",
        ));
    }
    if input.run_in_background {
        return start_background(kind, options, shell, jobs, input.command, &execution, false)
            .await;
    }
    let timeout = input
        .timeout
        .as_ref()
        .and_then(Value::as_u64)
        .ok_or_else(|| invalid(kind, "prepared timeout is missing"))?;
    let window = Arc::new(OutputWindow::default());
    let stop = CancellationToken::new();
    let _stop_on_drop = StopOnDrop(stop.clone());
    let on_output = window.clone();
    let result = shell.execute(ShellRequest {
        kind,
        script: input.command.clone(),
        origin: call_origin(&execution),
        cwd: working_directory(&execution, options),
        env: request_environment(&execution, &options.env),
        timeout: Some(Duration::from_millis(timeout)),
        output_limit_bytes: options.output_limit_bytes.get(),
        output_file: None,
        on_output: Some(Arc::new(move |bytes| on_output.append(bytes))),
        cancellation: stop.clone(),
    });
    tokio::pin!(result);
    let deadline = execution.prepared().context().request().deadline;
    let started = Instant::now();
    // The first tick completes immediately, so output is reported from the start.
    let mut progress = tokio::time::interval(PROGRESS_INTERVAL);
    progress.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let outcome = loop {
        tokio::select! {
            biased;
            returned=&mut result=>match returned {
                Ok(outcome) => break outcome,
                Err(ShellError::Unavailable) if kind == ShellKind::PowerShell => return Ok(ToolBodyOutput::Produced(ToolRawOutput::new(serde_json::to_value(Output {
                    preflight_unavailable: true, task_id: None, output_file: None, background: false, exit_code: None, signal: None, stdout: String::new(), stderr: String::new(), truncated: false, timed_out: false, cancelled: false, command_name: None, restarted_after_timeout: false,
                    execution: ShellExecution::Local,
                }).map_err(|_| ToolRuntimeError::Execution { detail: "unable to describe preflight result".into() })?))),
                Err(error) => return Err(shell_error(error)),
            },
            _=progress.tick()=>{
                report_progress(&execution, &window, started);
            }
            _=generation.cancelled()=>{
                stop.cancel();result.await.map_err(shell_error)?;return Err(ToolRuntimeError::Unavailable);
            },
            _=tokio::time::sleep_until(deadline.into())=>{
                // The foreground run is over either way. If this call may move work
                // to the background and the command does more than wait, restart it
                // as a background task; otherwise terminate it and report a timeout.
                stop.cancel();
                result.await.map_err(shell_error)?;
                if background_allowed(&execution, jobs) && !is_pure_wait(&input.command) {
                    return start_background(kind, options, shell, jobs, input.command, &execution, true)
                        .await;
                }
                return Err(ToolRuntimeError::Timeout);
            },
            _=execution.prepared().context().request().cancellation_token.cancelled()=>{
                stop.cancel();result.await.map_err(shell_error)?;return Err(ToolRuntimeError::Cancelled);
            }
        }
    };
    if outcome.timed_out {
        // The command reached its own timeout. That is the same event as the
        // caller deadline expiring: restart it in the background when this call
        // may do so, otherwise report the timeout.
        if background_allowed(&execution, jobs) && !is_pure_wait(&input.command) {
            return start_background(kind, options, shell, jobs, input.command, &execution, true)
                .await;
        }
    }
    let output = Output {
        preflight_unavailable: false,
        task_id: None,
        output_file: None,
        background: false,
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
        restarted_after_timeout: false,
        execution: outcome.execution,
    };
    let raw = serde_json::to_value(output).map_err(|error| ToolRuntimeError::Execution {
        detail: error.to_string(),
    })?;
    Ok(ToolBodyOutput::Produced(ToolRawOutput::new(raw)))
}
/// 显式后台：准入在启动之前完成；登记失败则进程不会启动。
async fn start_background(
    kind: ShellKind,
    options: &ShellForegroundOptions,
    shell: &ShellExecutorService,
    jobs: Option<&Arc<dyn task_jobs_contracts::TaskJobs>>,
    command: String,
    execution: &ToolExecution,
    restarted_after_timeout: bool,
) -> Result<ToolBodyOutput, ToolRuntimeError> {
    let jobs = jobs.ok_or_else(|| {
        invalid(
            kind,
            "run_in_background is unavailable: no task registry is mounted",
        )
    })?;
    let request = execution.prepared().context().request();
    let owner = request
        .session_id
        .clone()
        .ok_or(ToolRuntimeError::Unavailable)?;
    let launcher = shell.clone();
    let base = ShellRequest {
        kind,
        script: command.clone(),
        origin: call_origin(execution),
        cwd: working_directory(execution, options),
        env: request_environment(execution, &options.env),
        // A background process has no foreground deadline; the registry owns it.
        timeout: None,
        output_limit_bytes: options.output_limit_bytes.get(),
        output_file: None,
        on_output: None,
        cancellation: core_contracts::CancellationToken::new(),
    };
    let (started_tx, started_rx) = tokio::sync::oneshot::channel::<Result<(), String>>();
    // 注册表在启动闭包里创建输出文件；把它带出闭包，结果才能告诉模型去哪里读。
    let output_file = Arc::new(OnceLock::new());
    let launch_output_file = Arc::clone(&output_file);
    let launch_result = jobs.start(
        task_jobs_contracts::JobSpec {
            kind: task_jobs_contracts::JobKind::Process,
            label: command,
            owner,
            parent_session_id: None,
            owning_turn: request.turn_id.clone(),
            tool_call: Some(task_jobs_contracts::ToolCallRef {
                tool_use_id: execution.prepared().call().call_id.to_string(),
                task_type: Some("local_shell".to_owned()),
                turn_id: request.turn_id.clone(),
                attributes: Default::default(),
            }),
            attributes: Default::default(),
            is_resume: false,
            foreground: false,
            task_id: None,
            termination: task_jobs_contracts::Termination::ProcessTree,
            cancel: None,
            output: task_jobs_contracts::OutputMode::Redirect,
            output_limit: None,
            liveness: task_jobs_contracts::Liveness::ActivityObserved,
        },
        Box::new(move |launch| {
            // The registry created the output file; the child writes into it
            // directly so an unbounded producer never grows parent memory.
            let _ = launch_output_file.set(launch.output_path.clone());
            let request = ShellRequest {
                output_file: launch.output_path.clone(),
                cancellation: launch.cancellation.clone(),
                ..base
            };
            let launcher = launcher.clone();
            let registration = launch.process.clone();
            tokio::spawn(async move {
                let result = match launcher.start(request).await {
                    Ok(process) => {
                        registration.register(Arc::new(ShellJobProcess(process)));
                        Ok(())
                    }
                    Err(error) => Err(error.to_string()),
                };
                let _ = started_tx.send(result);
            });
            Ok(())
        }),
    );
    let id = match launch_result {
        Ok(id) => id,
        Err(error) => return Err(jobs_error(error)),
    };
    // 启动失败则回滚登记：进程未启动，记录不应留在注册表。
    match started_rx.await {
        Ok(Ok(())) => {}
        _ => {
            jobs.finish(&id, task_jobs_contracts::Terminal::Failed, None);
            return Err(ToolRuntimeError::Execution {
                detail: "background process failed to start".into(),
            });
        }
    }
    let raw = serde_json::to_value(Output {
        preflight_unavailable: false,
        task_id: Some(id.to_string()),
        output_file: output_file.get().cloned().flatten(),
        background: true,
        exit_code: None,
        signal: None,
        stdout: String::new(),
        stderr: String::new(),
        truncated: false,
        timed_out: false,
        cancelled: false,
        command_name: None,
        restarted_after_timeout,
        execution: ShellExecution::Local,
    })
    .map_err(|error| ToolRuntimeError::Execution {
        detail: error.to_string(),
    })?;
    Ok(ToolBodyOutput::Produced(ToolRawOutput::new(raw)))
}

/// 把 shell 进程句柄适配到注册表的进程端口。
struct ShellJobProcess(Box<dyn ShellProcess>);

impl task_jobs_contracts::ProcessRange for ShellJobProcess {
    fn wait(&self) -> futures_util::future::BoxFuture<'_, std::io::Result<Option<i32>>> {
        Box::pin(async move {
            self.0
                .wait()
                .await
                .map(|outcome| outcome.exit_code)
                .map_err(|error| std::io::Error::other(error.to_string()))
        })
    }
    fn terminate(&self) -> futures_util::future::BoxFuture<'_, std::io::Result<()>> {
        Box::pin(async move {
            self.0
                .terminate()
                .await
                .map_err(|error| std::io::Error::other(error.to_string()))
        })
    }
}

fn output_file(output: &Output) -> String {
    output
        .output_file
        .as_ref()
        .map(|path| path.display().to_string())
        .unwrap_or_default()
}

fn describe_output(kind: ShellKind, raw: &ToolRawOutput) -> Result<ToolResult, ToolRuntimeError> {
    let output: Output =
        serde_json::from_value(raw.value().clone()).map_err(|_| ToolRuntimeError::Execution {
            detail: format!("invalid raw {} output", tool_name(kind)),
        })?;
    if output.background {
        let Some(task_id) = output.task_id.as_deref() else {
            return Err(ToolRuntimeError::Execution {
                detail: "background output is missing its task id".into(),
            });
        };
        let content = if output.restarted_after_timeout {
            format!(
                "Command exceeded the foreground timeout and was restarted in the background with task ID {task_id}. It is running from the beginning; output produced before the restart is not part of this task. You will be notified when it completes. Output file: {}. Use Read on that file to inspect the output and TaskStop to stop the task.",
                output_file(&output)
            )
        } else {
            format!(
                "Command running in background with task ID {task_id}. Output file: {}",
                output_file(&output)
            )
        };
        return Ok(ToolResult {
            content,
            structured: Some(json!({
                "status": "background",
                "task_id": task_id,
                "output_file": output_file(&output),
                "background": true,
                "exit_code": null,
                "stdout": "",
                "stderr": "",
            })),
            truncated: false,
            is_error: false,
        });
    }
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
