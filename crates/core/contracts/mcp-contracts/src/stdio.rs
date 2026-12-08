//! 启动 stdio 服务器的端口。
//!
//! 工具与扩展域的插件不直接创建进程：进程的创建由宿主在装配时提供，插件只拿到
//! 服务器的标准输入输出。这里的类型不涉及任何具体的进程接口。

use std::collections::BTreeMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use tokio::io::{AsyncRead, AsyncWrite};

/// 服务器的标准输出，客户端从这里读取响应。
pub type McpStdioReader = Pin<Box<dyn AsyncRead + Send>>;
/// 服务器的标准输入，客户端向这里写入请求。
pub type McpStdioWriter = Pin<Box<dyn AsyncWrite + Send>>;

/// 启动一台 stdio 服务器所需的参数。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct McpStdioCommand {
    /// 启动命令。
    pub command: String,
    /// 命令行参数。
    pub args: Vec<String>,
    /// 环境变量，在宿主提供的环境之上追加。
    pub env: BTreeMap<String, String>,
    /// 子进程的工作目录。
    pub directory: PathBuf,
}

/// 一台已经启动的服务器持有的管道。
pub struct McpStdioPipes {
    /// 服务器的标准输入。
    pub stdin: McpStdioWriter,
    /// 服务器的标准输出。
    pub stdout: McpStdioReader,
    /// 服务器的标准错误；宿主没有保留时为空。
    pub stderr: Option<McpStdioReader>,
}

impl std::fmt::Debug for McpStdioPipes {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("McpStdioPipes")
            .field("stderr", &self.stderr.is_some())
            .finish_non_exhaustive()
    }
}

/// 服务器无法启动。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct McpStdioLaunchError {
    /// 发生了什么。
    pub message: String,
}

impl std::fmt::Display for McpStdioLaunchError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

/// 一台正在运行的服务器。管道只能取出一次；服务器的生命周期由实现负责回收。
pub trait McpStdioProcess: Send + 'static {
    /// 取出服务器的管道。已经取过后返回空。
    fn take_pipes(&mut self) -> Option<McpStdioPipes>;
    /// 关闭服务器的标准输入并等待它自行退出；超过宽限期仍未退出时结束它。
    /// 可以重复调用，之后的调用立即返回。
    fn shutdown(&mut self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>>;
}

/// 启动一台服务器的将来。
pub type McpStdioLaunchFuture<'a> = Pin<
    Box<dyn Future<Output = Result<Box<dyn McpStdioProcess>, McpStdioLaunchError>> + Send + 'a>,
>;

/// 启动 stdio 服务器。由宿主提供实现，插件经启动参数取得。
pub trait McpStdioLauncher: Send + Sync + 'static {
    /// 启动一台服务器。命令无法解析或者进程无法创建时返回原因。
    fn launch(&self, command: &McpStdioCommand) -> McpStdioLaunchFuture<'_>;
}
