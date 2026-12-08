//! 随程序发布的内置插件。
//!
//! 内置插件目前只有 LSP 服务器插件。它们没有安装目录，也不能卸载；默认禁用，
//! 启用状态与其他插件一样记录在设置文件的 `enabledPlugins` 里，标识是
//! `名称@builtin`。把启用后的 LSP 服务器注册到运行时不属于本插件。

use plugin_management_contracts::{
    BUILTIN_MARKETPLACE, InstalledPlugin, PluginScope, PluginStatus, plugin_id,
};

/// 内置 LSP 插件的名称。
pub const BUILTIN_LSP_PLUGINS: &[&str] = &[
    "typescript-lsp",
    "pyright-lsp",
    "gopls-lsp",
    "rust-analyzer-lsp",
    "clangd-lsp",
    "jdtls-lsp",
    "kotlin-lsp",
    "ruby-lsp",
    "lua-lsp",
    "php-lsp",
    "swift-lsp",
    "csharp-lsp",
];

/// 内置插件没有可以确定的版本，接口又要求填写版本，因此统一记为 `0.0.0`。
pub const BUILTIN_VERSION: &str = "0.0.0";

/// 一个内置插件在列表里的情况。
pub fn builtin_plugin(name: &str, enabled: bool) -> InstalledPlugin {
    InstalledPlugin {
        id: plugin_id(name, BUILTIN_MARKETPLACE),
        name: name.to_owned(),
        marketplace: BUILTIN_MARKETPLACE.to_owned(),
        version: BUILTIN_VERSION.to_owned(),
        scope: PluginScope::Managed,
        enabled,
        is_builtin: true,
        install_path: Default::default(),
        installed_at: None,
        last_updated: None,
        project_path: None,
        mcp_servers: Vec::new(),
        errors: Vec::new(),
        status: if enabled {
            PluginStatus::Enabled
        } else {
            PluginStatus::Disabled
        },
    }
}

#[cfg(test)]
#[path = "../tests/unit/builtin/tests.rs"]
mod tests;
