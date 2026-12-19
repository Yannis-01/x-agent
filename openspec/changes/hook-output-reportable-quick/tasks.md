## 1. 收窄 session.hook_output 的发布条件

- [x] 1.1 Write tests：成功批次仅带 `additional_contexts` / `additional_context` / `custom_instructions` 时不发布；阻断、失败、`system_message`、`stop_loop`、`effects.display_content`、`updated_input` 仍然发布
- [x] 1.2 Implement：收窄 `hook_output_reportable`，移除模型侧上下文三项发布理由
- [x] 1.3 运行 fmt、check、clippy、测试与布局/边界检查，确认无新增告警

## 2. 对齐 CodeAgentCLI 的 SSE 事件语义

- [x] 2.1 Write tests：`hook_output` 仅在 SessionStart/Setup 批次有可展示内容时发布；`hook_execution.output` 为 stdout+stderr 文本拼接；`hook_output.output` 为可读文本提取（system_message > display_content > blocking_errors）；`source` 语义化（startup/statusline）
- [x] 2.2 Implement：`emit_hook_execution` 的 `output` 改为 stdout+stderr 拼接；`hook_output` 的 `source` 语义化、`output` 改为可读文本；触发判定按事件类型白名单（仅 SessionStart/Setup）
- [x] 2.3 调整 `tests/public_events.rs`：用 SessionStart 验证 `hook_output`（`source == "startup"`、`output` 为文本），PreToolUse 仅验证 `hook_execution`
- [x] 2.4 运行 fmt、check、clippy、测试与布局/边界检查，确认无新增告警
## 3. 保留 systemMessage 的用户可见出口

- [x] 3.1 Write tests：非 SessionStart 事件带 `system_message` / `display_content` 时发布纯文本 `hook_output`；仅阻断/失败诊断时不发布
- [x] 3.2 Implement：`hook_output_reportable_for_sse` 加回消息通道（`has_user_message` 任一事件发布）
- [x] 3.3 运行 fmt、check、clippy、测试与布局/边界检查，确认无新增告警