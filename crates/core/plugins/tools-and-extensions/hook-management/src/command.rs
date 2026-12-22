//! Native command execution. Authorization stays in the host; process ownership stays in the
//! provider-owned `SubprocessExecutor`. This module only decides *what* to run and reads the result.
use hook_management_contracts::*;
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    sync::Arc,
    time::Duration,
};
use subprocess_contracts::{
    SubprocessEnvironment, SubprocessError, SubprocessExecutor, SubprocessExecutorService,
    SubprocessOutputMode, SubprocessSpec, SubprocessStdin,
};

const OUTPUT_LIMIT: usize = 1024 * 1024;
/// Grace offered to a timed-out hook process before the provider escalates to force.
const TERMINATION_GRACE: Duration = Duration::from_millis(1500);

/// Supplies a real command runner while forwarding trust, JS/rule matching and other capabilities
/// to the application's existing services. No allow-all policy or ambient credentials are installed.
pub struct NativeHookHost {
    delegate: Arc<dyn HookHost>,
    executor: std::sync::OnceLock<SubprocessExecutorService>,
    allow_windows_bash_fallback: bool,
}
impl NativeHookHost {
    pub fn new(delegate: Arc<dyn HookHost>) -> Self {
        Self {
            delegate,
            executor: std::sync::OnceLock::new(),
            allow_windows_bash_fallback: false,
        }
    }
    /// Binds the process executor directly; the plugin normally attaches it from the runtime.
    pub fn with_executor(self, executor: SubprocessExecutorService) -> Self {
        let _ = self.executor.set(executor);
        self
    }
    /// Trusted composition-root policy, corresponding to allowWindowsBashFallback.
    /// Default is false; user hook declarations cannot enable this capability.
    pub fn with_windows_bash_fallback(mut self, allow: bool) -> Self {
        self.allow_windows_bash_fallback = allow;
        self
    }
}
impl HookHost for NativeHookHost {
    fn workspace_trusted<'a>(
        &'a self,
        request: &'a ExecuteCodeAgentHookRequest,
    ) -> HookFuture<'a, bool> {
        self.delegate.workspace_trusted(request)
    }

    fn callback<'a>(
        &'a self,
        call: &'a HookInvocation,
        reference: &'a CallbackRef,
    ) -> HookFuture<'a, CallbackOutput> {
        self.delegate.callback(call, reference)
    }

    fn environment<'a>(
        &'a self,
        call: &'a HookInvocation,
    ) -> HookFuture<'a, BTreeMap<String, String>> {
        self.delegate.environment(call)
    }
    fn authorize<'a>(&'a self, call: &'a HookInvocation) -> HookFuture<'a, HookGrants> {
        self.delegate.authorize(call)
    }
    fn matches<'a>(&'a self, pattern: &'a str, value: &'a str) -> HookFuture<'a, bool> {
        self.delegate.matches(pattern, value)
    }
    fn condition<'a>(
        &'a self,
        rule: &'a str,
        input: &'a serde_json::Value,
    ) -> HookFuture<'a, bool> {
        self.delegate.condition(rule, input)
    }
    fn deliver<'a>(
        &'a self,
        req: &'a ExecuteCodeAgentHookRequest,
        result: HookResult,
    ) -> HookFuture<'a, ()> {
        self.delegate.deliver(req, result)
    }
    fn attach_process_executor(&self, executor: SubprocessExecutorService) {
        let _ = self.executor.set(executor);
    }
    fn attach_mcp_executor(&self, executor: mcp_contracts::hooks::McpToolHookExecutorService) {
        self.delegate.attach_mcp_executor(executor);
    }
    fn attach_readonly_agent(&self, runner: hook_management_contracts::ReadonlyAgentRunner) {
        self.delegate.attach_readonly_agent(runner);
    }
    fn attach_prompt_runner(&self, runner: hook_management_contracts::PromptRunner) {
        self.delegate.attach_prompt_runner(runner);
    }
    fn execute<'a>(&'a self, call: &'a HookInvocation) -> HookFuture<'a, HookRawOutput> {
        Box::pin(async move {
            if matches!(call.definition.handler, HookHandler::Command { .. }) {
                let environment = self.delegate.environment(call).await?;
                run_command(
                    call,
                    environment,
                    self.executor.get(),
                    self.allow_windows_bash_fallback,
                )
                .await
            } else if matches!(call.definition.handler, HookHandler::Http { .. }) {
                crate::http::execute(self.delegate.as_ref(), call).await
            } else {
                self.delegate.execute(call).await
            }
        })
    }
}

