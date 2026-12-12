## Why

`session.context` 的四类明细（记忆文件 / MCP 工具 / 自定义 agent / skill）在 `ContextData` 里已有字段，但数据源分散在各自业务领域：技能清单与 MCP 工具在扩展/工具域，子代理定义在子代理域，记忆文件在提示词组装域。context 域不能替它们统计，也不该反向依赖这些域的契约；`ContextTokenMeterApi::get_token_details` 的提供方至今未落地，于是明细恒为空、HTTP 的 `skills.tokens` 与 `skills.skillCount` 恒为 0。

已有的同类挂载点是 `session.context` 的返回前 waterfall `post/context/query`（`ContextQueryResultEvent`，载荷是响应 JSON）。但它挂在 HTTP 组装之后，只能补 HTTP 响应；`/context` 命令与进程内调用读的是 `ContextApi::analyze_context` 的强类型结果，补不到。

## What Changes

- 在 `context-management-contracts` 发布 `ContextAnalyzeEvent`（waterfall，事件名 `post/context/analyze`），载荷 `ContextAnalyzePayload { session_id, model, details }`，`details` 复用既有 `TokenDetails`：记忆文件逐文件、MCP 工具逐工具、自定义 agent 逐 agent、skill 逐条。
- `ContextApi::analyze_context` 在组装完基础口径后派发该 waterfall，再用订阅方回填的 `details` 覆盖 `ContextData` 的四类明细；没有订阅方时行为与今天一致，分发失败只记 warn 并沿用基础口径。
- HTTP `/context` 的响应形状不变：`skills` 仍是 `{tokens, skillCount}`（由 skill 明细聚合），`mcpTools` 逐工具、`agents` 逐 agent、`memoryFiles` 逐文件。
- 补充契约事件名测试与插件内 waterfall 用例：订阅方回填到达 `analyze_context` 结果、无订阅方时明细保持为空。

## Capabilities

### New Capabilities

- `context-analyze-hook`：`analyze_context` 的明细收集挂载点，供各业务域回填自己负责的 token 明细。

### Modified Capabilities

无已发布的 openspec/specs 条目。

## Impact

改动位于 `crates/core/contracts/context-management-contracts`（新增 waterfall 事件契约与导出）与 `crates/core/plugins/context-management/session-management`（`analyze_context` 派发、合并与测试）。不改 wire DTO 与 `core-openapi`，不改 `ContextData` 结构（沿用既有 `TokenDetails` 四类字段），不动外部契约仓 CodeAgentContracts。
