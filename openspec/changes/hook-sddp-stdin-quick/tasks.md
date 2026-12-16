# Tasks

## 1. 基础 stdin 补 `transcript_path`（P0-1）

- [x] `HooksEngine` 增加 `TranscriptService` 依赖并注入。
- [x] `runner` 的基础 stdin 注入处调用 `get_transcript_path` 填 `transcript_path`。
- [ ] 验收：任意事件 stdin 含 `transcript_path` 且指向真实 JSONL 文件。

## 2. SubagentStop 补 `agent_transcript_path`（P0-2）

- [x] 确认子代理 transcript 的 session 路由：子代理的 session_id 就是 agent_id 的值（`SessionId::from(agent_id)`）。
- [x] SubagentStop 构建时注入 `agent_transcript_path`（用 agent_id 构造子 session 路径）。
- [x] 验收：编译通过 + 173 测试全绿。

## 3. PostToolUse 的 `tool_response` 补 `stdout` / `stderr` / `interrupted`（P0-3）

- [x] 确认 `ToolResult` 是否保留原始 stdout/stderr，缺则在契约补字段。
- [x] PostToolUse 构建时附带 `stdout` / `stderr` / `interrupted`。
- [x] 验收：PostToolUse(Bash) stdin 的 `tool_response.stdout` 含命令实际输出。

## 4. 基础 stdin 补 `is_subagent` / `session_type`（P1-1）

- [ ] 确认各构建点的 agent 身份链路（主/子代理判定）。
- [ ] 基础 stdin 注入 `is_subagent`、`session_type`。
- [ ] 验收：子代理事件 `is_subagent=true`、`session_type="task"`。

## 5. 参考文档入库

- [x] 将 sddp 声明式 Hook 兼容性指导移入 hook-management 目录。