/// Stops the provider's process range when the invocation stops observing it.
///
/// The provider owns the range: dropping its wait future is not a termination request, so this
/// guard both cancels the shared token and asks for an explicit terminate on the current runtime.
struct StopOnDrop {
    cancellation: subprocess_contracts::CancellationToken,
    handle: Arc<dyn subprocess_contracts::SubprocessHandle>,
}

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.cancellation.cancel();
        let handle = self.handle.clone();
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                let _ = handle.terminate().await;
            });
        }
    }
}

fn subprocess_error(error: SubprocessError) -> HookError {
    match error {
        SubprocessError::Unavailable => HookError::Unavailable("subprocess executor".into()),
        other => HookError::Execution(other.to_string()),
    }
}

fn environment_from(environment: &BTreeMap<String, String>) -> SubprocessEnvironment {
    environment
        .iter()
        .map(|(key, value)| (OsString::from(key), Some(OsString::from(value))))
        .collect()
}

/// Chooses the program and argument vector for one hook command.
///
/// `Ok((program, args))` carries a program name or an absolute path; resolution happens through
/// the shared executor so that PATH handling stays in one place.
/// Windows 上可用的 bash 路径；`None` 表示探测过且没有可用实例。
#[cfg(windows)]
fn windows_bash() -> Option<std::path::PathBuf> {
    static BASH: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
    BASH.get_or_init(|| {
        let path = std::env::var_os("PATH").unwrap_or_default();
        bash_candidates(&path, &|candidate| candidate.is_file(), &|name| {
            std::env::var_os(name)
        })
        .into_iter()
        .find(|bash| usable_bash(bash))
    })
    .clone()
}

/// 文件系统判定可用性：文件存在且不是 WSL 的 `bash.exe` shim（WindowsApps/System32
/// 下的 bash.exe 只是别名、无法执行）。边界检查禁止工具插件 spawn 进程，故不启动验证。
#[cfg(windows)]
fn usable_bash(bash: &std::path::Path) -> bool {
    if !bash.is_file() {
        return false;
    }
    !bash.components().any(|component| {
        let name = component.as_os_str().to_string_lossy().to_ascii_lowercase();
        name == "windowsapps" || name == "system32"
    })
}

/// 探测顺序与 Bash 工具的查找保持一致：`git.exe` 相邻的 git-bash 在前，
/// 常见安装目录次之，PATH 裸 bash 最后，这样 WSL shim 不能一票否决探测。
#[cfg(windows)]
fn bash_candidates(
    path: &std::ffi::OsStr,
    file_exists: &dyn Fn(&std::path::Path) -> bool,
    env: &dyn Fn(&str) -> Option<std::ffi::OsString>,
) -> Vec<std::path::PathBuf> {
    let mut candidates: Vec<std::path::PathBuf> = Vec::new();
    let mut push = |bash: std::path::PathBuf| {
        if !candidates.contains(&bash) {
            candidates.push(bash);
        }
    };
    for directory in std::env::split_paths(path) {
        if directory.is_absolute()
            && file_exists(&directory.join("git.exe"))
            && let Some(root) = directory.parent()
        {
            push(root.join("bin/bash.exe"));
        }
    }
    for (variable, relative) in [
        ("ProgramFiles", "Git/bin/bash.exe"),
        ("ProgramFiles(x86)", "Git/bin/bash.exe"),
    ] {
        if let Some(root) = env(variable) {
            push(std::path::PathBuf::from(root).join(relative));
        }
    }
    for root in ["C:\\cygwin64", "C:\\cygwin"] {
        push(std::path::PathBuf::from(root).join("bin/bash.exe"));
    }
    for directory in std::env::split_paths(path) {
        if directory.is_absolute() {
            push(directory.join("bash.exe"));
        }
    }
    candidates
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg(windows)]
pub(crate) enum WindowsShellChoice {
    Bash,
    PowerShell,
    Cmd,
    Unavailable,
}

