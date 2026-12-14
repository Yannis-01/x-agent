## Why

设计清单把 `agents list/show/add/delete` 列为子代理管理命令，要求 CLI 调内部 `SubagentCatalogService`。Core 已有该服务，支持定义的查询、新建、修改和删除，但 CLI 没有注册这些命令。

## What Changes

- 新增 L2 插件 `cli_agent_commands`，注册 `agents list/show/add/delete`。
- 命令组定义 `AgentService` 宿主端口：宿主在执行时按需挂载 `SubagentManagementPlugin`，返回 `AgentLease`。
- bootstrap 提供宿主实现，按 `SubagentConfig::for_cwd` 装配，执行前 `lock_data_dir`。
- `agents add` 映射到服务的 `create`：Core 没有 agent 市场，命令用 `--description`、`--system-prompt` 等字段直接写定义文件。

## Capabilities

### Modified Capabilities

- `cli-framework`: 增加子代理管理命令。

## Impact

- 新 crate `crates/core/plugins/interfaces-and-services/cli-agent-commands`，逻辑 ID `cli_agent_commands`。
- `docs/cli-framework.md` 和 `cli-command-list` 的暂不适配表更新。
