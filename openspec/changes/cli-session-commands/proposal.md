## Why

设计清单把 `sessions list/delete` 和 `log <session-id>` 列为会话管理命令，要求 CLI 调内部 `SessionService` 并按会话打包日志。Core 已有会话服务，但 CLI 没有注册这些命令；`log` 需要日志归档后端，Core 没有对应实现，本批不注册。

## What Changes

- 新增 L2 插件 `cli_session_commands`，注册 `sessions list [--all]` 和 `sessions delete <id>`。
- 命令组定义 `SessionBackend` 端口（列出、删除）：宿主在执行时按需挂载转录、会话元数据和会话服务，返回 `SessionLease`。
- bootstrap 提供宿主实现：按服务端的方式装配 `Transcript` → `TranscriptJsonl` → `SessionMetaPlugin` → `SessionPlugin`，执行前 `lock_data_dir`。
- 不注册 `log`：设计要求按会话打包日志归档，Core 没有对应后端。

## Capabilities

### Modified Capabilities

- `cli-framework`: 增加会话管理命令。

## Impact

- 新 crate `crates/core/plugins/interfaces-and-services/cli-session-commands`，逻辑 ID `cli_session_commands`。
- `docs/cli-framework.md` 和 `cli-command-list` 的暂不适配表更新。