/// 3.x and Claude Code prefer `command` through a local bash; PowerShell is the
/// fallback only when no usable bash exists or the declaration asks for it.
#[cfg(windows)]
pub(crate) fn select_windows_shell(
    dialect: HookDialect,
    shell_preference: Option<&str>,
    has_command: bool,
    bash_available: bool,
    has_powershell: bool,
) -> WindowsShellChoice {
    match shell_preference {
        Some("bash") => {
            if bash_available && has_command {
                WindowsShellChoice::Bash
            } else {
                WindowsShellChoice::Unavailable
            }
        }
        Some("powershell") => WindowsShellChoice::PowerShell,
        _ if dialect != HookDialect::Codex && bash_available && has_command => {
            WindowsShellChoice::Bash
        }
        _ if shell_preference.is_none() && has_powershell => WindowsShellChoice::PowerShell,
        _ if shell_preference.is_none() && dialect == HookDialect::Codex => WindowsShellChoice::Cmd,
        _ => WindowsShellChoice::Unavailable,
    }
}

/// PowerShell parses a leading quoted string as a string expression, not a
/// command invocation. 3.x/sddp installers emit `"node.exe" "hook.js"`; prefix
/// the call operator so the quoted program actually runs when PowerShell is
/// the chosen shell. Scripts that already start with `&` or are unquoted
/// statements are left untouched.
#[cfg(windows)]
fn powershell_command_script(script: String) -> String {
    let trimmed = script.trim_start();
    if (trimmed.starts_with('"') || trimmed.starts_with('\'')) && !trimmed.starts_with('&') {
        format!("& {trimmed}")
    } else {
        script
    }
}

