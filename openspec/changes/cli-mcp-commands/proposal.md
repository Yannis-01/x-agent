## Why

设计清单把 `mcp list/get/add/remove/add-json/refresh` 列为 MCP 管理命令，要求 CLI 调内部 `McpService`。Core 已有 `McpService`（`codeagent.mcp`），支持服务器查询、按配置添加、移除、连接和工具刷新，但 CLI 没有注册这些命令；`mcp add` 设计为从 AI Marketplace 添加，Core 未对接 AI Market，本批不注册。

## What Changes

- 新增 L2 插件 `cli_mcp_commands`，注册 `mcp list/get/remove/add-json/refresh`。
- 命令组定义 `McpService` 宿主端口：宿主在执行时按需挂载工具运行时、子进程执行器和 MCP 客户端，返回 `McpLease`。
- bootstrap 提供宿主实现：按 `platform_login::register` 的方式用 `BuiltinPluginHost` 按需挂载，执行前用 `lock_data_dir` 占数据目录锁。
- 不注册 `mcp add`、`mcp serve` 和 `mcp reset-project-choices`：`mcp add` 设计为从 AI Marketplace 添加而 Core 未对接 AI Market，`mcp serve` 没有后端，`mcp reset-project-choices` 不在本批范围。

## Capabilities

### Modified Capabilities

- `cli-framework`: 增加 MCP 管理命令，依赖宿主按需挂载业务插件。

## Impact

- 新 crate `crates/core/plugins/interfaces-and-services/cli-mcp-commands`，逻辑 ID `cli_mcp_commands`。
- `crates/core/bootstrap/src/cli/command_host.rs` 增加宿主实现并挂载。
- `docs/cli-framework.md` 和 `openspec/changes/cli-command-list/design.md` 的暂不适配表更新。
