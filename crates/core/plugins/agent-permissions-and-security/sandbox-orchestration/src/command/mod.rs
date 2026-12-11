//! 准备要在沙箱里运行的命令：解释器、参数、环境变量和各项上限。
//!
//! 解释器的位置和脚本的包装方式来自共享契约，与命令工具使用同一份代码，
//! 所以同一条命令在沙箱里和在沙箱外由同一个解释器、以同样的方式运行。

use core_contracts::CancellationToken;
use sandbox_execution_contracts::{Restrictions, SandboxRunRequest};
use shell_contracts::{ShellKind, find_shell_interpreter, shell_arguments};
use std::{ffi::OsString, path::PathBuf, time::Duration};
use subprocess_contracts::SubprocessEnvironment;

/// 一次命令中不随调用变化的部分，由启动装配传入。
#[derive(Clone, Debug, Default)]
pub struct CommandLimits {
    /// 传给命令的环境变量，与命令工具使用的相同。
    pub env: SubprocessEnvironment,
    /// 命令输出的上限。
    pub output_limit_bytes: u64,
}

/// 命令无法准备的原因。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CommandError {
    #[error("the {0:?} interpreter is not installed")]
    InterpreterMissing(ShellKind),
    #[error("the command cannot run in a sandbox: {0}")]
    Invalid(String),
}

/// 把命令文本变成沙箱可以运行的请求。
pub fn prepare(
    kind: ShellKind,
    script: &str,
    cwd: PathBuf,
    timeout: Option<Duration>,
    limits: &CommandLimits,
    restrictions: Restrictions,
    audit_log_directory: Option<PathBuf>,
    cancellation: CancellationToken,
) -> Result<SandboxRunRequest, CommandError> {
    let interpreter = find_shell_interpreter(kind).ok_or(CommandError::InterpreterMissing(kind))?;
    let argv: Vec<OsString> = std::iter::once(interpreter.into_os_string())
        .chain(shell_arguments(kind, script))
        .collect();
    let env = limits.env.clone();
    let request = SandboxRunRequest {
        argv,
        cwd,
        env,
        stdin: None,
        timeout,
        max_output_bytes: limits.output_limit_bytes,
        restrictions,
        cancellation,
        audit_log_directory,
    };
    request
        .validate()
        .map_err(|error| CommandError::Invalid(error.to_string()))?;
    Ok(request)
}