fn command_line(
    call: &HookInvocation,
    environment: &BTreeMap<String, String>,
    allow_windows_bash_fallback: bool,
) -> Result<(OsString, Vec<OsString>), HookError> {
    let HookHandler::Command { command, args } = &call.definition.handler else {
        unreachable!()
    };
    if let Some(args) = args {
        let program = expand_command(command, environment, call.origin.kind)?;
        let args = args
            .iter()
            .map(|arg| expand_command(arg, environment, call.origin.kind))
            .collect::<Result<Vec<_>, _>>()?;
        return Ok((
            OsString::from(program),
            args.into_iter().map(OsString::from).collect(),
        ));
    }
    let script = shell_command(command, environment, call.origin.kind, false)?;
    #[cfg(unix)]
    {
        let program = match call.origin.dialect {
            HookDialect::CodeAgent => "bash",
            HookDialect::Claude => "/bin/sh",
            HookDialect::Codex => environment
                .get("SHELL")
                .map(String::as_str)
                .unwrap_or("/bin/sh"),
        };
        let flag = if call.origin.dialect == HookDialect::Codex {
            "-lc"
        } else {
            "-c"
        };
        Ok((
            OsString::from(program),
            vec![OsString::from(flag), OsString::from(script)],
        ))
    }
    #[cfg(windows)]
    {
        let powershell = call
            .definition
            .command_powershell
            .as_ref()
            .map(|command| shell_command(command, environment, call.origin.kind, true))
            .transpose()?;
        let shell_preference = call.definition.shell.as_deref();
        let bash = windows_bash();
        let has_command = !script.trim().is_empty();
        let choice = select_windows_shell(
            call.origin.dialect,
            shell_preference,
            has_command,
            bash.is_some(),
            powershell.is_some(),
        );
        let use_bash = choice == WindowsShellChoice::Bash;
        let use_powershell = choice == WindowsShellChoice::PowerShell;
        let use_cmd = choice == WindowsShellChoice::Cmd;
        if choice == WindowsShellChoice::Unavailable && !allow_windows_bash_fallback {
            return Err(HookError::Execution(
                "ShellSelection::Error: no usable bash on Windows and no commandPowershell; configure commandPowershell or explicitly enable allowWindowsBashFallback".into(),
            ));
        }
        if use_cmd || use_powershell {
            let executable = if use_cmd { "cmd.exe" } else { "powershell.exe" };
            let program = environment
                .get("SystemRoot")
                .map(|root| {
                    OsString::from(
                        std::path::PathBuf::from(root)
                            .join(if use_cmd {
                                "System32/cmd.exe"
                            } else {
                                "System32/WindowsPowerShell/v1.0/powershell.exe"
                            })
                            .into_os_string(),
                    )
                })
                .unwrap_or_else(|| OsString::from(executable));
            let mut args: Vec<OsString> = if use_cmd {
                vec!["/D".into(), "/S".into(), "/C".into()]
            } else {
                vec![
                    "-NoLogo".into(),
                    "-NoProfile".into(),
                    "-NonInteractive".into(),
                    "-Command".into(),
                ]
            };
            args.push(OsString::from(if use_powershell {
                powershell_command_script(powershell.unwrap_or(script))
            } else {
                script
            }));
            return Ok((program, args));
        }
        if use_bash {
            return Ok((
                bash.as_deref()
                    .unwrap_or_else(|| std::path::Path::new("bash.exe"))
                    .as_os_str()
                    .to_os_string(),
                vec![OsString::from("-c"), OsString::from(script)],
            ));
        }
        agent_telemetry::event!(Warn, "hook.shell.fallback_bash_on_windows");
        tracing::warn!("hook.shell.fallback_bash_on_windows");
        Ok((
            bash.as_deref()
                .unwrap_or_else(|| std::path::Path::new("bash.exe"))
                .as_os_str()
                .to_os_string(),
            vec![OsString::from("-c"), OsString::from(script)],
        ))
    }
}

