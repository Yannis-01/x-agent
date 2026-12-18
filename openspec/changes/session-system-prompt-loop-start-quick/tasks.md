## 1. 系统提示词改由 context 插件在 `agent.loop_start` 写入

- [x] 1.1 Write tests：context 插件 T5–T8（`tests/codeagent_context/system_prompt.rs`，事件外层进 `tests/support/agent_runtime_events.rs`）；session-controller T1–T4（改写既有系统提示词用例、删除上下文替身）
- [x] 1.2 Implement：契约新增 `context::system_prompt_request`；`prompt_async` 改为写扩展字段并删除上下文逻辑与 `ContextService` 依赖声明；`ContextPlugin` 新增 `agent.loop_start` 订阅者
- [x] 1.3 运行 fmt、check、clippy、test 与 rustdoc 验证，确认无新增告警
