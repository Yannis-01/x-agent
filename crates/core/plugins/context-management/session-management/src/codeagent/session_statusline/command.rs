//! 状态栏命令的执行：选择 shell、组装子进程规格、限时等待，并把结果映射为响应。
//!
//! 命令是用户在 `statusLine.command` 里配置的一行 shell 命令，做法与 hooks 一致：
//! - shell：Unix 用 `bash -c`；Windows 优先用本机可用的 bash（探测顺序同 hooks：`git.exe`
//!   相邻的 git-bash、常见安装目录、PATH，并排除 WSL 的 shim），没有时回退 PowerShell。
//! - 工作目录是会话的工作目录，并注入 `CODEAGENT3_PROJECT_DIR` 与 `CLAUDE_PROJECT_DIR`；
//!   其余环境变量由子进程执行器提供（已剔除敏感项）。
//! - 简报的 JSON 写进标准输入；标准输出与标准错误各保留至多 64 KiB；超过 5 秒没有退出，
//!   或者调用方放弃等待时，终止进程。
//!
//! TODO(session-statusline): 执行前不判断工作区是否受信任。hooks 在运行用户配置的命令之前
//! 会先确认这一点，而这个判断目前没有面向本组件的入口，所以状态栏命令直接执行，项目级
//! `.cac/settings.json` 里的 `statusLine` 也会执行。解除条件：hook 域或权限域提供工作区
//! 信任的查询入口，本组件在执行前调用它。
//!
//! 为了让测试不启动真实进程，执行入口是 [`StatuslineRunner`] 端口；生产实现
//! [`SubprocessStatuslineRunner`] 经 `SubprocessExecutorService` 执行。

use context_management_contracts::BoxFuture;
use core_wire::responses::session::StatusLineResponse;
#[cfg(windows)]
use std::ffi::OsStr;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use subprocess_contracts::{
    CancellationToken, SubprocessEnvironment, SubprocessExecutor, SubprocessExecutorService,
    SubprocessHandle, SubprocessOutputMode, SubprocessSpec, SubprocessStdin,
};

/// 标准输出与标准错误各自保留的上限：状态栏只有一行，超出的部分不进内存。
const OUTPUT_LIMIT_BYTES: usize = 64 * 1024;

/// 状态栏命令的默认时限：状态栏每次刷新都会调用，不能让一条命令长期占住请求。
const DEFAULT_COMMAND_TIMEOUT: Duration = Duration::from_secs(5);

/// 超时后留给进程自行退出的时间，超过后由执行器强制终止。
const TERMINATION_GRACE: Duration = Duration::from_millis(1500);

/// 一次状态栏命令的执行请求。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommandRequest<'a> {
    /// 用户配置的命令：一行 shell 命令。
    pub command: &'a str,
    /// 会话的工作目录（绝对路径）。
    pub cwd: &'a Path,
    /// 写进标准输入的内容：状态简报的 JSON。
    pub stdin: &'a [u8],
}

/// 一次状态栏命令的执行结果。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommandOutput {
    /// 进程的退出码；被信号终止或超时时为 `None`。
    pub exit_code: Option<i32>,
    /// 标准输出。
    pub stdout: String,
    /// 命令超过时限后被终止。
    pub timed_out: bool,
    /// 输出超过了保留上限。
    pub truncated: bool,
}

/// 命令执行失败的原因。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CommandError {
    /// 进程没有启动：找不到可用的程序，或子进程执行器拒绝了这次启动。
    NotStarted,
}

/// 状态栏命令的执行端口。
pub trait StatuslineRunner: Send + Sync {
    /// 执行一条命令并等到它退出（或超时）。
    fn run<'a>(
        &'a self,
        request: CommandRequest<'a>,
    ) -> BoxFuture<'a, Result<CommandOutput, CommandError>>;
}

/// 启动命令所用的程序与参数。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ShellInvocation {
    /// 程序名或绝对路径；解析交给子进程执行器。
    pub program: OsString,
    /// 参数，最后一项是命令本身。
    pub args: Vec<OsString>,
}

/// 执行命令所用的 shell。
///
/// 选择在 `shell` 里执行 `command` 所用的程序与参数。bash 经 `-c` 执行命令；PowerShell 关掉
/// 启动画面、用户配置与交互提示，再经 `-Command` 执行命令。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Shell {
    /// `bash -c <命令>`：Unix 上是 PATH 上的 `bash`，Windows 上是本机找到的 bash。
    Bash(OsString),
    /// Windows 上没有可用的 bash 时回退到 PowerShell。
    PowerShell(PathBuf),
}