async fn run_command(
    call: &HookInvocation,
    mut environment: BTreeMap<String, String>,
    executor: Option<&SubprocessExecutorService>,
    allow_windows_bash_fallback: bool,
) -> Result<HookRawOutput, HookError> {
    let executor = executor.ok_or_else(|| HookError::Unavailable("subprocess executor".into()))?;
    // Values come from the session snapshot, never std::env::vars(). Strip secret/internal names
    // even if a host accidentally included them. This is intentionally not a configurable switch.
    environment.retain(|key, _| {
        let upper = key.to_ascii_uppercase();
        ![
            "TOKEN",
            "SECRET",
            "PASSWORD",
            "API_KEY",
            "APIKEY",
            "CREDENTIAL",
        ]
        .iter()
        .any(|word| upper.contains(word))
            && !upper.starts_with("CODEAGENT_INTERNAL_")
            && !upper.starts_with("CORDIS_INTERNAL_")
    });
    environment
        .entry("CODEAGENT3_PROJECT_DIR".into())
        .or_insert_with(|| call.origin.cwd.to_string_lossy().into());
    environment
        .entry("CLAUDE_PROJECT_DIR".into())
        .or_insert_with(|| call.origin.cwd.to_string_lossy().into());
    if call.origin.dialect == HookDialect::Codex {
        environment.remove("CLAUDE_PROJECT_DIR");
        environment.remove("CLAUDE_ENV_FILE");
    }
    let environment_event = call.origin.dialect != HookDialect::Codex
        && !call.request.decision_only
        && matches!(
            call.request.hook_name.as_str(),
            "SessionStart" | "Setup" | "CwdChanged" | "FileChanged"
        );
    // Every producer writes to invocation-owned staging. The engine commits only decoded success.
    let previous_environment = if environment_event {
        call.environment_file
            .as_ref()
            .map(|path| crate::environment::read(path))
            .transpose()?
            .unwrap_or_default()
    } else {
        String::new()
    };
    let staged_environment = if environment_event {
        let file = tempfile::NamedTempFile::new()
            .map_err(|error| HookError::Execution(error.to_string()))?;
        std::fs::write(file.path(), &previous_environment)
            .map_err(|error| HookError::Execution(error.to_string()))?;
        Some(file.into_temp_path())
    } else {
        None
    };
    let env_file = staged_environment.as_ref().map(|path| path.to_path_buf());
    if let Some(file) = &env_file {
        let path = file.to_string_lossy().to_string();
        environment.insert("CODEAGENT3_ENV_FILE".into(), path.clone());
        environment.insert("CLAUDE_ENV_FILE".into(), path);
    }
    if previous_environment.len() as usize > OUTPUT_LIMIT {
        return Err(HookError::Execution(
            "environment output limit exceeded".into(),
        ));
    }
    for (name, alias) in [
        ("CODEAGENT3_PLUGIN_ROOT", "CLAUDE_PLUGIN_ROOT"),
        ("CLAUDE_PLUGIN_ROOT", "CODEAGENT3_PLUGIN_ROOT"),
        ("CODEAGENT3_PLUGIN_DATA", "CLAUDE_PLUGIN_DATA"),
        ("CLAUDE_PLUGIN_DATA", "CODEAGENT3_PLUGIN_DATA"),
    ] {
        if let Some(value) = environment.get(alias).cloned() {
            environment.entry(name.into()).or_insert(value);
        }
    }
    let (program, args) = command_line(call, &environment, allow_windows_bash_fallback)?;
    if program.is_empty() {
        return Err(HookError::Execution("no hook command configured".into()));
    }
    let subprocess_environment = environment_from(&environment);
    let program = executor
        .resolve_executable(OsStr::new(&program), &subprocess_environment)
        .await
        .map_err(subprocess_error)?;
    let input = serde_json::to_vec(&call.request.input)
        .map_err(|error| HookError::Invalid(error.to_string()))?;
    let cancellation = subprocess_contracts::CancellationToken::new();
    let handle = executor
        .spawn(SubprocessSpec {
            program,
            args,
            cwd: call.request.cwd.clone(),
            env: subprocess_environment,
            stdin: SubprocessStdin::BytesIgnoringClosedInput(input),
            stdout: SubprocessOutputMode::Capture {
                max_bytes: OUTPUT_LIMIT,
            },
            stderr: SubprocessOutputMode::Capture {
                max_bytes: OUTPUT_LIMIT,
            },
            merge_output: false,
            termination_grace: TERMINATION_GRACE,
            cancellation: cancellation.clone(),
            on_output: None,
        })
        .map_err(subprocess_error)?;
    // Session end, plugin retirement or a dropped call must stop the provider's whole range.
    let _stop_on_drop = StopOnDrop {
        cancellation: cancellation.clone(),
        handle: handle.clone(),
    };
    let waiting = handle.wait();
    tokio::pin!(waiting);
    let outcome = match call.deadline {
        Some(deadline) => {
            let expiry = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline));
            tokio::pin!(expiry);
            tokio::select! {
                biased;
                result = &mut waiting => result.map_err(subprocess_error)?,
                _ = &mut expiry => {
                    // The invocation budget expired: stop the provider's range and keep the
                    // settlement receipt instead of leaving an unconfirmed process behind.
                    cancellation.cancel();
                    let _ = handle.terminate().await;
                    let _ = (&mut waiting).await;
                    return Err(HookError::Timeout);
                }
            }
        }
        None => waiting.await.map_err(subprocess_error)?,
    };
    if outcome.stdout.truncated || outcome.stderr.truncated {
        return Err(HookError::Execution("output limit exceeded".into()));
    }
    let decode = |stream: subprocess_contracts::CapturedStream, name: &str| {
        String::from_utf8(stream.bytes)
            .map_err(|_| HookError::Execution(format!("{name} is not UTF-8")))
    };
    let mut result = HookRawOutput {
        exit_code: outcome.exit_code.unwrap_or(1),
        stdout: decode(outcome.stdout, "output")?,
        stderr: decode(outcome.stderr, "error output")?,
        environment_script: None,
    };
    if let Some(file) = env_file {
        let text = crate::environment::read(&file)?;
        if !text.is_empty() {
            let delta = text.strip_prefix(&previous_environment).unwrap_or(&text);
            if !delta.is_empty() {
                result.environment_script = Some(delta.to_owned());
            }
        }
    }
    Ok(result)
}

