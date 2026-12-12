//! 把执行插件的进程包装成命令工具认可的沙箱进程。
//!
//! 命令工具只认识两种进程：它自己启动的，和沙箱交回来的。这里是后者：
//! 等待和终止都交给执行插件，命令结束时把结果换算成命令工具的格式。
//! 后台命令的输出由这里写进任务登记处的输出文件。

use crate::state::InFlightPermit;
use sandbox_execution_contracts::{SandboxProcess, SandboxRunOutcome, SandboxStartError};
use shell_contracts::{
    SandboxProcess as ShellSandboxProcess, ShellError, ShellExecution, ShellFuture,
    ShellOutcome, ShellTerminateFuture,
};
use std::{path::{Path, PathBuf}, sync::Arc};

/// 沙箱里的一条命令，交给命令工具的进程。
pub struct SandboxedProcess {
    process: Arc<dyn SandboxProcess>,
    /// 后台命令的输出文件；前台命令没有，输出随等待结果返回。
    output_file: Option<PathBuf>,
    /// 前台命令在结束前占用一个处理名额。
    _in_flight: Option<InFlightPermit>,
}

impl SandboxedProcess {
    /// `output_file` 是后台命令要写入的文件；`None` 表示前台命令。
    pub fn new(
        process: Arc<dyn SandboxProcess>,
        output_file: Option<PathBuf>,
        in_flight: Option<InFlightPermit>,
    ) -> Self {
        Self {
            process,
            output_file,
            _in_flight: in_flight,
        }
    }

    async fn settle(&self, outcome: Result<SandboxRunOutcome, SandboxStartError>) -> Result<ShellOutcome, ShellError> {
        let outcome = outcome.map_err(shell_error)?;
        // 沙箱自己判定的超时按失败报告，由命令工具按它自己的时限处理超时。
        if outcome.timed_out {
            return Err(ShellError::Execution {
                detail: "the command exceeded its time limit inside the sandbox".into(),
            });
        }
        if let Some(path) = &self.output_file {
            write_output(path, &outcome).await?;
        }
        Ok(shell_outcome(&outcome))
    }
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
/// 再是标准错误。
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

fn shell_error(error: SandboxStartError) -> ShellError {
    match error {
        SandboxStartError::Rejected(detail) => ShellError::SandboxRejected { detail },
        error => ShellError::Execution {
            detail: error.to_string(),
        },
    }
}

impl ShellSandboxProcess for SandboxedProcess {
    fn wait(&self) -> ShellFuture<'_> {
        Box::pin(async move { self.settle(self.process.wait().await).await })
    }

    fn terminate(&self) -> ShellTerminateFuture<'_> {
        Box::pin(async move {
            self.settle(self.process.terminate().await).await.map(|_| ())
        })
    }
}