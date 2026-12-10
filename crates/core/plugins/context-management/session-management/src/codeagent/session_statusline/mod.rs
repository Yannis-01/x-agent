//! `session-statusline` 插件：为状态栏命令组装会话的状态简报。
//!
//! 简报的每个字段都来自其他插件：模型取自模型选择器，权限模式取自权限插件，标题取自会话
//! 查询，上下文窗口取自计量服务。服务端取到的值优先，没有来源的字段保留请求体的值。
//! 状态栏命令尚未执行（缺 `statusLine` 配置项与执行前的信任判断），原因与解除条件见业务
//! 模块开头的那张表。
//!
//! 消费的服务：`SessionService`；`SessionPermissionModeQueryService`、`ContextTokenMeterService`
//! 与 `ToolCatalogService` 可选。

#[allow(clippy::module_inception, reason = "插件模块与所属子域同名")]
mod session_statusline;

pub use session_statusline::{MeterUsage, SessionStatusline, StatuslineError, StatuslineUsage};
