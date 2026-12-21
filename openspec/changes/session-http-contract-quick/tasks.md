# session HTTP 契约对齐任务

## 1. 会话投影与路由对齐

- [x] 1.1 Implement：`plugin/codeagent/session_view.rs` 的 `session_json` 对无值的 `tag` / `fileSize` / `messageCount` 省略键；补 `tests/unit/codeagent/session_view/tests.rs` 用例。
- [x] 1.2 Implement：`plugin/codeagent/session_http.rs` 仅注册 v2 的 `/session/{session_id}/activate`；调整 `tests/plugin/http.rs` 路由计数与 activate 用例到 v2。

## 2. revert 响应与 feedback

- [x] 2.1 Implement：`session.revert` HTTP 响应按契约返回裸 `Session`（`SessionRevertResponse200`），回退详情投影到嵌套 `Session.revert`；移除此前误加的本地契约 DTO 并恢复 v1/v2 契约原样。
- [x] 2.2 Write tests：`tests/integration/codeagent_session_revert.rs` 覆盖 summarize 回退的 `feedback` 透传，更新既有 `SessionRevertParams` 构造点。
- [x] 2.3 Implement：`context-management-contracts` 的 `SessionRevertParams` 增加 `feedback`，HTTP handler 透传，服务 summarize 分支写入 `custom_instructions`。

## 3. turn-diffs 范围与 summarize 响应

- [x] 3.1 Write tests：`tests/integration/codeagent_file_backup_http.rs` 覆盖 `from` / `to` 范围过滤与非法值 400。
- [x] 3.2 Implement：`plugin/codeagent/file_backup.rs` 的 `/turn-diffs` 解析并应用 1 起始闭区间 `from` / `to`。
- [x] 3.3 Write tests：`tests/codeagent_compact_http.rs` 断言 v2 summarize 响应的 `messagesSummarized`、`trigger`。
- [x] 3.4 Implement：`plugin/codeagent/compact_http.rs` 的 v2 summarize 响应投影 `preTokens`、`messagesSummarized`、`trigger`。

## 4. 验证与交付

- [x] 4.1 Verify：`openspec validate session-http-contract-quick --strict`；`cargo fmt --all`；目标 crate 的 check/test/clippy 与 `scripts/check_test_layout.py`、`scripts/check_plugin_boundaries.py` 通过。
- [x] 4.2 Verify：`python -B scripts/export_openapi.py` 与 `python -B scripts/generate_rust_sdk.py --from-source` 能成功生成（契约 DTO 不破坏 SDK 生成）；视改动同步 `contracts/openapi` 快照如流水线要求。
- [x] 4.3 Ship：单 commit 提交并创建 PR，汇总其他责任田未修改项。
- [x] 4.4 Verify：补充真实 HTTP 黑盒用例，按 `Session` 契约解码 `session.revert` 响应并断言嵌套 `revert` 字段。

## 5. session.create 字段补齐

- [x] 5.1 Write tests：`session-controller` 单元测试覆盖 `parentID`/`workspaceID` 契约拼写与 camelCase 别名、`metadata` 对象解析。
- [x] 5.2 Implement：`session-controller` 的 `CreateBody` 改读契约字段名，校验并透传 `metadata`，创建响应补 `workspaceID`。
- [x] 5.3 Write tests：`session-management` 插件测试覆盖创建请求 `metadata` 立即持久化并可查询。
- [x] 5.4 Implement：`session-meta` 在创建等待路径把 `metadata` 对象逐项写入会话元数据 KV；完成目标 crate 测试与格式检查。
