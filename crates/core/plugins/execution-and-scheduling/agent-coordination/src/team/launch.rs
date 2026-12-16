//! 分屏启动器：把一份启动规格翻成 tmux / iTerm2 的终端命令，并（可选地）真的执行它。
//!
//! # 命令一律走 argv
//!
//! tmux 的两个形态都用 argv 数组传参，不拼 shell 字符串：成员名、团队名与工作目录都可能含空格、
//! 分号或引号，拼接会把"打开一个终端页"变成"执行一段用户可控的命令"。
//!
//! iTerm2 没有 argv 通道（AppleScript 的 `split ... command` 只接受一行文本），因此这一条路径必须
//! 做两层转义：POSIX shell 单引号转义 + AppleScript 字符串转义。两层都是纯函数，各有单测钉住
//! 引号、反斜杠与控制字符的取值。
//!
//! # 端口与执行
//!
//! [`PaneLauncher`] 是协调器看得见的唯一形状；生产实现 [`SubprocessPaneLauncher`] 经
//! `SubprocessExecutorService` 调一次外部命令就返回——tmux 的终端页活在 tmux 服务里，杀父进程
//! 不会带走它，因此"启动"本来就是一个一次性子进程。测试用记录型替身，断言 argv 与失败处置。
//!
//! # 失败处置
//!
//! 启动失败返回 [`AgentCoordinationError::Runtime`]（`detail` 可能含本机路径，只用于进程内诊断），
//! 由协调器按"派生失败"把成员行撤回。**不做**"分屏失败就悄悄改走进程内"的替代：用户要的是可见
//! 的终端页，改走进程内会让名册与界面同时说谎。

use std::ffi::OsString;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use agent_coordination_contracts::AgentCoordinationError;
use agent_coordination_contracts::team::RuntimeBackend;
use subprocess_contracts::{
    CancellationToken, SubprocessEnvironment, SubprocessExecutor, SubprocessOutputMode,
    SubprocessSpec, SubprocessStdin,
};

/// 一次分屏启动的规格。
///
/// 只描述"在哪个终端里、以什么命令、从哪个目录"启动成员宿主；成员侧的会话、身份与轮次细节都在
/// 启动规格文件里（由成员宿主自己读），不进命令行——参数越长越容易撞上命令行长度上限，也更容易
/// 在日志里泄漏内容。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LaunchSpec {
    /// 目标后端；只接受 [`RuntimeBackend::Tmux`] / [`RuntimeBackend::Iterm2`]。
    pub backend: RuntimeBackend,
    /// tmux 形态：`true` 表示另起外部会话（当前不在 tmux 内），`false` 表示在当前窗口分屏。
    pub external_tmux: bool,
    /// 团队名；用于 tmux 会话名与诊断。
    pub team_name: String,
    /// 成员名；用于 tmux 会话名与诊断。
    pub member_name: String,
    /// 成员宿主的工作目录，必须是绝对路径。
    pub cwd: PathBuf,
    /// 成员宿主可执行文件的绝对路径。
    pub program: PathBuf,
    /// 传给成员宿主的参数（例如 `--team-member <spec>`）。
    pub args: Vec<String>,
}

/// 一次成功启动的分屏。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LaunchedPane {
    /// 成员实际使用的后端。
    pub backend: RuntimeBackend,
    /// tmux pane 标识；iTerm2 形态拿不到稳定标识时为 `None`（只影响精确关闭终端页）。
    pub pane_id: Option<String>,
    /// 启动时使用的工作目录；关闭终端页时作为子进程的工作目录。
    pub cwd: PathBuf,
}

/// 分屏启动器的异步结果。
pub type LaunchFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<T, AgentCoordinationError>> + Send + 'a>>;

/// 在终端里拉起成员宿主的端口。
///
/// 协调器只依赖这个形状：生产实现调外部命令，测试实现记录调用并按需失败。
pub trait PaneLauncher: Send + Sync {
    /// 按规格开一个终端页；成功后返回可寻址的 pane。
    fn launch<'a>(&'a self, spec: &'a LaunchSpec) -> LaunchFuture<'a, LaunchedPane>;

    /// 关闭一个已经打开的终端页；找不到 pane 或无标识时视为已达成目标。
    fn close<'a>(&'a self, pane: &'a LaunchedPane) -> LaunchFuture<'a, ()>;
}

