## ADDED Requirements

### Requirement: session.children 错误使用统一 APIError 信封

`GET /api/v1|v2/session/{sessionID}/children` 的失败响应 SHALL 使用
`{ "error": { "code", "error_code", "message" } }` 信封。未鉴别 SHALL 为 401
`unauthorized` / `session.unauthorized`；会话 ID 非法 SHALL 为 400 `invalid_request` /
`session.invalid_request`；会话不存在 SHALL 为 404 `not_found` / `session.not_found`；
元数据能力缺席或代次退役 SHALL 为 503 `service_unavailable` / `session.unavailable`；
持久化失败 SHALL 为 500 `server_error` / `session.server_error`。

#### Scenario: 缺少子代理元数据服务时返回 SDK 信封
- **WHEN** 子代理元数据服务未挂载，请求 children 端点
- **THEN** 返回 503，响应体 `error.code=service_unavailable`、`error.error_code=session.unavailable`

#### Scenario: 未鉴别请求返回 401 信封
- **WHEN** 请求未携带宿主鉴别身份
- **THEN** 返回 401，响应体 `error.code=unauthorized`、`error.error_code=session.unauthorized`

#### Scenario: 会话 ID 非法返回 400 信封
- **WHEN** 路径中的父会话 ID 为空白
- **THEN** 返回 400，响应体 `error.code=invalid_request`、`error.error_code=session.invalid_request`

### Requirement: session.summarize 错误使用统一 APIError 信封

`POST /api/v1|v2/session/{sessionID}/summarize` 的成功响应保持不变，所有失败响应 SHALL 使用
SDK 共用的 `ApiError` 信封：会话不存在 SHALL 为 404 `not_found` / `session.not_found`；
校验失败 SHALL 为 400 `invalid_request` / `session.invalid_request`；冲突 SHALL 为 409
`conflict` / `session.conflict`；内部失败 SHALL 为 500 `server_error` /
`session.server_error`；请求提取失败也 SHALL 返回同一信封。

#### Scenario: 不存在的会话返回 404 信封
- **WHEN** 对不存在的会话调用 v1 或 v2 summarize
- **THEN** 返回 404，响应体 `error.code=not_found`、`error.error_code=session.not_found`

#### Scenario: 非法请求体返回 400 信封
- **WHEN** v2 summarize 请求体缺少必填字段
- **THEN** 返回 400，响应体 `error.code=invalid_request`、`error.error_code=session.invalid_request`
