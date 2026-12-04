## Why

CLI 只适配其他模块已经发布的服务接口。此前加入的 permission 命令组不在支持的非交互命令清单里，需要移除；清单里的 plugin validate 已有插件管理服务可用，需要补上适配。

## What Changes

- 移除 cli_permission_commands 插件及其在 bootstrap 中的挂载、目录登记、测试和文档。
- 新增 L2 插件 cli_plugin_commands，注册 plugin validate，命令组别名为 plugins。
- bootstrap 在 CLI 运行时挂载插件管理插件并提供校验的数据端口，校验本身由 PluginManagerService 完成。

## Capabilities

### Modified Capabilities

- cli-framework: 命令与支持的非交互命令清单保持一致。

## Impact

- 不再提供 permission modes、permission rules、permission add-rule、permission delete-rule。
- 新 crate crates/core/plugins/interfaces-and-services/cli-plugin-commands，逻辑 ID cli_plugin_commands。