/// tmux 分屏（或外部 tmux 会话）的 argv。
///
/// 形态固定：
///
/// - 当前在 tmux 内：`split-window -d -P -F "#{pane_id}" -c <cwd> -- <program> <args...>`
/// - 需要外部会话：`new-session -d -P -F "#{pane_id}" -s <session> -c <cwd> -- <program> <args...>`
///
/// `-P -F "#{pane_id}"` 让 tmux 把新 pane 的标识打到标准输出；拿不到标识只影响精确关闭，
/// 不影响启动本身。
///
/// # 错误
///
/// `backend` 不是 tmux 时返回 [`AgentCoordinationError::Internal`]：这是调用方的装配错误，
/// 不是用户输入错误。
pub fn tmux_argv(spec: &LaunchSpec) -> Result<Vec<String>, AgentCoordinationError> {
    if spec.backend != RuntimeBackend::Tmux {
        return Err(AgentCoordinationError::Internal {
            detail: "the tmux launcher received a non-tmux spec".to_owned(),
        });
    }
    let mut argv = if spec.external_tmux {
        vec![
            "new-session".to_owned(),
            "-d".to_owned(),
            "-P".to_owned(),
            "-F".to_owned(),
            "#{pane_id}".to_owned(),
            "-s".to_owned(),
            tmux_session_name(spec),
        ]
    } else {
        vec![
            "split-window".to_owned(),
            "-d".to_owned(),
            "-P".to_owned(),
            "-F".to_owned(),
            "#{pane_id}".to_owned(),
        ]
    };
    argv.push("-c".to_owned());
    argv.push(display_path(&spec.cwd));
    argv.push("--".to_owned());
    argv.push(display_path(&spec.program));
    argv.extend(spec.args.iter().cloned());
    Ok(argv)
}

/// tmux 会话名：`codeagent-<team>-<member>`，只保留 alnum、`-` 与 `_`。
///
/// tmux 的会话名不接受 `.`、`:` 这类字符，且会出现在 `tmux ls` 里。团队名与成员名都是单段名字
/// （协调器已校验），这里再做一次字符过滤，避免把奇怪字符带进 tmux 服务的命名空间。
pub fn tmux_session_name(spec: &LaunchSpec) -> String {
    let mut name = String::from("codeagent");
    for segment in [spec.team_name.as_str(), spec.member_name.as_str()] {
        if segment.is_empty() {
            continue;
        }
        name.push('-');
        for character in segment.chars() {
            if character.is_ascii_alphanumeric() || character == '-' || character == '_' {
                name.push(character);
            } else {
                name.push('-');
            }
        }
    }
    name.truncate(64);
    if name == "codeagent" {
        name.push_str("-member");
    }
    name
}

/// iTerm2 分屏的 AppleScript。
///
/// 形态：在当前窗口的当前会话上做垂直分屏，命令是 `cd <cwd> && exec <program> <args...>`。
/// 命令文本先按 POSIX shell 单引号规则转义，再按 AppleScript 字符串规则转义，两层都必须做过，
/// 否则成员名里一个引号就能提前结束字符串。
///
/// # 错误
///
/// `backend` 不是 iTerm2 时返回 [`AgentCoordinationError::Internal`]。
pub fn iterm2_script(spec: &LaunchSpec) -> Result<String, AgentCoordinationError> {
    if spec.backend != RuntimeBackend::Iterm2 {
        return Err(AgentCoordinationError::Internal {
            detail: "the iTerm2 launcher received a non-iTerm2 spec".to_owned(),
        });
    }
    let command = shell_command(spec);
    let escaped = escape_applescript(&command);
    Ok(format!(
        "tell application \"iTerm2\"\n  tell current session of current window\n    \
         split vertically with default profile command \"{escaped}\"\n  end tell\nend tell"
    ))
}

/// 在成员宿主工作目录里执行它的完整 shell 命令（iTerm2 形态使用）。
fn shell_command(spec: &LaunchSpec) -> String {
    let mut command = format!(
        "cd {} && exec {}",
        shell_quote(&display_path(&spec.cwd)),
        shell_quote(&display_path(&spec.program))
    );
    for argument in &spec.args {
        command.push(' ');
        command.push_str(&shell_quote(argument));
    }
    command
}

/// POSIX shell 单引号转义：单引号内部原样保留一切字符，`'` 自身写成 `'\''`。
pub fn shell_quote(value: &str) -> String {
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('\'');
    for character in value.chars() {
        if character == '\'' {
            quoted.push_str("'\\''");
        } else {
            quoted.push(character);
        }
    }
    quoted.push('\'');
    quoted
}

/// AppleScript 字符串字面量转义。
///
/// 反斜杠与双引号加反斜杠；换行、回车、制表等控制字符替换成空格——AppleScript 的字符串字面量
/// 不支持 `\n` 这类转义，原样放进去会破坏脚本。控制字符出现在成员名或路径里的概率极低，替换成
/// 空格仍然保留了"参数还是同一个参数"的语义（路径里真的带换行时该路径本身就无法在终端里可靠
/// 使用）。
pub fn escape_applescript(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            character if character.is_control() => escaped.push(' '),
            character => escaped.push(character),
        }
    }
    escaped
}

/// 把路径渲染成命令行里的字符串；非 UTF-8 路径按有损渲染，避免整个启动因为一个字节失败。
fn display_path(path: &std::path::Path) -> String {
    path.to_string_lossy().into_owned()
}

