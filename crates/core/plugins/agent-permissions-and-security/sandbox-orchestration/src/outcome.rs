//! 把执行插件报告的运行结果换算成命令工具认可的事件回答。
//!
//! 后台命令的输出由这里写进任务登记处的输出文件，因为任务登记处只读
//! 那个文件。

use crate::command::Launch;
use sandbox_execution_contracts::{SandboxRunOutcome, SandboxStartError};
use shell_contracts::{ShellError, ShellExecution, ShellOutcome, ShellSandboxReturn};
use std::path::Path;

/// 退出码：命令因为沙箱的决定而没有运行。
pub const REFUSED_EXIT_CODE: i32 = 126;

/// 沙箱决定不执行这条命令。这是命令的最终结果，不是传输错误。
pub fn refused(reason: String) -> ShellSandboxReturn {
    ShellSandboxReturn::Finished(ShellOutcome {
        exit_code: Some(REFUSED_EXIT_CODE),
        signal: None,
        stdout: String::new(),
        stderr: reason,
        truncated: false,
        timed_out: false,
        cancelled: false,
        execution: ShellExecution::Confined,
    })
}

/// 命令结束之后，把它的结果换算成事件的回答。
pub async fn settled(
    result: Result<SandboxRunOutcome, SandboxStartError>,
    launch: &Launch,
) -> ShellSandboxReturn {
    let outcome = match result {
        Ok(outcome) => outcome,
        // The sandbox took the call and could not run it. The command did not
        // start, so this is its result.
        Err(error) => return refused(format!("the sandbox did not start the command: {error}")),
    };
    let mut outcome = outcome;
    if let crate::command::LaunchOutput::File { path } = &launch.output {
        if let Err(error) = write_output(path, &outcome).await {
            return refused(format!("the sandbox output could not be recorded: {error}"));
        }
        // The task registry reads the file, not this outcome.
        outcome.stdout = Vec::new();
        outcome.stderr = Vec::new();
    }
    ShellSandboxReturn::Finished(shell_outcome(&outcome))
}

/// 沙箱结果对应的命令工具结果。
pub fn shell_outcome(outcome: &SandboxRunOutcome) -> ShellOutcome {
    ShellOutcome {
        exit_code: outcome.exit_code,
        signal: None,
        stdout: String::from_utf8_lossy(&outcome.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&outcome.stderr).into_owned(),
        truncated: outcome.truncated,
        timed_out: outcome.timed_out,
        cancelled: outcome.cancelled,
        execution: ShellExecution::Confined,
    }
}

/// 任务登记处只读输出文件，所以后台命令的输出必须写进去：先是标准输出，
/// 再是标准标准错误。
async fn write_output(path: &Path, outcome: &SandboxRunOutcome) -> Result<(), ShellError> {
    let mut file = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .await
        .map_err(|error| ShellError::Execution {
            detail: format!("writing the background output file: {error}"),
        })?;
    use tokio::io::AsyncWriteExt;
    file.write_all(&outcome.stdout).await.map_err(|error| ShellError::Execution {
        detail: format!("writing the background output file: {error}"),
    })?;
    file.write_all(&outcome.stderr).await.map_err(|error| ShellError::Execution {
        detail: format!("writing the background output file: {error}"),
    })?;
    Ok(())
}

#[cfg(test)]
#[path = "../tests/unit/outcome.rs"]
mod tests;
