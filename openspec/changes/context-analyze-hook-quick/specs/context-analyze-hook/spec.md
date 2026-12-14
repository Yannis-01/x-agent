## Purpose

规定 `analyze_context` 在返回前提供给其他业务域的明细收集挂载点，以及它对外的明细口径。

## ADDED Requirements

### Requirement: analyze_context dispatches a detail waterfall

`ContextApi::analyze_context` SHALL 在组装完基础口径后派发 `ContextAnalyzeEvent`（事件名 `post/context/analyze`），载荷 SHALL 是 `ContextAnalyzePayload { session_id, model, details }`，其中 `details` 为既有的 `TokenDetails`。订阅方回填的 `details` SHALL 覆盖本次分析结果的四类明细。没有订阅方时结果 SHALL 与未派发 waterfall 时一致；分发失败时 SHALL 记录告警并保留基础口径，不让只读分析失败。

#### Scenario: Subscriber fills details
- **WHEN** 订阅方在载荷的 `details` 里写入记忆文件、MCP 工具、agent 或 skill 明细
- **THEN** `analyze_context` 返回的 `ContextData` 带有这些明细，其余字段不变

#### Scenario: No subscriber
- **WHEN** 没有任何订阅方
- **THEN** `analyze_context` 的结果与未派发 waterfall 时一致，四类明细为空

### Requirement: HTTP projection keeps its shape

`session.context` 的响应形状 SHALL 不因该挂载点改变：`skills` SHALL 仍是 `{tokens, skillCount}` 并按 skill 明细聚合，`mcpTools` SHALL 逐 MCP 工具输出且只含已加载项，`agents` SHALL 逐 agent 输出，`memoryFiles` SHALL 逐文件输出。

#### Scenario: Aggregated skills
- **WHEN** 订阅方回填了两条 skill 明细
- **THEN** 响应里的 `skills.skillCount` 为 2，`skills.tokens` 为两条明细的合计

#### Scenario: MCP tools filter
- **WHEN** 订阅方回填了已加载与未加载的 MCP 工具各一条
- **THEN** `mcpTools` 只出现已加载的那条
