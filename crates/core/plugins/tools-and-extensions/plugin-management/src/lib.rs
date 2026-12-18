//! 目录型 Agent 插件的管理插件。
//!
//! 这里的插件指以 `.cac-plugin/plugin.json` 为核心的组件目录。本插件负责：
//!
//! * 解析插件和市场的清单；
//! * 维护安装记录（`installed_plugins.json`）和市场注册表
//!   （`known_marketplaces.json`）；
//! * 把插件从本地来源的市场安装到用户、项目或者项目本地的范围，并支持
//!   卸载、启用和禁用；
//! * 把已启用的插件携带的技能、命令和子代理提供给各自的目录，把它携带的
//!   MCP 服务器登记到 MCP 客户端。
//!
//! 它发布 `codeagent.plugin.management`。签名的 Worker/Wasm 包由
//! `extension_management` 管理，Cordis 自身的插件由 `plugin_framework` 装配，
//! 两者都不在本插件内。远程来源的市场、插件携带的钩子和 LSP 服务器都不在
//! 本次交付里。
//!
//! 启用状态保存在设置文件里，经过配置插件读写。配置插件没有挂载时，已安装
//! 的插件全部按启用处理。

mod builtin;
mod catalog;
mod config;
mod hooks;
mod http;
mod install;
mod manifest;
mod marketplace;
mod mcp;
mod plugin;
mod policy;
mod providers;
mod reload;
mod settings;
mod store;

pub use catalog::{PluginCatalog, PluginReloaded, SharedPluginCatalog};
pub use config::{CACHE_DIR_ENV, PluginConfig};
pub use http::HTTP_ROUTES;
pub use mcp::{McpDeclarations, PluginDirectories};
pub use plugin::PluginManagementPlugin;
pub use providers::{ComponentCatalogs, ExtensionHandle, PluginInstance};
pub use settings::{EnabledLayers, EnabledValue, SettingsAccess};

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};

mod env_access;
