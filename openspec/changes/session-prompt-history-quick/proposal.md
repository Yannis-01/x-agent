## Why

`session.history` 目前只有契约没有实现：`core-openapi` 已声明 `GET /session/history`（`session.history`，scope `sessions:read`），`core-wire` 也已生成 `SessionHistoryQuery` 与 `SessionHistoryResponse200`，但 Core 里没有任何服务端实现，TUI 输入框的 Ctrl+R 反向检索拿不到项目级输入历史。按已定契约补上这一条能力，避免客户端各写一份本地历史。

## What Changes

- 在 `session-controller` crate 内新增 `prompt-history` Cordis 插件（独立代次，不发布 Service 槽）。
- 实现 `<config_home>/history.jsonl` 的项目级输入历史存储：追加写入、按 `directory` 过滤、当前会话优先、最新在前、按上限截断，损坏行跳过。
- 注册 `GET /api/v2/session/history`：query 与响应直接使用 `core-wire` 的 `SessionHistoryQuery` / `SessionHistoryResponse200`，字段名与 `core-openapi` 契约一致；缺 `directory`、`limit` 越界返回 400 + `session.invalid_request`，未经宿主鉴别的请求返回 401。
- 由 bootstrap 在挂载会话路由时一并挂载该插件，配置根沿用 `<data-dir>/.cac`，与现有 `history.jsonl` 布局一致。
- 暴露 `PromptHistory::record` 供进程内写入方后续接线；本次不订阅事件、不改 `prompt_async` 流程。
- 不改变 `prompt_async` / `abort` / `status` 的既有行为。

## Capabilities

### New Capabilities

- `session-prompt-history`: 项目级输入历史的存储与 HTTP 查询端点

### Modified Capabilities

（无）

## Impact

- 代码：`crates/core/plugins/session-controller/src/{prompt_history,api,plugin,prompt_history/,api/history.rs}`、`src/lib.rs`、`Cargo.toml`；`crates/core/bootstrap/src/service/runtime_plugins.rs`。
- 依赖：无新增运行时依赖；仅 dev-dependency 增加 `tempfile`。
- 接口：为已存在的 `session.history` 契约补上 v2 实现，不改契约、不改 OpenAPI 导出计数。
- 数据：新增 `<config_home>/history.jsonl` 读写路径，由本插件独占。