fn expand_command(
    text: &str,
    environment: &BTreeMap<String, String>,
    kind: HookSourceKind,
) -> Result<String, HookError> {
    let mut output = text.to_owned();
    for (name, alias) in [
        ("CODEAGENT3_PLUGIN_ROOT", "CLAUDE_PLUGIN_ROOT"),
        ("CLAUDE_PLUGIN_ROOT", "CODEAGENT3_PLUGIN_ROOT"),
        ("CODEAGENT3_PLUGIN_DATA", "CLAUDE_PLUGIN_DATA"),
        ("CLAUDE_PLUGIN_DATA", "CODEAGENT3_PLUGIN_DATA"),
    ] {
        let pattern = format!("${{{name}}}");
        if output.contains(&pattern) {
            if kind != HookSourceKind::Plugin {
                return Err(HookError::Denied("hook.placeholder_invalid".into()));
            }
            let value = environment
                .get(name)
                .or_else(|| environment.get(alias))
                .ok_or_else(|| {
                    HookError::Unavailable("plugin directory environment unavailable".into())
                })?;
            output = output.replace(&pattern, value);
        }
    }
    let mut rest = output.as_str();
    let mut expanded = String::new();
    while let Some(start) = rest.find("${user_config.") {
        if kind != HookSourceKind::Plugin {
            return Err(HookError::Denied("hook.placeholder_invalid".into()));
        }
        let end = rest[start..]
            .find('}')
            .map(|n| n + start)
            .ok_or_else(|| HookError::Invalid("unclosed user_config placeholder".into()))?;
        let name = &rest[start + 14..end];
        let name: String = name
            .chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() {
                    ch.to_ascii_uppercase()
                } else {
                    '_'
                }
            })
            .collect();
        let key = format!("CODEAGENT3_PLUGIN_OPTION_{name}");
        let value = environment.get(&key).ok_or_else(|| {
            HookError::Unavailable("plugin option environment unavailable".into())
        })?;
        expanded.push_str(&rest[..start]);
        expanded.push_str(value);
        rest = &rest[end + 1..];
    }
    expanded.push_str(rest);
    Ok(expanded)
}

fn shell_command(
    text: &str,
    environment: &BTreeMap<String, String>,
    kind: HookSourceKind,
    powershell: bool,
) -> Result<String, HookError> {
    // Validate scope and required variables without placing their values in the program text.
    let _ = expand_command(text, environment, kind)?;
    let mut output = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("${user_config.") {
        let end = rest[start..]
            .find('}')
            .map(|end| end + start)
            .ok_or_else(|| HookError::Invalid("unclosed plugin option".into()))?;
        let name: String = rest[start + 14..end]
            .chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() {
                    ch.to_ascii_uppercase()
                } else {
                    '_'
                }
            })
            .collect();
        output.push_str(&rest[..start]);
        let key = format!("CODEAGENT3_PLUGIN_OPTION_{name}");
        output.push_str(&if powershell {
            format!("$env:{key}")
        } else {
            format!("${{{key}}}")
        });
        rest = &rest[end + 1..];
    }
    output.push_str(rest);
    if powershell {
        for name in [
            "CODEAGENT3_PLUGIN_ROOT",
            "CLAUDE_PLUGIN_ROOT",
            "CODEAGENT3_PLUGIN_DATA",
            "CLAUDE_PLUGIN_DATA",
        ] {
            output = output.replace(&format!("${{{name}}}"), &format!("$env:{name}"));
        }
    }
    Ok(output)
}

#[cfg(all(test, windows))]
#[path = "../tests/unit/command_shell.rs"]
mod tests;
