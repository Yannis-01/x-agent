//! 用长驻流式进程端口启动语言服务器。
//!
//! 与 MCP 的 stdio 启动器同理：工具与扩展域的插件不直接创建进程，这里只依赖
//! `subprocess-contracts` 的流式端口。命令解析沿用工具共用的规则，进程的创建与
//! 回收由子进程执行器提供。它与 MCP 的启动器是两个互不依赖的端口。

use language_service_contracts::{
    ServerLaunchError, ServerLaunchFuture, ServerLauncher, ServerProcess, ServerRequest,
    ServerStdioPipes,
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

/// 在流式进程端口上启动语言服务器。
pub struct StreamingServerLauncher {
    executor: Arc<SubprocessExecutorService>,
}

impl StreamingServerLauncher {
    /// `executor` 用来按工具共用的规则解析可执行文件，并提供流式进程端口。
    pub fn new(executor: Arc<SubprocessExecutorService>) -> Self {
        Self { executor }
    }
}

impl ServerLauncher for StreamingServerLauncher {
    fn launch(&self, request: &ServerRequest) -> ServerLaunchFuture<'_> {
        // 返回的将来只借用启动器本身，请求里的值先复制一份。
        let executor = Arc::clone(&self.executor);
        let name = request.definition.command.clone();
        let environment = environment_of(request);
        let args = request.definition.args.clone();
        let directory = request.directory.clone();
        Box::pin(async move {
            let program = resolve(&executor, &name, &environment).await?;
            let spec = StreamingProcessSpec {
                program,
                args: args.into_iter().map(OsString::from).collect(),
                cwd: directory,
                env: environment,
            };
            let process = executor.start(spec).await.map_err(launch_error)?;
            Ok(Box::new(StreamingServerProcess {
                process: Some(process),
            }) as Box<dyn ServerProcess>)
        })
    }
}

/// 解析服务器的启动命令：绝对路径原样使用，否则在 `PATH` 里查找。Windows 上，
/// 不带扩展名的命令先按系统查找可执行文件的顺序补全扩展名，最后才解析原名。
async fn resolve(
    executor: &SubprocessExecutorService,
    name: &str,
    environment: &SubprocessEnvironment,
) -> Result<PathBuf, ServerLaunchError> {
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
        Some(SubprocessError::ExecutableNotFound { .. }) | None => ServerLaunchError {
            message: "the language server command was not found".to_owned(),
        },
        Some(other) => ServerLaunchError {
            message: format!("the language server command cannot be resolved: {other}"),
        },
    })
}

/// 解析可执行文件时参考的环境。
fn environment_of(request: &ServerRequest) -> SubprocessEnvironment {
    request
        .definition
        .env
        .iter()
        .map(|(name, value)| (OsString::from(name), Some(OsString::from(value))))
        .collect()
}

/// 把流式进程端口的错误换成启动器的错误类别。系统错误里可能带有路径，只保留
/// 错误的种类。
fn launch_error(error: StreamingProcessError) -> ServerLaunchError {
    match error {
        StreamingProcessError::Spawn {
            kind,
            raw_os_error,
        } => ServerLaunchError {
            message: spawn_error(kind, raw_os_error),
        },
        StreamingProcessError::Unavailable => ServerLaunchError {
            message:
                "the language server process cannot be started (the subprocess runtime does not support streaming processes)"
                    .to_owned(),
        },
        other => ServerLaunchError {
            message: format!("the language server process cannot be started ({other})"),
        },
    }
}

fn spawn_error(kind: io::ErrorKind, raw_os_error: Option<i32>) -> String {
    // `ERROR_BAD_EXE_FORMAT`：选中的文件不是 Windows 能启动的程序。
    if raw_os_error == Some(193) {
        return "the language server command is not a program Windows can start".to_owned();
    }
    format!("the language server process cannot be started ({kind:?})")
}

/// 一台正在运行的服务器。
struct StreamingServerProcess {
    process: Option<Box<dyn StreamingProcess>>,
}

impl ServerProcess for StreamingServerProcess {
    fn take_pipes(&mut self) -> Option<ServerStdioPipes> {
        let pipes = self.process.as_mut()?.take_pipes()?;
        Some(ServerStdioPipes {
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
            // 关闭标准输入等于通知服务器没有更多请求；LSP 规定服务器此时应退出。
            drop(process.take_pipes());
            if tokio::time::timeout(EXIT_GRACE, process.wait())
                .await
                .is_err()
            {
                if process.terminate().await.is_err() {
                    agent_telemetry::event!(
                        Warn,
                        "a language server process could not be terminated",
                    );
                    tracing::warn!("a language server process could not be terminated");
                }
                if let Err(error) = process.wait().await {
                    agent_telemetry::event!(
                        Warn,
                        "the exit of a language server process cannot be confirmed",
                    );
                    tracing::warn!(error = ?error, "the exit of a language server process cannot be confirmed");
                }
            }
        })
    }
}
