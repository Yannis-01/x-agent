## ADDED Requirements

### Requirement: Reload requires write authorization
`POST /api/v1/server/reload` 与 `POST /api/v2/server/reload` SHALL 只接受具备写权限的请求。未携带可识别凭据的请求由全局访问中间件在到达 handler 前以 `401` 拒绝，响应体为 Core 标准错误体：`type = "https://codeagent/errors/permission_denied"`、`code = "permission_denied"`、`detail = "Bearer token required"`；handler 内的写权限检查作为纵深防御保留。

#### Scenario: Missing credentials
- **WHEN** 不带 `Authorization` 请求 `/api/v2/server/reload`，请求体为 `{"types":["skills"]}`
- **THEN** 响应状态为 `401`，`type` 为 `https://codeagent/errors/permission_denied`，`code` 为 `permission_denied`，且不派发任何事件

### Requirement: Reload request normalization
系统 SHALL 将缺省 `scope` 解释为 `all`，将缺省 `types` 解释为全部六种类型 `skills`、`commands`、`agents`、`extensions`、`mcp`、`plugins`，去重后按该固定顺序执行；`types` 为空数组时返回 `400`，错误码 `invalid_request`。查询参数 `directory`、`workspace` 去除首尾空白，空白值视为缺省。

#### Scenario: Default types run in canonical order
- **WHEN** 请求体为 `{}`，响应者对所有类型都返回成功
- **THEN** 响应者依次收到 `skills`、`commands`、`agents`、`extensions`、`mcp`、`plugins` 六次派发，响应体 `results` 含六个键

#### Scenario: Request order does not change execution order
- **WHEN** 请求体为 `{"types":["plugins","skills","skills"]}`
- **THEN** 响应者依次收到 `skills`、`plugins` 两次派发，`results` 只含 `skills` 与 `plugins` 两个键

#### Scenario: Empty types are rejected
- **WHEN** 请求体为 `{"types":[]}`
- **THEN** 响应状态为 `400`，Core `ErrorResponse` 的 `code` 为 `invalid_request`，且不派发任何事件

#### Scenario: Null types are rejected
- **WHEN** 请求体为 `{"types": null}`
- **THEN** 响应状态为 `422`，且不派发任何事件

#### Scenario: Directory and workspace are forwarded
- **WHEN** 请求 `/api/v1/server/reload?directory=%20D%3A%2Fworkspace%2Fdemo%20&workspace=ws-1`，请求体为 `{"scope":"project","types":["skills"]}`
- **THEN** 响应者收到 `scope = Project`、`directory = Some("D:/workspace/demo")`、`workspace = Some("ws-1")`

### Requirement: Reload collects participant results per type
系统 SHALL 对每个请求类型派发一次 `server.reload.requested`，等待该类型全部响应者完成后，将 `success`、`failed` 相加、`errors` 顺序拼接作为该类型的结果；某类型没有响应者时结果为 `success = 0`、`failed = 1`、`errors = ["reload participant unavailable: <type>"]`；任一响应者回调返回错误时该类型整体记为失败：`success = 0`、`failed = max(1, 失败回调数)`，`errors` 含 `reload participant callback failed: <错误信息>`。

#### Scenario: Results are summed per type
- **WHEN** `skills` 有两个响应者分别返回 `success = 1` 与 `success = 2, errors = ["late"]`
- **THEN** `results.skills` 为 `success = 3`、`failed = 0`、`errors = ["late"]`

#### Scenario: Type without participant fails
- **WHEN** 请求 `types = ["extensions"]` 且没有响应者处理 `extensions`
- **THEN** `results.extensions` 为 `success = 0`、`failed = 1`、`errors = ["reload participant unavailable: extensions"]`

#### Scenario: Responder callback error fails the whole type
- **WHEN** `commands` 有两个响应者，一个返回 `success = 1`，另一个回调返回错误 `boom`
- **THEN** `results.commands` 为 `success = 0`、`failed = 1`，`errors` 含 `reload participant callback failed: boom`，响应状态为 `500`

### Requirement: Reload errors use the Core error envelope
转发层自产的错误响应 SHALL 使用 Core `ErrorResponse` problem-details 形状，`code` 为稳定错误码：空 `types` 为 `invalid_request`（`400`），并发冲突为 `active_prompt_conflict`（`409`），生命周期上下文未绑定为 `unavailable`（`503`）。

#### Scenario: Conflict carries a stable error code
- **WHEN** 已有重载进行中时再次请求重载
- **THEN** 响应状态为 `409`，`code` 为 `active_prompt_conflict`

### Requirement: Reload response status
响应体 SHALL 为 `{"results": {"<type>": {"success": n, "failed": n, "errors": []}}}`，每个请求类型恰有一项；总失败数为 0 时返回 `200`，部分成功返回 `207`，全部失败返回 `500`。

#### Scenario: All types succeed
- **WHEN** 请求 `types = ["skills"]` 且响应者返回成功
- **THEN** 响应状态为 `200`，`results.skills.success = 1`

#### Scenario: Some types fail
- **WHEN** 请求 `types = ["skills", "mcp"]`，`skills` 成功而 `mcp` 失败
- **THEN** 响应状态为 `207`

#### Scenario: All types fail
- **WHEN** 请求 `types = ["mcp"]` 且 `mcp` 响应者返回失败
- **THEN** 响应状态为 `500`，响应体仍含 `results.mcp`

### Requirement: Reload is mutually exclusive per service instance
同一服务实例 SHALL 在同一时刻只执行一个重载；已有重载进行中时，新的请求返回 `409`，错误码 `active_prompt_conflict`；重载完成或失败后锁 SHALL 释放。

#### Scenario: Concurrent reload conflicts
- **WHEN** 一个重载请求的响应者尚未返回，另一个请求到达
- **THEN** 第二个请求返回 `409`，`error` 为 `active_prompt_conflict`，第一个请求最终正常返回

#### Scenario: Lock is released after a failed reload
- **WHEN** 上一个重载因响应者回调错误返回 `500`
- **THEN** 紧接着的重载请求不被 `409` 拒绝

### Requirement: Reload completion event
聚合完成后，只要响应不是全部失败，系统 SHALL 向 SSE 全局流发布进程级事件 `server.reloaded`，载荷为 `scope`、去重后的 `types`、与响应体一致的 `results`，以及请求携带的 `directory` / `workspace`；全部失败时 SHALL NOT 发布该事件。

#### Scenario: Partial success publishes the event
- **WHEN** 请求 `types = ["skills", "mcp"]`，`skills` 成功而 `mcp` 失败，响应为 `207`
- **THEN** 全局流收到 `server.reloaded`，`properties.scope`、`types`、`results` 与请求和响应一致

#### Scenario: Total failure does not publish the event
- **WHEN** 请求的全部类型都失败，响应为 `500`
- **THEN** 全局流没有 `server.reloaded` 事件
