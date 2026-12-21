# 任务清单

- [x] 1.1 Write tests：`session-controller` 的 `tests/plugin.rs` 更新 `session.children` 错误信封、401/503/400 用例。
- [x] 1.2 Implement：`session_children.rs` 改用 `ApiError` 信封，路由注册改用 `agent_plugin_http::Path`。
- [x] 2.1 Write tests：`tests/codeagent_compact_http.rs` 覆盖 v1/v2 会话不存在 404 与提取错误 400 的统一错误信封。
- [x] 2.2 Implement：`compact_http.rs` 的 summarize 业务错误改为 `ApiError` 信封并统一错误码。
- [x] 3.1 Verify：运行目标 crate 的测试、格式检查和 `openspec validate --strict`。
