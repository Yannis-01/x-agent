# Design

## Context

外围依赖：契约仓 `TranscriptApi::get_transcript_path`（MR #571）已就绪；`session/state-restored`、
`session/compacted` 已改为 `parallel`，首轮屏障的事实更完整。

## Decisions

- `transcript_path` 在 `HooksEngine` 基础 stdin 注入处统一填，会话无转录时省略字段；用
  `ServiceRef<TranscriptService>` 异步查询，与现有 `permission_mode` 的注入方式对齐。
- `agent_transcript_path`、`tool_response.stdout/stderr/interrupted`、`is_subagent/session_type`
  依赖子代理 session 路由、ToolResult 原始输出、agent 身份链路的确认，本批先记录于 tasks，
  待各自前置事实确认后实现。

## Risks

- `transcript_path` 对每个事件多一次异步服务查询，量级与既有 `permission_mode` 相同。
- 子代理 transcript 按 `agent-<id>.v2.jsonl` 命名，`get_transcript_path` 以 session_id 路由，
  子代理路径需确认 session 与 agent 的映射后再补。
