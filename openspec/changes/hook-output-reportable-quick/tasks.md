## 1. 收窄 session.hook_output 的发布条件

- [x] 1.1 Write tests：成功批次仅带 `additional_contexts` / `additional_context` / `custom_instructions` 时不发布；阻断、失败、`system_message`、`stop_loop`、`effects.display_content`、`updated_input` 仍然发布
- [x] 1.2 Implement：收窄 `hook_output_reportable`，移除模型侧上下文三项发布理由
- [x] 1.3 运行 fmt、check、clippy、测试与布局/边界检查，确认无新增告警
