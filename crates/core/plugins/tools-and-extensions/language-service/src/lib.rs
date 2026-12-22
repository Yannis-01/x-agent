//! 语言服务宿主。
//!
//! 本插件按会话工作目录管理语言服务器进程，向 `LSP` 工具发布 `LanguageService`，
//! 订阅工具结果里的文件变更并同步给已打开该文件的服务器，上报 `lsp.updated`。
//! 它不注册任何模型工具；进程的创建经启动端口交给装配层。

macro_rules! lsp_log {
    (@level Warn) => { tracing::Level::WARN };
    (@level Debug) => { tracing::Level::DEBUG };
    (@level Error) => { tracing::Level::ERROR };
    (Info $(, $kind:literal)? => $message:literal) => {{
        agent_telemetry::event!(Info, $message);
        tracing::info!(target: crate::LOG_TARGET, $({ "error.type" = $kind },)? $message);
    }};
    ($level:ident $(, $kind:literal)? => $message:literal) => {{
        agent_telemetry::event!($level, $message);
        tracing::event!(lsp_log!(@level $level), $({ "error.type" = $kind },)? $message);
    }};
}

mod client;
mod descriptor;
mod host;
mod plugin;
mod server;
mod stdio_launcher;

/// 宿主诊断写入标准错误时使用的日志目标；装配层按它放行本机诊断。
pub const LOG_TARGET: &str = "codeagent_language_service";

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory, LanguageServicePlugin};
pub use stdio_launcher::StreamingServerLauncher;

use std::{path::Path, sync::Arc};

/// 插件的启动参数。
#[derive(Clone)]
pub struct LanguageServiceConfig {
    /// 服务的起始目录：插件启用状态按这个目录读取，服务器进程也在这里启动。
    pub directory: Arc<Path>,
    /// 启动服务器进程的端口。工具与扩展域的插件不直接创建进程；启动器由宿主
    /// 装配，实现基于 `subprocess-contracts`的流式进程端口。
    pub launcher: Arc<dyn language_service_contracts::ServerLauncher>,
}
