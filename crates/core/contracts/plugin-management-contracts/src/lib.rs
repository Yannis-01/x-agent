//! plugin-management 插件的契约：目录型 Agent 插件的领域类型、管理端口和
//! Service 槽。
//!
//! 这里的插件指以 `.cac-plugin/plugin.json` 为核心的组件目录：从市场安装到用户、
//! 项目或项目本地的范围，可以启用和禁用，并向技能、命令、子代理等目录提供
//! 组件。它与签名的 Worker/Wasm 包（`extension_management`）、Cordis 自身的插件
//! 是三类不同的对象，互不替代。
//!
//! 契约只回答“有哪些插件和市场、怎样安装、卸载和启停”。清单的解析规则、安装
//! 记录与市场注册表的读写、缓存目录的维护和组件目录的接入由 plugin-management
//! 插件提供，这些文件的格式不经过这里。

pub mod plugin_extensions;
pub mod plugins;
pub mod plugins_services;

pub use plugin_extensions::*;
pub use plugins::*;
pub use plugins_services::*;
