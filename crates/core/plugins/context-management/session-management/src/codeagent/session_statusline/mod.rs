//! `session-statusline` 插件：为状态栏命令组装会话的状态简报，并按配置执行命令。
//!
//! 简报的每个字段都来自其他插件：模型取自模型选择器，权限模式取自权限插件，标题取自会话
//! 查询，上下文窗口取自计量服务。服务端取到的值优先，没有来源的字段保留请求体的值。
//! 用户设置里配置了 `statusLine` 时，简报写进状态栏命令的标准输入，命令的标准输出作为
//! 端点的响应返回。执行状态栏命令之前判定会话工作目录是否受信任：未受信任时不执行命令，端点
//! 按「未执行」返回（信任判定取自 `workspace_management` 的 `WorkspaceService`，它缺席或查询
//! 失败时按未受信任处理）。
//!
//! 消费的服务：`SessionService`；`SessionPermissionModeQueryService`、`ContextTokenMeterService`
//! 与 `ToolCatalogService` 可选。`statusLine` 配置项由本插件注册：`ConfigSchemaRegistry` 在场时
//! 声明它，`SettingsProvider` 在场时读取它，`SubprocessExecutorService` 在场时执行命令，这三者
//! 都缺席或任一缺席时状态栏命令不执行。

mod command;
#[allow(clippy::module_inception, reason = "插件模块与所属子域同名")]
mod session_statusline;
mod settings;

pub use command::{
    CommandError, CommandOutput, CommandRequest, Shell, ShellInvocation, StatuslineRunner,
    SubprocessStatuslineRunner, response_for, shell_invocation,
};
pub use session_statusline::{MeterUsage, SessionStatusline, StatuslineError, StatuslineUsage};
pub use settings::{
    DISABLE_ALL_HOOKS_KEY, SETTINGS_OWNER, STATUS_LINE_KEY, SettingsStatusline, StatusLineConfig,
    StatuslineSettings, hooks_disabled, register_fields, registration, status_line_from_effective,
};
