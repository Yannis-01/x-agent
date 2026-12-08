//! 内置插件在列表里的情况。

use super::*;

#[test]
fn builtin_plugins_are_listed_as_disabled_unless_enabled() {
    let plugin = builtin_plugin("pyright-lsp", false);

    assert_eq!(plugin.id, "pyright-lsp@builtin");
    assert_eq!(plugin.name, "pyright-lsp");
    assert_eq!(plugin.marketplace, BUILTIN_MARKETPLACE);
    assert_eq!(plugin.scope, PluginScope::Managed);
    assert!(!plugin.enabled);
    assert!(plugin.is_builtin);
    assert_eq!(plugin.status, PluginStatus::Disabled);
    assert_eq!(plugin.version, BUILTIN_VERSION);
    assert_eq!(
        builtin_plugin("pyright-lsp", true).status,
        PluginStatus::Enabled
    );
}

#[test]
fn the_twelve_lsp_plugins_are_the_builtin_ones() {
    assert_eq!(BUILTIN_LSP_PLUGINS.len(), 12);
    assert_eq!(BUILTIN_LSP_PLUGINS[0], "typescript-lsp");
    assert_eq!(BUILTIN_LSP_PLUGINS[11], "csharp-lsp");
}
