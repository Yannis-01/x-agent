//! 启动语言服务器进程的端口。
//!
//! 工具与扩展域的插件不直接创建进程：进程的创建由装配层提供，宿主只拿到服务器
//! 的标准输入输出。这里的类型不涉及任何具体的进程接口。

use std::future::Future;
use std::pin::Pin;

use crate::definition::ServerRequest;

/// 服务器的标准输出，宿主从这里读取响应。
pub type ServerStdioReader = Pin<Box<dyn tokio::io::AsyncRead + Send>>;
/// 服务器的标准输入，宿主向这里写入请求。
pub type ServerStdioWriter = Pin<Box<dyn tokio::io::AsyncWrite + Send>>;

/// 一台已经启动的服务器持有的管道。
pub struct ServerStdioPipes {
    pub stdin: ServerStdioWriter,
    pub stdout: ServerStdioReader,
    /// 服务器的标准错误；装配层没有保留时为空。
    pub stderr: Option<ServerStdioReader>,
}

/// 服务器无法启动。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ServerLaunchError {
    /// 发生了什么。不包含本机路径。
    pub message: String,
}

impl std::fmt::Display for ServerLaunchError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

/// 一台正在运行的服务器。管道只能取出一次；进程的回收由实现负责。
pub trait ServerProcess: Send + 'static {
    /// 取出服务器的管道。已经取过后返回空。
    fn take_pipes(&mut self) -> Option<ServerStdioPipes>;
    /// 结束这台服务器。可以重复调用，之后的调用立即返回。
    fn shutdown(&mut self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>>;
}

/// 一次启动的将来。
pub type ServerLaunchFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Box<dyn ServerProcess>, ServerLaunchError>> + Send + 'a>>;

/// 启动语言服务器。由装配层提供实现，宿主经启动参数取得。
pub trait ServerLauncher: Send + Sync + 'static {
    /// 启动一台服务器。命令无法解析或者进程无法创建时返回原因。
    fn launch(&self, request: &ServerRequest) -> ServerLaunchFuture<'_>;
}
