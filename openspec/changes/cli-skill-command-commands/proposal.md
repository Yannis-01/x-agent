## Why

设计清单把 `skills list/show/delete` 和 `command list/show/delete` 列为扩展资产管理命令，要求 CLI 调内部 `SkillCatalogService` / `CommandCatalogService`。Core 已有这两个目录服务，但 CLI 没有注册对应命令。

## What Changes

- 新增 L2 插件 `cli_skill_commands`，注册 `skills list/show/delete`。
- 新增 L2 插件 `cli_command_commands`，注册 `command list/show/delete`（别名 `cmd`、`commands`）。
- 两个命令组各自定义宿主端口：宿主在执行时按需挂载 `SkillPlugin` / `CommandPlugin`，返回带退役句柄的租约。
- bootstrap 提供宿主实现，执行前 `lock_data_dir` 占数据目录锁。

## Capabilities

### Modified Capabilities

- `cli-framework`: 增加技能与命令管理命令。

## Impact

- 新 crate `crates/core/plugins/interfaces-and-services/cli-skill-commands`（`cli_skill_commands`）和 `cli-command-commands`（`cli_command_commands`）。
- `docs/cli-framework.md` 和 `cli-command-list` 的暂不适配表更新。
