## Why

会话与上下文 HTTP 端点仍有两处使用 `core_wire::ErrorResponse`（顶层 Problem Details 风格）
而不是 SDK 共用的 `ApiError` 信封：`session.children` 和 `session.summarize`。SDK 无法把该
格式解析为结构化 API 错误；`summarize` 还会因请求提取与业务失败处于不同阶段而返回两种形状。

按用户口径，`prompt_async`、`abort`、`status`、`queue` 不归本次责任范围，保持原样，不在本 PR
修改。

## What Changes

- `session.children` 的成功路径不变，错误统一改为 `ApiError` 信封：参数非法 400
  `invalid_request` / `session.invalid_request`、未鉴别 401 `unauthorized` /
  `session.unauthorized`、会话不存在 404 `not_found` / `session.not_found`、能力缺席 503
  `service_unavailable` / `session.unavailable`、内部失败 500 `server_error` /
  `session.server_error`。
- `session.children` 路由参数提取改用 `agent_plugin_http::Path`，避免提取失败落入 Axum 默认
  纯文本响应。
- `POST /api/v1|v2/session/{sessionID}/summarize` 的业务错误统一改为 `ApiError` 信封：
  会话不存在 404 `not_found` / `session.not_found`、参数非法 400 `invalid_request` /
  `session.invalid_request`、压缩冲突 409 `conflict` / `session.conflict`、内部失败 500
  `server_error` / `session.server_error`。
- 补充 HTTP 测试固定上述错误信封的形状、状态码与错误码。

## Capabilities

### New Capabilities

- `session-http-error-envelope`: 会话与上下文 HTTP 端点统一返回 SDK 共用错误信封。

### Modified Capabilities

- `session.children`: 错误响应从 Problem Details 顶层对象改为 `ApiError` 信封。
- `session.summarize`: 业务错误与请求提取错误统一为 `ApiError` 信封。

## Impact

- `crates/core/plugins/session-controller/`
- `crates/core/plugins/context-management/session-management/`
- 不修改契约仓、`prompt_async`、`abort`、`status`、`queue` 及其他责任田实现。
