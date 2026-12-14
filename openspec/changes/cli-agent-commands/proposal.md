## Why

设计清单把 `agents list/show/add/delete` 列为子代理管理命令，要求 CLI 调内部 `SubagentCatalogService`。Core 已有该服务，支持定义的查询和删除；`agents add` 设计为从 AI Marketplace 添加，Core 未对接 AI Market，本批不注册。

## What Changes

- 新增 L2 插件 `cli_agent_commands`，注册 `agents list/show/delete`。
- 命令组定义 `AgentService` 宿主端口：宿主在执行时按需挂载 `SubagentManagementPlugin`，返回 `AgentLease`。
- bootstrap 提供宿主实现，按 `SubagentConfig::for_cwd` 装配，执行前 `lock_data_dir`。
- 不注册 `agents add`：设计为从 AI Marketplace 添加，Core 未对接 AI Market。

## Capabilities

### Modified Capabilities

- `cli-framework`: 增加子代理管理命令。

## Impact

- 新 crate `crates/core/plugins/interfaces-and-services/cli-agent-commands`，逻辑 ID `cli_agent_commands`。
- `docs/cli-framework.md` 和 `cli-command-list` 的暂不适配表更新。