/// 组装在 `shell` 里执行 `command` 所用的程序与参数。
pub fn shell_invocation(command: &str, shell: Shell) -> ShellInvocation {
    let script = OsString::from(command);
    match shell {
        Shell::Bash(bash) => ShellInvocation {
            program: bash,
            args: vec![OsString::from("-c"), script],
        },
        Shell::PowerShell(powershell) => ShellInvocation {
            program: powershell.into_os_string(),
            args: vec![
                OsString::from("-NoLogo"),
                OsString::from("-NoProfile"),
                OsString::from("-NonInteractive"),
                OsString::from("-Command"),
                script,
            ],
        },
    }
}

/// 本机执行状态栏命令所用的 shell：优先本机找到的 bash，没有时回退 PowerShell。
#[cfg(windows)]
fn local_shell() -> Shell {
    windows_bash()
        .map(|bash| Shell::Bash(bash.into_os_string()))
        .unwrap_or_else(|| Shell::PowerShell(powershell_path()))
}

/// 本机执行状态栏命令所用的 shell：Unix 一律用 PATH 上的 `bash`。
#[cfg(not(windows))]
fn local_shell() -> Shell {
    Shell::Bash(OsString::from("bash"))
}

/// Windows 上 PowerShell 的路径：优先系统目录里的那份，找不到时交给执行器按 PATH 解析。
#[cfg(windows)]
pub(crate) fn powershell_path() -> PathBuf {
    std::env::var_os("SystemRoot")
        .map(|root| {
            PathBuf::from(root)
                .join("System32")
                .join("WindowsPowerShell")
                .join("v1.0")
                .join("powershell.exe")
        })
        .unwrap_or_else(|| PathBuf::from("powershell.exe"))
}

/// WSL 的 `bash.exe` 只是启动 WSL 的别名，不能用来执行命令。
#[cfg(windows)]
pub(crate) fn is_wsl_shim(bash: &Path) -> bool {
    bash.components().any(|component| {
        let name = component.as_os_str().to_string_lossy().to_ascii_lowercase();
        name == "windowsapps" || name == "system32"
    })
}

/// 探测顺序与 hooks 保持一致：`git.exe` 相邻的 git-bash 在前，常见安装目录次之，PATH 上的
/// bash 最后，这样 WSL 的 shim 不能抢先。
#[cfg(windows)]
pub(crate) fn bash_candidates(
    path: &OsStr,
    file_exists: &dyn Fn(&Path) -> bool,
    env: &dyn Fn(&str) -> Option<OsString>,
) -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    let mut push = |bash: PathBuf| {
        if !candidates.contains(&bash) {
            candidates.push(bash);
        }
    };
    for directory in std::env::split_paths(path) {
        if let Some(root) = directory
            .parent()
            .filter(|_| directory.is_absolute() && file_exists(&directory.join("git.exe")))
        {
            push(root.join("bin").join("bash.exe"));
        }
    }
    for (variable, relative) in [
        ("ProgramFiles", "Git/bin/bash.exe"),
        ("ProgramFiles(x86)", "Git/bin/bash.exe"),
    ] {
        if let Some(root) = env(variable) {
            push(PathBuf::from(root).join(relative));
        }
    }
    for root in [r"C:\cygwin64", r"C:\cygwin"] {
        push(PathBuf::from(root).join("bin").join("bash.exe"));
    }
    for directory in std::env::split_paths(path) {
        if directory.is_absolute() {
            push(directory.join("bash.exe"));
        }
    }
    candidates
}

/// 本机可用的 bash；探测过但没有可用实例时为 `None`。结果只与进程环境有关，只探测一次。
#[cfg(windows)]
pub(crate) fn windows_bash() -> Option<PathBuf> {
    static BASH: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    BASH.get_or_init(|| {
        let path = std::env::var_os("PATH").unwrap_or_default();
        bash_candidates(&path, &|candidate| candidate.is_file(), &|name| {
            std::env::var_os(name)
        })
        .into_iter()
        .find(|bash| bash.is_file() && !is_wsl_shim(bash))
    })
    .clone()
}

/// 注入给命令的环境变量：会话的工作目录。两个名字分别对应本产品与 Claude Code 的约定。
fn project_environment(cwd: &Path) -> SubprocessEnvironment {
    let directory = Some(cwd.as_os_str().to_owned());
    [
        (OsString::from("CODEAGENT3_PROJECT_DIR"), directory.clone()),
        (OsString::from("CLAUDE_PROJECT_DIR"), directory),
    ]
    .into_iter()
    .collect()
}