/// 经统一子进程入口执行分屏命令的生产实现。
///
/// 它只调一次外部命令：tmux 的终端页由 tmux 服务持有，iTerm2 的分屏由 iTerm2 持有；本进程既不
/// 等待终端页退出，也不持有它的标准输入输出。
pub struct SubprocessPaneLauncher {
    /// 统一子进程执行入口（沙箱、环境清洗与可执行文件解析都走它）。
    executor: Arc<dyn SubprocessExecutor>,
}

impl SubprocessPaneLauncher {
    /// 用宿主给出的子进程执行入口构造启动器。
    pub fn new(executor: Arc<dyn SubprocessExecutor>) -> Self {
        Self { executor }
    }

    /// 执行一次外部命令并返回标准输出；非零退出按失败返回。
    async fn run(
        &self,
        program: &str,
        args: Vec<String>,
        cwd: PathBuf,
    ) -> Result<String, AgentCoordinationError> {
        let environment = SubprocessEnvironment::new();
        let resolved = self
            .executor
            .resolve_executable(std::ffi::OsStr::new(program), &environment)
            .await
            .map_err(|error| AgentCoordinationError::Runtime {
                detail: error.to_string(),
            })?;
        let spec = SubprocessSpec {
            program: resolved,
            args: args.into_iter().map(OsString::from).collect(),
            cwd,
            env: environment,
            stdin: SubprocessStdin::Ignore,
            stdout: SubprocessOutputMode::Capture {
                max_bytes: 8 * 1024,
            },
            stderr: SubprocessOutputMode::Capture {
                max_bytes: 4 * 1024,
            },
            merge_output: false,
            termination_grace: Duration::from_secs(5),
            cancellation: CancellationToken::new(),
            on_output: None,
        };
        let handle =
            self.executor
                .spawn(spec)
                .map_err(|error| AgentCoordinationError::Runtime {
                    detail: error.to_string(),
                })?;
        let outcome = handle
            .wait()
            .await
            .map_err(|error| AgentCoordinationError::Runtime {
                detail: error.to_string(),
            })?;
        if outcome.exit_code != Some(0) {
            return Err(AgentCoordinationError::Runtime {
                detail: format!("the split-pane command exited with {:?}", outcome.exit_code),
            });
        }
        Ok(String::from_utf8_lossy(&outcome.stdout.bytes).into_owned())
    }
}

impl PaneLauncher for SubprocessPaneLauncher {
    /// 启动一个终端页；tmux 形态从标准输出读回 pane 标识。
    fn launch<'a>(&'a self, spec: &'a LaunchSpec) -> LaunchFuture<'a, LaunchedPane> {
        Box::pin(async move {
            match spec.backend {
                RuntimeBackend::Tmux => {
                    let argv = tmux_argv(spec)?;
                    let stdout = self.run("tmux", argv, spec.cwd.clone()).await?;
                    let pane_id = stdout
                        .lines()
                        .map(str::trim)
                        .find(|line| !line.is_empty())
                        .map(str::to_owned);
                    Ok(LaunchedPane {
                        backend: spec.backend,
                        pane_id,
                        cwd: spec.cwd.clone(),
                    })
                }
                RuntimeBackend::Iterm2 => {
                    let script = iterm2_script(spec)?;
                    // `osascript -e <script>`：脚本是一段完整的多行 AppleScript。
                    self.run("osascript", vec!["-e".to_owned(), script], spec.cwd.clone())
                        .await?;
                    Ok(LaunchedPane {
                        backend: spec.backend,
                        pane_id: None,
                        cwd: spec.cwd.clone(),
                    })
                }
                RuntimeBackend::InProcess => Err(AgentCoordinationError::Internal {
                    detail: "the split-pane launcher received an in-process spec".to_owned(),
                }),
            }
        })
    }

    /// 关闭一个终端页：tmux 用 `kill-pane`，iTerm2 没有稳定 pane 标识时视为已达成目标。
    fn close<'a>(&'a self, pane: &'a LaunchedPane) -> LaunchFuture<'a, ()> {
        Box::pin(async move {
            match (pane.backend, pane.pane_id.as_deref()) {
                (RuntimeBackend::Tmux, Some(pane_id)) => {
                    self.run(
                        "tmux",
                        vec!["kill-pane".to_owned(), "-t".to_owned(), pane_id.to_owned()],
                        pane.cwd.clone(),
                    )
                    .await?;
                    Ok(())
                }
                // 没有可寻址的 pane 时只由调用方按 pid/租约收场：这里不假装关掉了什么。
                _ => Ok(()),
            }
        })
    }
}

/// 记录型启动器的测试替身用的数据没有放在生产模块里：见 `tests/unit/team/launch/tests.rs`。
#[cfg(test)]
#[path = "../../tests/unit/team/launch/tests.rs"]
mod tests;
