//! 技能和命令正文里的内联命令。
//!
//! 正文里可以嵌入命令，加载时执行，输出替换命令本身。有两种写法，与重构前相同：
//!
//! - 代码块：以 ```! 开头的围栏代码块，块的内容是一条命令；
//! - 行内：`!`命令``。`!` 必须位于行首或者空白字符之后，赋值语句和紧贴在其他
//!   字符后面的内容不算命令。
//!
//! 内联命令默认关闭，由配置项 `allowInlineShellInSkills` 控制，见
//! [`set_enabled`]。关闭时，带有内联命令的技能或命令不能被加载，并提示开启
//! 配置项：技能和命令可能来自不受信任的来源，开启即表示信任这些来源。
//!
//! 命令由命令执行模块提供的服务执行，本模块不启动进程。使用文件头 `shell`
//! 字段指定的 shell，没有指定时使用 bash。

use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{Context, ServiceVisibility};
use core_contracts::CancellationToken;
use shell_contracts::{
    ShellCallOrigin, ShellError, ShellExecutor, ShellExecutorService, ShellKind, ShellRequest,
};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// 控制内联命令的配置项。它是布尔值，默认 `false`。
pub const INLINE_SHELL_SETTING: &str = "allowInlineShellInSkills";

/// 一条内联命令最长的执行时间。
const COMMAND_TIMEOUT: Duration = Duration::from_secs(60);
/// 一条内联命令最多保留多少字节的输出。
const OUTPUT_LIMIT_BYTES: usize = 30_000;

static ENABLED: AtomicBool = AtomicBool::new(false);

/// 设置是否允许执行内联命令。技能插件读取配置项之后调用。
pub fn set_enabled(enabled: bool) {
    ENABLED.store(enabled, Ordering::Relaxed);
}

/// 是否允许执行内联命令。
pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// 正文中的一条内联命令。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InlineCommand {
    /// 命令本身，首尾的空白已经去掉。
    pub text: String,
    /// 这条命令是围栏代码块，而不是行内命令。
    pub is_block: bool,
    /// 命令在正文中的起始位置，按字节计算。
    start: usize,
    /// 命令在正文中的结束位置，按字节计算，不含结束位置。
    end: usize,
}

/// 找出正文中的全部内联命令，按出现的顺序排列。
pub fn find_commands(content: &str) -> Vec<InlineCommand> {
    let bytes = content.as_bytes();
    let mut commands = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index..].starts_with(b"```!") {
            match block_command(content, index) {
                Some((command, end)) => {
                    commands.push(InlineCommand {
                        text: command,
                        is_block: true,
                        start: index,
                        end,
                    });
                    index = end;
                }
                None => index += 3,
            }
        } else if bytes[index..].starts_with(b"!`")
            && (index == 0 || content[..index].ends_with(char::is_whitespace))
        {
            match content[index + 2..].find('`') {
                Some(offset) => {
                    let end = index + 2 + offset + 1;
                    let text = content[index + 2..end - 1].trim();
                    if !text.is_empty() {
                        commands.push(InlineCommand {
                            text: text.to_owned(),
                            is_block: false,
                            start: index,
                            end,
                        });
                    }
                    index = end;
                }
                None => index += 2,
            }
        } else {
            index += content[index..].chars().next().map_or(1, char::len_utf8);
        }
    }
    commands
}

/// 读取从 `start` 开始的围栏代码块，返回去掉首尾空白的命令和块的结束位置。
/// 块没有闭合时返回 `None`。
fn block_command(content: &str, start: usize) -> Option<(String, usize)> {
    let bytes = content.as_bytes();
    let mut cursor = start + 4;
    while matches!(bytes.get(cursor), Some(b' ' | b'\t' | b'\r')) {
        cursor += 1;
    }
    if bytes.get(cursor) == Some(&b'\n') {
        cursor += 1;
    }
    let close = cursor + content[cursor..].find("```")?;
    Some((content[cursor..close].trim().to_owned(), close + 3))
}

/// 内联命令不能执行时的错误。
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum InlineShellError {
    /// 配置项没有打开。
    #[error("inline shell commands are disabled; set `{INLINE_SHELL_SETTING}` to true to run them")]
    Disabled,
    /// 命令执行模块的服务不可用。
    #[error("the shell execution service is not available")]
    Unavailable,
    /// 命令执行失败：退出码不是 0，或者超时、被取消。
    #[error("the inline command `{command}` failed: {output}")]
    Failed {
        /// 执行的命令。
        command: String,
        /// 命令的输出或者失败的说明。
        output: String,
    },
}

