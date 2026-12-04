//! 斜杠命令注册表插件。
//!
//! 本插件只是一个抽象层：它发布注册表和分发 Service，
//! 从不硬编码任何命令。功能插件在各自的 `apply` 中注册
//! 自己的命令；调用方（HTTP 适配层、客户端 SDK）通过同一个 Service 分发。
//! 客户端是否把输入转发给这个 Service 由客户端自己决定，不属于本插件。

mod plugin;
mod registry;

pub use plugin::SlashCommandPlugin;
pub use registry::SlashCommandRegistry;

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};
