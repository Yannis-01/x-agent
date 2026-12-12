## Why

`session.get`（`GET /api/v{1,2}/session/{sessionID}`）没有返回前的扩展点，其他领域（例如权限、审批、状态栏）无法在不修改会话插件的前提下补齐自己负责的字段。已有的同类挂载点是 `/context` 的 `post/context/query` waterfall：端点在返回前把响应 JSON 派发出去，订阅方就地补齐字段。

同时补充权限模式的端到端黑盒验证：创建时指定、切换后查询、重启内核后查询，确认「实际生效的模式」出现在 `core-wire` 的顶层 `permission_mode` 字段上，且与 `metadata.permission_mode` 一致。

## What Changes

- 在 `context-management-contracts` 发布 `SessionInfoGetEvent`（waterfall，事件名 `post/session/get`）：`Args` 与 `Output` 都是响应 JSON 本身，订阅方拿到完整响应体，可读可改，改完交给下一层。
- `session.get` 在返回前派发该 waterfall；没有订阅方时原样返回，分发失败只记 warn，不影响这次只读查询的结果。
- 补充插件 HTTP 测试，覆盖订阅方写入到达响应与没有订阅方两条路径。
- 补充 bootstrap 黑盒测试：真实回环 HTTP 下验证创建时指定、切换后查询、重启后查询三个时刻的权限模式。

## Capabilities

### New Capabilities

- `session-info-get`：`session.get` 的返回前 waterfall 挂载点，以及权限模式顶层字段的端到端验证。

### Modified Capabilities

无已发布的 openspec/specs 条目。

## Impact

改动位于 `crates/core/contracts/context-management-contracts`（新增 waterfall 事件契约与导出）、`crates/core/plugins/context-management/session-management`（`session.get` 派发与测试）与 `crates/core/bootstrap`（权限模式黑盒验证）。不改 wire DTO 与 `core-openapi`；`session.get` 的既有字段投影保持不变。