/// 调用方不再等待时停掉执行器的进程范围。
///
/// 进程范围归执行器所有：丢弃等待它的 future 不等于请求终止，所以这个守卫既取消共享的
/// 取消令牌，也在当前运行时上另行发起一次终止。
struct StopOnDrop {
    cancellation: CancellationToken,
    handle: Arc<dyn SubprocessHandle>,
}

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.cancellation.cancel();
        let handle = Arc::clone(&self.handle);
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                let _ = handle.terminate().await;
            });
        }
    }
}

/// 把命令结果映射为端点响应。
///
/// 退出码为 0 且没有超时、没有被截断时才算成功，`output` 是去掉首尾空白后的标准输出；
/// 否则 `succeeded` 为 `false` 并省略 `output`。`command` 是实际启动过的命令，进程没有启动
/// 时省略。
pub fn response_for(
    command: &str,
    result: Result<CommandOutput, CommandError>,
) -> StatusLineResponse {
    let failed = StatusLineResponse {
        output: None,
        succeeded: false,
        command: Some(command.to_owned()),
    };
    let Ok(output) = result else {
        return StatusLineResponse {
            command: None,
            ..failed
        };
    };
    if output.exit_code != Some(0) || output.timed_out || output.truncated {
        return failed;
    }
    StatusLineResponse {
        output: Some(output.stdout.trim().to_owned()),
        succeeded: true,
        command: Some(command.to_owned()),
    }
}

/// 生产实现：经 `SubprocessExecutorService` 启动 shell 并等到命令退出。
#[derive(Clone)]
pub struct SubprocessStatuslineRunner {
    executor: SubprocessExecutorService,
    /// 命令的时限。
    timeout: Duration,
}

impl SubprocessStatuslineRunner {
    /// 用子进程执行器构造执行器；命令的时限为默认的 5 秒。
    pub fn new(executor: Arc<SubprocessExecutorService>) -> Self {
        Self {
            executor: (*executor).clone(),
            timeout: DEFAULT_COMMAND_TIMEOUT,
        }
    }

    /// 设置命令的时限：超过之后进程被终止，按失败处理。
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

impl StatuslineRunner for SubprocessStatuslineRunner {
    fn run<'a>(
        &'a self,
        request: CommandRequest<'a>,
    ) -> BoxFuture<'a, Result<CommandOutput, CommandError>> {
        Box::pin(async move {
            let shell = shell_invocation(request.command, local_shell());
            let env = project_environment(request.cwd);
            let program = self
                .executor
                .resolve_executable(&shell.program, &env)
                .await
                .map_err(|_| CommandError::NotStarted)?;
            let cancellation = CancellationToken::new();
            let handle = self
                .executor
                .spawn(SubprocessSpec {
                    program,
                    args: shell.args,
                    cwd: request.cwd.to_owned(),
                    env,
                    stdin: SubprocessStdin::BytesIgnoringClosedInput(request.stdin.to_vec()),
                    stdout: SubprocessOutputMode::Capture {
                        max_bytes: OUTPUT_LIMIT_BYTES,
                    },
                    stderr: SubprocessOutputMode::Capture {
                        max_bytes: OUTPUT_LIMIT_BYTES,
                    },
                    on_output: None,
                    merge_output: false,
                    termination_grace: TERMINATION_GRACE,
                    cancellation: cancellation.clone(),
                })
                .map_err(|_| CommandError::NotStarted)?;
            // 请求被取消或本插件退役时，调用方丢弃这次调用：停掉执行器的整个进程范围。
            let _stop_on_drop = StopOnDrop {
                cancellation: cancellation.clone(),
                handle: handle.clone(),
            };
            let waiting = handle.wait();
            tokio::pin!(waiting);
            tokio::select! {
                biased;
                result = &mut waiting => {
                    let outcome = result.map_err(|_| CommandError::NotStarted)?;
                    Ok(CommandOutput {
                        exit_code: outcome.exit_code,
                        stdout: String::from_utf8_lossy(&outcome.stdout.bytes).into_owned(),
                        timed_out: false,
                        truncated: outcome.stdout.truncated || outcome.stderr.truncated,
                    })
                }
                _ = tokio::time::sleep(self.timeout) => {
                    // 超时：终止整个进程范围并等到回收凭证，不留后台进程。
                    cancellation.cancel();
                    let _ = handle.terminate().await;
                    let _ = (&mut waiting).await;
                    Ok(CommandOutput {
                        exit_code: None,
                        stdout: String::new(),
                        timed_out: true,
                        truncated: false,
                    })
                }
            }
        })
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/session_statusline/command_tests.rs"]
mod command_tests;
