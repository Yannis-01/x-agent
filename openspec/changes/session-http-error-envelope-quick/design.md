# 会话 HTTP 错误信封统一设计

## Context

仓库里存在两套错误响应：

- `agent_plugin_http::ApiError` 输出的 SDK 共用信封
  `{ "error": { "code", "error_code", "message", "details" } }`；
- `core_wire::ErrorResponse` 输出的 Problem Details 顶层对象。Rust SDK 的 `ErrorEnvelope`
  要求 `error.code` / `error.message`，无法解析后者。

本次只整改归我们负责、且此前审计发现使用错误格式的会话业务端点：

- `session-controller` 的 `session.children`；
- `context-management` 的 `session.summarize`（v1/v2）。

`session-controller` 的 `prompt_async`、`abort`、`status`、`queue` 明确不在本次范围，保持
现状不修改。

## Goals / Non-Goals

### Goals

- 两个端点在所有失败阶段都返回同一 `ApiError` 信封。
- 错误分类（`code`）与 HTTP 状态码符合 `agent_plugin_http::ApiError` 的约束表。
- 具体原因（`error_code`）使用 `session.*` 域前缀，便于客户端按错误码分流。
- HTTP 测试覆盖信封字段与状态码。

### Non-Goals

- 不改 host / team / subagent 等仍使用 `core_wire::ErrorResponse` 的接口。
- 不改 `prompt_async`、`abort`、`status`、`queue` 的错误格式。
- 不新增 OpenAPI 错误 schema（当前契约未声明错误响应 schema）。

## Decisions

### D1 `session.children` 改用 `ApiError`

映射关系：

| 失败 | HTTP 状态 | `error.code` | `error.error_code` |
| --- | --- | --- | --- |
| 未鉴别 | 401 | `unauthorized` | `session.unauthorized` |
| 会话 ID 非法 / `ForkError::InvalidInput` | 400 | `invalid_request` | `session.invalid_request` |
| `ForkError::SessionNotFound` / `AnchorNotFound` / `SessionError::NotFound` | 404 | `not_found` | `session.not_found` |
| 元数据服务缺席 / 代次退役 / `ForkError::Unsupported` / 其他 `SessionError` | 503 | `service_unavailable` | `session.unavailable` |
| 持久化失败 | 500 | `server_error` | `session.server_error` |

路由参数提取使用 `agent_plugin_http::Path`，提取失败也落 `ApiError` 信封。处理函数直接返回
`Result<Json<SessionArray>, ApiError>`，删除旧的 `error_response` 包装。

### D2 `session.summarize` 改用 `ApiError`

映射关系：

| 失败 | HTTP 状态 | `error.code` | `error.error_code` |
| --- | --- | --- | --- |
| 会话不存在 / 压缩回执 `session_not_found` | 404 | `not_found` | `session.not_found` |
| 压缩中止（`Aborted`）/ 修订冲突（`revision_conflict`） | 409 | `conflict` | `session.conflict` |
| 消息不足 / 校验失败（`not_enough_messages` / `validation_failed`） | 400 | `invalid_request` | `session.invalid_request` |
| 服务读取或摘要未持久化等内部失败 | 500 | `server_error` | `session.server_error` |

handler 直接返回 `Result<Json<_>, ApiError>`；请求体 / 路径提取继续使用 `agent_plugin_http`
提取器，因此提取错误与业务错误都输出同一信封。

## File Structure

| 文件 | 职责 |
| --- | --- |
| `crates/core/plugins/session-controller/src/api/session_children.rs` | errors 改为 `ApiError`，移除 `ErrorResponse` 映射 |
| `crates/core/plugins/session-controller/src/plugin.rs` | children 路由参数提取改用 `agent_plugin_http::Path` |
| `crates/core/plugins/context-management/session-management/src/plugin/codeagent/compact_http.rs` | summarize 业务错误改为 `ApiError`，删除 `ErrorResponse` 辅助 |
| 对应测试 | 断言错误信封、状态码与 `error_code` |

## Risks / Trade-offs

- `session.children` 的 503 `code` 从旧 Problem Details 的 `unavailable` 变为 SDK 分类
  `service_unavailable`（`ApiErrorCode::ServiceUnavailable`），客户端若按旧顶层 `code` 判断
  需要改为读取 `error.code` / `error.error_code`；这是采用 SDK 统一格式的预期变化。
- `summarize` 的旧 `retryable` 字段不再作为顶层字段输出；SDK 信封没有该字段，客户端按
  `error.code=conflict` 处理冲突重试。
