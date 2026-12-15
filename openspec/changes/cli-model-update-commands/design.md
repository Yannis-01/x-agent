## Context

`models` 的数据来源是用户设置里的模型 provider（服务端 `GET /api/v1/model-providers` 读同一份文档）。`update` 由 `ReleaseQueryPlugin` 发布的 `UpdateFacadeService` 提供，需要 `ReleaseQueryConfig`；它只在构建配置了发布端点或公钥时可用。

## Decisions

- **`models` 按需挂载 `SettingsPlugin`。** 命令组定义 `ModelBackend` 端口；bootstrap 挂载 `SettingsPlugin` 后用 `ProviderManagement::list` 读取 provider 摘要，不装配完整的模型运行时。
- **`update` 按需挂载 `ReleaseQueryPlugin`。** 命令组定义 `UpdateBackend` 端口；bootstrap 用与 serve 相同的 `product_releases::query_config` 构造配置并挂载 facade，执行 `check_update` → `download_update` → `install_update`。没有配置更新源时报告 `not_configured`，退出码 0。
- **三个拼写共用一个执行分支。** 注册表要求 ID 唯一，所以 `update`、`--update`、`--upgrade` 分别是 `update`、`update.flag`、`update.upgrade`，validate/execute 把它们视为同一命令。
- **不占数据目录锁。** 两个命令只读用户设置或访问发布端点，不写数据目录。

## Validation

- `cargo test -p codeagent-plugin-cli-model-commands`
- `cargo test -p codeagent-plugin-cli-update-commands`
- `cargo test -p codeagent-core --test product_cli`
- `python -B scripts/check_ssot_layout.py`
- `python -B scripts/generate_core_plugin_catalog.py --check`
