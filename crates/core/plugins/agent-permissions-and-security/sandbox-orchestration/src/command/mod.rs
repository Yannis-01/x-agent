//! 把命令工具交来的启动内容变成沙箱可以运行的请求。
//!
//! 命令工具在创建进程之前，把它准备好的解释器、参数、工作目录、环境
//! 变量和超时交给业务插件。业务插件原样使用这些内容，不自己找解释器，
//! 所以同一条命令在沙箱里和在沙箱外由同一个解释器、以同样的方式运行。

use core_contracts::CancellationToken;
use sandbox_execution_contracts::{CommandTool, InvalidRunRequest, Restrictions, SandboxRunRequest};
use shell_contracts::{ShellKind, ShellSpawnOutput, ShellSpawnRequest};
use std::{collections::BTreeMap, ffi::OsString, path::PathBuf, time::Duration};

/// 一次命令中不随调用变化的部分，由启动装配传入。
#[derive(Clone, Debug, Default)]
pub struct CommandLimits {
    /// 后台命令输出的上限。前台命令的上限由命令工具随请求给出。
    pub background_output_limit_bytes: u64,
}

/// 命令工具准备好的启动内容。
#[derive(Clone, Debug)]
pub struct Launch {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub cwd: PathBuf,
    pub env: BTreeMap<OsString, Option<OsString>>,
    /// 前台命令的时限；后台命令没有。
    pub timeout: Option<Duration>,
    /// 输出保留在内存里（有上限），还是写进后台任务的输出文件。
    pub output: LaunchOutput,
}

/// 命令输出的去向。
#[derive(Clone, Debug)]
pub enum LaunchOutput {
    Capture { max_bytes: u64 },
    File { path: PathBuf },
}

impl Launch {
    /// 这条命令在后台运行：它的输出写进任务登记处的文件。
    pub fn is_background(&self) -> bool {
        matches!(self.output, LaunchOutput::File { .. })
    }
}

/// 取出命令工具交来的启动内容。
pub fn launch_of(request: &ShellSpawnRequest) -> Launch {
    let output = match &request.output {
        ShellSpawnOutput::Capture { max_bytes } => LaunchOutput::Capture {
            max_bytes: *max_bytes as u64,
        },
        ShellSpawnOutput::File { path } => LaunchOutput::File { path: path.clone() },
    };
    Launch {
        program: request.program.clone(),
        args: request.args.clone(),
        cwd: request.cwd.clone(),
        env: request.env.clone(),
        timeout: request.timeout,
        output,
    }
}

/// 命令工具收到的命令文本。
///
/// 事件只带解释器的参数，命令文本是其中的一个参数。这里按命令工具包装
/// 参数的固定方式把它取出来；包装方式与命令工具不一致时返回 `None`，
/// 这时命令仍然进沙箱，只是无法按命令文本匹配排除列表。
pub fn command_of(kind: ShellKind, args: &[OsString]) -> Option<String> {
    let words: Vec<&str> = args.iter().map(|arg| arg.to_str()).collect::<Option<_>>()?;
    match kind {
        // bash --noprofile --norc -c -- <命令> codeagent-shell
        ShellKind::Bash => {
            let [_, _, flag, separator, script, _] = words.as_slice() else {
                return None;
            };
            (*flag == "-c" && *separator == "--")
                .then(|| (*script).to_owned())
        }
        // pwsh -NoLogo -NoProfile -NonInteractive -Command <编码设置 + 命令>
        ShellKind::PowerShell => {
            let [_, _, _, flag, script] = words.as_slice() else {
                return None;
            };
            if *flag != "-Command" {
                return None;
            }
            Some(script.strip_prefix(POWERSHELL_PREAMBLE).unwrap_or(script).to_owned())
        }
    }
}

/// 命令工具放在 PowerShell 命令前面的两行编码设置。
const POWERSHELL_PREAMBLE: &str = "[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)\n$OutputEncoding = [Console]::OutputEncoding\n";

/// 把启动内容变成沙箱请求。`limits` 只在后台命令上用到，因为只有后台
/// 命令没有随请求带来输出上限。
pub fn prepare(
    launch: Launch,
    tool: CommandTool,
    restrictions: Restrictions,
    audit_log_directory: Option<PathBuf>,
    cancellation: CancellationToken,
    limits: &CommandLimits,
) -> Result<SandboxRunRequest, InvalidRunRequest> {
    let background = launch.is_background();
    let max_output_bytes = match &launch.output {
        LaunchOutput::Capture { max_bytes } => *max_bytes,
        LaunchOutput::File { .. } => limits.background_output_limit_bytes,
    };
    let mut argv = Vec::with_capacity(launch.args.len() + 1);
    argv.push(launch.program.into_os_string());
    argv.extend(launch.args);
    let request = SandboxRunRequest {
        argv,
        tool,
        cwd: launch.cwd,
        env: launch.env,
        stdin: None,
        timeout: launch.timeout,
        max_output_bytes,
        restrictions,
        cancellation,
        audit_log_directory,
        background,
    };
    request.validate()?;
    Ok(request)
}

#[cfg(test)]
#[path = "../../tests/unit/command.rs"]
mod tests;
