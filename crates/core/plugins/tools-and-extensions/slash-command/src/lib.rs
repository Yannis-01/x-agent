//! 斜杠命令注册表插件。
//!
//! 本插件发布注册表和分发 Service。命令由各个功能插件在 `apply` 中登记，
//! 调用方（HTTP 适配层、客户端 SDK）通过同一个 Service 分发。客户端是否把
//! 输入转发给这个 Service 由客户端自己决定，不属于本插件。
//!
//! 注册表自带两条内置命令。[`ReloadCommand`]（`/reload`）与宿主的
//! `POST /server/reload` 接口派发同一个事件，让用户在对话输入里直接触发重载。
//! [`StatuslineCommand`]（`/statusline`）把用户的请求提交给模型，由
//! `statusline-setup` 子代理协助配置状态栏。

macro_rules! warn_command {
    ($kind:literal, $message:literal $(,)?) => {{
        agent_telemetry::event!(Warn, $message);
        tracing::warn!({ "error.type" = $kind }, $message);
    }};
}

mod http;
mod plugin;
mod registry;
mod reload;
mod statusline;

pub use http::HTTP_ROUTES;
pub use plugin::SlashCommandPlugin;
pub use registry::SlashCommandRegistry;
pub use reload::{RELOAD_COMMAND_NAME, ReloadCommand, ReloadInvocation, parse_reload_arguments};
pub use statusline::{STATUSLINE_COMMAND_NAME, STATUSLINE_SETUP_AGENT, StatuslineCommand};

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory, TurnSubmissionPublisher};
