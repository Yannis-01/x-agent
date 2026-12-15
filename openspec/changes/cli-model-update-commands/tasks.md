## 1. models 命令

- [x] 1.1 新增 `cli-model-commands` crate，定义 `ModelBackend` 端口和 `ModelLease` guard。
- [x] 1.2 注册 `models`，输出 provider、模型列表、默认模型和不可用原因。

## 2. update 命令

- [x] 2.1 新增 `cli-update-commands` crate，定义 `UpdateBackend` 端口和 `UpdateLease` guard。
- [x] 2.2 注册 `update` 及 `--update`、`--upgrade` 两个 flag 别名。

## 3. 宿主按需挂载

- [x] 3.1 bootstrap 提供 `ModelBackend` 实现，按需挂载 `SettingsPlugin` 并用 `ProviderManagement::list` 读取 provider。
- [x] 3.2 bootstrap 提供 `UpdateBackend` 实现，按需挂载 `ReleaseQueryPlugin`，通过 `UpdateFacadeService` 完成检查、下载和安装。

## 4. 测试与文档

- [x] 4.1 两个命令组的测试：命令注册、别名解析、服务调用与输出、端口缺失错误、租约退役。
- [x] 4.2 更新 `docs/cli-framework.md` 和 `cli-command-list` 暂不适配表。
