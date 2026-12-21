## 1. Stop 系事件注入 last_assistant_message

- [x] 1.1 Write tests：Stop / StopFailure 经 SessionService 取最后 assistant 文本；SubagentStop 取 `turn.model_response`；无 assistant 消息时为 null
- [x] 2.1 Implement：`bridge.rs` 新增 `last_assistant_message` 辅助函数并在三处事件构造注入
- [x] 3.1 运行 fmt、check、clippy、测试与布局/边界检查，确认无新增告警
