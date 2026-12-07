//! 启动 MCP 的 stdio 服务器。
//!
//! 工具与扩展域的插件不直接创建进程（见 `scripts/check_plugin_boundaries.py`），而
//! 子进程执行器只支持一次性的批处理：喂完输入、等待结束、收取输出。MCP 的 stdio
//! 服务器要在整个连接期间保持双向管道，无法经它启动。所以由装配层实现
//! `McpStdioLauncher`，经插件配置交给 MCP 插件；可执行文件仍由子进程执行器解析，
//! 与其他工具使用同一条规则。
//!
//! 子进程运行时提供流式接口后，把这里的实现换成它即可，插件不需要改动。

use mcp_contracts::{
    McpStdioCommand, McpStdioLaunchError, McpStdioLaunchFuture, McpStdioLauncher, McpStdioPipes,
    McpStdioProcess,
};
use std::ffi::{OsStr, OsString};
use std::future::Future;
use std::io;

use std::pin::Pin;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use subprocess_contracts::{
    SubprocessEnvironment, SubprocessError, SubprocessExecutor, SubprocessExecutorService,
};
use tokio::io::AsyncRead;
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};

/// 关闭标准输入之后，等待服务器自行退出的时间。
const EXIT_GRACE: Duration = Duration::from_secs(3);

/// 在本机启动 stdio 服务器。
pub(crate) struct LocalStdioLauncher {
    executor: Arc<SubprocessExecutorService>,
}

impl LocalStdioLauncher {
    /// `executor` 用来按工具共用的规则解析可执行文件。
    pub(crate) fn new(executor: Arc<SubprocessExecutorService>) -> Self {
        Self { executor }
    }
}

impl McpStdioLauncher for LocalStdioLauncher {
    fn launch(&self, command: &McpStdioCommand) -> McpStdioLaunchFuture<'_> {
        // 返回的将来只借用启动器本身，请求里的值先复制一份。
        let name = command.command.clone();
        let environment = environment_of(command);
        let args = command.args.clone();
        let env = command.env.clone();
        let directory = command.directory.clone();
        Box::pin(async move {
            let program = self
                .executor
                .resolve_executable(OsStr::new(&name), &environment)
                .await
                .map_err(|error| match error {
                    SubprocessError::ExecutableNotFound { .. } => McpStdioLaunchError {
                        message: "the server command was not found".to_owned(),
                    },
                    other => McpStdioLaunchError {
                        message: format!("the server command cannot be resolved: {other}"),
                    },
                })?;
            let mut process = Command::new(&program);
            process
                .args(&args)
                .envs(&env)
                .current_dir(&directory)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                // 插件退役或者登记表被丢弃时，没有机会调用 `shutdown`；由运行时结束进程。
                .kill_on_drop(true);
            #[cfg(windows)]
            {
                // 服务器在后台运行，不为它弹出控制台窗口。
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                process.creation_flags(CREATE_NO_WINDOW);
            }
            let child = process.spawn().map_err(|error| McpStdioLaunchError {
                message: io_error("the server process cannot be started", &error),
            })?;
            Ok(Box::new(LocalStdioProcess { child: Some(child) }) as Box<dyn McpStdioProcess>)
        })
    }
}

/// 解析可执行文件时参考的环境。解析按工具共用的规则进行：绝对路径原样使用，
/// 否则在 `PATH` 里查找，Windows 上同时考虑 `PATHEXT` 列出的扩展名。
fn environment_of(command: &McpStdioCommand) -> SubprocessEnvironment {
    command
        .env
        .iter()
        .map(|(name, value)| (OsString::from(name), Some(OsString::from(value))))
        .collect()
}
/// 命令不存在、无法执行或者进程无法启动时的原因。系统错误里可能带有路径，
/// 只保留错误的种类。
fn io_error(what: &str, error: &io::Error) -> String {
    format!("{what} ({:?})", error.kind())
}

/// 一台正在运行的服务器。
struct LocalStdioProcess {
    child: Option<Child>,
}

impl McpStdioProcess for LocalStdioProcess {
    fn take_pipes(&mut self) -> Option<McpStdioPipes> {
        let child = self.child.as_mut()?;
        let stdin: ChildStdin = child.stdin.take()?;
        let stdout: ChildStdout = child.stdout.take()?;
        let stderr: Option<ChildStderr> = child.stderr.take();
        Some(McpStdioPipes {
            stdin: Box::pin(stdin),
            stdout: Box::pin(stdout),
            stderr: stderr.map(|stderr| Box::pin(stderr) as Pin<Box<dyn AsyncRead + Send>>),
        })
    }

    fn shutdown(&mut self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        let Some(mut child) = self.child.take() else {
            return Box::pin(async {});
        };
        Box::pin(async move {
            // MCP 规定客户端关闭标准输入后服务器自行退出。
            drop(child.stdin.take());
            if tokio::time::timeout(EXIT_GRACE, child.wait())
                .await
                .is_err()
            {
                if child.kill().await.is_err() {
                    tracing::warn!("an MCP server process could not be terminated");
                }
                if let Err(error) = child.wait().await {
                    tracing::warn!(kind = ?error.kind(), "the exit of an MCP server process cannot be confirmed");
                }
            }
        })
    }
}
