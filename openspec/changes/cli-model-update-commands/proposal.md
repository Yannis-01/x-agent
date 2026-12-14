## Why

设计清单把 `models`（列出模型）和 `update`（版本升级，别名 `--update` / `--upgrade`）列为系统命令，要求 CLI 调内部模型目录和 `UpdateFacadeService`。Core 已有这两项服务，但 CLI 没有注册对应命令。

## What Changes

- 新增 L2 插件 `cli_model_commands`，注册 `models`。
- 新增 L2 插件 `cli_update_commands`，注册 `update` 以及 `--update`、`--upgrade` 两个 flag 别名。
- 两个命令组各自定义宿主端口：`models` 按需挂载 `SettingsPlugin` 并读取已配置的 provider；`update` 按需挂载 `ReleaseQueryPlugin`，通过 `UpdateFacadeService` 完成检查、下载和安装。

## Capabilities

### Modified Capabilities

- `cli-framework`: 增加模型列表与版本升级命令。

## Impact

- 新 crate `crates/core/plugins/interfaces-and-services/cli-model-commands`（`cli_model_commands`）和 `cli-update-commands`（`cli_update_commands`）。
- `docs/cli-framework.md` 和 `cli-command-list` 的暂不适配表更新。
