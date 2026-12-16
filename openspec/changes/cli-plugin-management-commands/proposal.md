## Why

设计清单把 `plugin list/detail/install/uninstall/enable/disable` 和 `plugin marketplace list/add/remove/update` 列为插件管理命令，要求 CLI 调内部 `PluginService`。Core 已有 `PluginManagementService`（`codeagent.plugin.management`），支持安装记录、市场登记、启停和缓存维护，但 CLI 只注册了 `plugin validate`。

## What Changes

- `cli-plugin-commands` 扩展 `plugin` 命令组：`list`、`detail <id>`、`install <id> [--scope]`、`uninstall <id> [--scope] [--keep-data]`、`enable <id>`、`disable <id>`，以及 `marketplace list/add <source>/remove <name>/update [name]`。
- 命令组定义 `PluginManagementHost` 端口：宿主在执行时按需挂载 `PluginManagementPlugin`，返回 `PluginManagementService` 和一个在命令结束时清理挂载的 guard。
- bootstrap 提供宿主实现：按 `platform_login::register` 的方式用 `BuiltinPluginHost` 按需挂载，执行前用 `lock_data_dir` 占数据目录锁，目录被占用时报告明确错误。
- 不注册 `plugin update` 和 `plugin add`：Core 没有对应后端。

## Capabilities

### Modified Capabilities

- `cli-framework`: 增加插件管理与 marketplace 命令，依赖宿主按需挂载业务插件。

## Impact

- 修改 `crates/core/plugins/interfaces-and-services/cli-plugin-commands`。
- `crates/core/bootstrap/src/cli/command_host.rs` 增加宿主实现并挂载。
- `docs/cli-framework.md` 和 `openspec/changes/cli-command-list/design.md` 的暂不适配表更新。
