//! 用长驻流式进程端口启动 MCP 的 stdio 服务器。
//!
//! 工具与扩展域的插件不直接创建进程；这里只依赖 `subprocess-contracts` 的流式
//! 端口和子进程执行器。命令解析沿用工具共用的规则，进程的创建与回收由
//! `local-subprocess-executor` 提供。

use mcp_contracts::{
    McpStdioCommand, McpStdioLaunchError, McpStdioLaunchFuture, McpStdioLauncher, McpStdioPipes,
    McpStdioProcess,
};
use std::{
    ffi::{OsStr, OsString},
    future::Future,
    io,
    path::PathBuf,
    pin::Pin,
    sync::Arc,
    time::Duration,
};
use subprocess_contracts::{
    StreamingProcess, StreamingProcessError, StreamingProcessLauncher, StreamingProcessSpec,
    SubprocessEnvironment, SubprocessError, SubprocessExecutor, SubprocessExecutorService,
};

/// 关闭标准输入之后，等待服务器自行退出的时间。
const EXIT_GRACE: Duration = Duration::from_secs(3);

/// Windows 为不带扩展名的命令补全扩展名时使用的顺序。
#[cfg(windows)]
const WINDOWS_EXTENSIONS: [&str; 4] = ["com", "exe", "bat", "cmd"];

/// 在流式进程端口上启动 stdio 服务器。
pub struct StreamingStdioLauncher {
    executor: Arc<SubprocessExecutorService>,
}

impl StreamingStdioLauncher {
    /// `executor` 用来按工具共用的规则解析可执行文件，并提供流式进程端口。
    pub fn new(executor: Arc<SubprocessExecutorService>) -> Self {
        Self { executor }
    }
}

impl McpStdioLauncher for StreamingStdioLauncher {
    fn launch(&self, command: &McpStdioCommand) -> McpStdioLaunchFuture<'_> {
        // 返回的将来只借用启动器本身，请求里的值先复制一份。
        let executor = Arc::clone(&self.executor);
        let name = command.command.clone();
        let environment = environment_of(command);
        let args = command.args.clone();
        let directory = command.directory.clone();
        Box::pin(async move {
            let program = resolve(&executor, &name, &environment).await?;
            let spec = StreamingProcessSpec {
                program,
                args: args.into_iter().map(OsString::from).collect(),
                cwd: directory,
                env: environment,
            };
            let process = executor.start(spec).await.map_err(launch_error)?;
            Ok(Box::new(StreamingStdioProcess {
                process: Some(process),
            }) as Box<dyn McpStdioProcess>)
        })
    }
}

/// 解析服务器的启动命令。解析本身交给子进程执行器，与其他工具使用同一条规则：
/// 绝对路径原样使用，否则在 `PATH` 里查找。
///
/// Windows 上，不带扩展名的命令先按系统查找可执行文件的顺序补全扩展名再去解析，
/// 最后才解析原名。`npx` 这类命令的安装目录里同时有一个给类 Unix 系统用的同名
/// 脚本，先解析原名会选中它，而 Windows 无法把它当作程序启动。
async fn resolve(
    executor: &SubprocessExecutorService,
    name: &str,
    environment: &SubprocessEnvironment,
) -> Result<PathBuf, McpStdioLaunchError> {
    let mut candidates = Vec::new();
    #[cfg(windows)]
    if std::path::Path::new(name).extension().is_none() {
        candidates.extend(
            WINDOWS_EXTENSIONS
                .iter()
                .map(|extension| format!("{name}.{extension}")),
        );
    }
    candidates.push(name.to_owned());

    let mut failure = None;
    for candidate in &candidates {
        match executor
            .resolve_executable(OsStr::new(candidate), environment)
            .await
        {
            Ok(path) => return Ok(path),
            Err(error) => failure = Some(error),
        }
    }
    Err(match failure {
        Some(SubprocessError::ExecutableNotFound { .. }) | None => McpStdioLaunchError {
            message: "the server command was not found".to_owned(),
        },
        Some(other) => McpStdioLaunchError {
            message: format!("the server command cannot be resolved: {other}"),
        },
    })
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

/// 把流式进程端口的错误换成启动器的错误类别。
fn launch_error(error: StreamingProcessError) -> McpStdioLaunchError {
    match error {
        StreamingProcessError::Spawn {
            kind,
            raw_os_error,
        } => McpStdioLaunchError {
            message: spawn_error(kind, raw_os_error),
        },
        StreamingProcessError::Unavailable => McpStdioLaunchError {
            message:
                "the server process cannot be started (the subprocess runtime does not support streaming processes)"
                    .to_owned(),
        },
        other => McpStdioLaunchError {
            message: format!("the server process cannot be started ({other})"),
        },
    }
}

/// 进程无法启动的原因。系统错误里可能带有路径，只保留错误的种类。
fn spawn_error(kind: io::ErrorKind, raw_os_error: Option<i32>) -> String {
    // `ERROR_BAD_EXE_FORMAT`：选中的文件不是 Windows 能启动的程序。
    if raw_os_error == Some(193) {
        return "the server command is not a program Windows can start".to_owned();
    }
    format!("the server process cannot be started ({kind:?})")
}

/// 一台正在运行的服务器。
struct StreamingStdioProcess {
    process: Option<Box<dyn StreamingProcess>>,
}

impl McpStdioProcess for StreamingStdioProcess {
    fn take_pipes(&mut self) -> Option<McpStdioPipes> {
        let pipes = self.process.as_mut()?.take_pipes()?;
        Some(McpStdioPipes {
            stdin: pipes.stdin,
            stdout: pipes.stdout,
            stderr: pipes.stderr,
        })
    }

    fn shutdown(&mut self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        let Some(mut process) = self.process.take() else {
            return Box::pin(async {});
        };
        Box::pin(async move {
            // MCP 规定客户端关闭标准输入后服务器自行退出。连接没有取走管道时，
            // 这里先释放管道，等于关闭标准输入。
            drop(process.take_pipes());
            if tokio::time::timeout(EXIT_GRACE, process.wait())
                .await
                .is_err()
            {
                if process.terminate().await.is_err() {
                    agent_telemetry::event!(Warn, "an MCP server process could not be terminated");
                    tracing::warn!("an MCP server process could not be terminated");
                }
                if let Err(error) = process.wait().await {
                    agent_telemetry::event!(
                        Warn,
                        "the exit of an MCP server process cannot be confirmed",
                    );
                    tracing::warn!(error = ?error, "the exit of an MCP server process cannot be confirmed");
                }
            }
        })
    }
}
