## 1. 插件管理命令

- [x] 1.1 `cli-plugin-commands` 增加 `PluginManagementHost` 端口和 `PluginManagementLease` guard。
- [x] 1.2 注册 `plugin list/detail/install/uninstall/enable/disable`，解析 `--scope`、`--keep-data`、`--builtin`、`--enabled`、`--disabled`、`--search`。
- [x] 1.3 注册 `plugin marketplace list/add/remove/update`。
- [x] 1.4 命令通过端口取得 `PluginManagementService` 并调用对应方法，结果用 `CommandResult` 输出。

## 2. 宿主按需挂载

- [x] 2.1 bootstrap 提供 `PluginManagementHost` 实现，用 `BuiltinPluginHost` 按需挂载 `PluginManagementPlugin`，结束 时 `retire`。
- [x] 2.2 执行前 `lock_data_dir` 占锁，目录被占用时报告明确错误。

## 3. 测试与文档

- [x] 3.1 命令组测试：各子命令的参数校验、服务调用与输出、端口缺失错误。
- [x] 3.2 更新 `docs/cli-framework.md` 和 `cli-command-list` 暂不适配表。
