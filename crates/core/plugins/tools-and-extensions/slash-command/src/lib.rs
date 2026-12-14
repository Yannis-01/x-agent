//! 斜杠命令注册表插件。
//!
//! 本插件发布注册表和分发 Service。命令由各个功能插件在 `apply` 中登记，
//! 调用方（HTTP 适配层、客户端 SDK）通过同一个 Service 分发。客户端是否把
//! 输入转发给这个 Service 由客户端自己决定，不属于本插件。
//!
//! 注册表自带一条内置命令 [`ReloadCommand`]（`/reload`）：它与宿主的
//! `POST /server/reload` 接口派发同一个事件，让用户在对话输入里直接触发重载。

mod http;
mod plugin;
mod registry;
mod reload;

pub use http::HTTP_ROUTES;
pub use plugin::SlashCommandPlugin;
pub use registry::SlashCommandRegistry;
pub use reload::{RELOAD_COMMAND_NAME, ReloadCommand, ReloadInvocation, parse_reload_arguments};

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory, TurnSubmissionPublisher};