/// 在运行时查找命令执行服务的方式。用 [`lookup_shell_service`] 从插件保存的
/// 上下文创建。
pub type ShellServiceLookup = Arc<dyn Fn() -> Option<Arc<ShellExecutorService>> + Send + Sync>;

/// 创建一个查找命令执行服务的方式。`context` 是插件在激活时保存的上下文。
pub fn lookup_shell_service(context: &Context) -> ShellServiceLookup {
    let context = context.clone();
    Arc::new(move || {
        context
            .reflect()
            .get::<ShellExecutorService>(ServiceVisibility::Published)
            .ok()
            .flatten()
    })
}

/// 执行正文中的内联命令。
#[derive(Clone)]
pub struct InlineShell {
    lookup: ShellServiceLookup,
}

impl InlineShell {
    /// 用给定的查找方式创建。
    pub fn new(lookup: ShellServiceLookup) -> Self {
        Self { lookup }
    }

    /// 执行 `content` 中的内联命令，返回替换后的正文。没有内联命令时原样返回。
    ///
    /// 命令按出现的顺序依次执行。`directory` 是命令的工作目录；`session_id`
    /// 用在执行的记录里。
    ///
    /// # Errors
    ///
    /// 配置项没有打开、服务不可用，或者任何一条命令执行失败时返回错误。
    pub async fn expand(
        &self,
        content: &str,
        shell: codeagent_extension_assets::Shell,
        directory: &Path,
        session_id: Option<&str>,
    ) -> Result<String, InlineShellError> {
        let commands = find_commands(content);
        if commands.is_empty() {
            return Ok(content.to_owned());
        }
        if !enabled() {
            return Err(InlineShellError::Disabled);
        }
        let Some(service) = (self.lookup)() else {
            return Err(InlineShellError::Unavailable);
        };
        let cwd = if directory.is_absolute() {
            directory.to_path_buf()
        } else {
            std::env::current_dir().unwrap_or_default()
        };
        let mut expanded = String::with_capacity(content.len());
        let mut copied = 0;
        for command in &commands {
            let request = ShellRequest {
                kind: match shell {
                    codeagent_extension_assets::Shell::Bash => ShellKind::Bash,
                    codeagent_extension_assets::Shell::PowerShell => ShellKind::PowerShell,
                },
                script: command.text.clone(),
                origin: ShellCallOrigin {
                    session_id: session_id.map(str::to_owned),
                    ..Default::default()
                },
                cwd: cwd.clone(),
                env: Default::default(),
                timeout: Some(COMMAND_TIMEOUT),
                output_limit_bytes: OUTPUT_LIMIT_BYTES,
                output_file: None,
                on_output: None,
                cancellation: CancellationToken::default(),
            };
            let output =
                service
                    .execute(request)
                    .await
                    .map_err(|error| InlineShellError::Failed {
                        command: command.text.clone(),
                        output: describe(&error),
                    })?;
            expanded.push_str(&content[copied..command.start]);
            expanded.push_str(&output_of(command, &output)?);
            copied = command.end;
        }
        expanded.push_str(&content[copied..]);
        Ok(expanded)
    }
}

/// 一次执行的输出，以及它是否成功。
fn output_of(
    command: &InlineCommand,
    outcome: &shell_contracts::ShellOutcome,
) -> Result<String, InlineShellError> {
    let stdout = outcome.stdout.trim();
    let stderr = outcome.stderr.trim();
    let mut parts = Vec::new();
    if !stdout.is_empty() {
        parts.push(stdout.to_owned());
    }
    if !stderr.is_empty() {
        parts.push(if command.is_block {
            format!("[stderr]\n{stderr}")
        } else {
            format!("[stderr: {stderr}]")
        });
    }
    let output = parts.join(if command.is_block { "\n" } else { " " });
    let failed = if outcome.timed_out {
        Some("the command timed out".to_owned())
    } else if outcome.cancelled {
        Some("the command was cancelled".to_owned())
    } else {
        outcome
            .exit_code
            .filter(|code| *code != 0)
            .map(|code| format!("exit code {code}"))
    };
    match failed {
        None => Ok(output),
        Some(reason) => Err(InlineShellError::Failed {
            command: command.text.clone(),
            output: if output.is_empty() {
                reason
            } else {
                format!("{reason}: {output}")
            },
        }),
    }
}

/// 把执行服务返回的错误写成一句话。
fn describe(error: &ShellError) -> String {
    match error {
        ShellError::Unavailable => "the requested shell is not available".to_owned(),
        other => other.to_string(),
    }
}
