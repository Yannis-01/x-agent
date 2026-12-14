# 子代理会话查询入口增量任务

## 1. 契约仓：请求/响应与端口扩展

- [x] 1.1 Implement：`context-management-contracts/session/session/types.rs` 给 `SessionInfo` 加
  `parent_type: Option<ParentType>`、给 `ListSessionsParams` 加 `with_sub_session: Option<bool>`。
- [x] 1.2 Implement：`transcript/transcript/types.rs` 加 `TranscriptTarget::SubSession { session_id,
  parent_session_id }` 与 `SubSessionSummary { parent_session_id, summary }`。
- [x] 1.3 Implement：`transcript/transcript/api.rs` 加带缺省实现的 `list_sub_transcripts(limit)`
  （`TranscriptApi` 与 `TranscriptStoreBackend` 各一份）。
- [x] 1.4 Implement：`session/session/api.rs` 加带缺省实现的 `get_sub_session`，并补
  `list_sessions` / `get_session` 的新参数文档。
- [x] 1.5 Implement：`core-wire` 的 `SessionGetQuery.parentSessionId`、`SessionListQuery.withSubSession`、
  `Session.parentType`（inline 枚举）。
- [x] 1.6 Write tests：`core-wire/tests/openapi_wire.rs` 覆盖新参数的线上形状与 `parentType` 的省略语义。
- [x] 1.7 Verify：契约仓 `cargo fmt`（改动的文件）/ `cargo check --all-targets` / `cargo test -p core-wire`。
- [x] 1.8 Ship：提交并推送到 fork 分支 `feat/session-subagent-query`，PR !86；记录修订 `12ce57b`。

## 2. 本仓：转录后端（定位与扫描）

- [x] 2.1 Write tests：`lite` 的子代理摘要扫描（init 判据、侧链转录排除、父会话回退、排序与 limit）。
- [x] 2.2 Implement：`transcript_jsonl/lite.rs` 新增 `scan_sub_summaries`（项目 → 会话目录 → `subagents/`）。
- [x] 2.3 Implement：`format.rs` 的 `is_init_entry` 成为存储层共享判据（`store/branch.rs`、`store/fork.rs` 复用）。
- [x] 2.4 Write tests：子代理会话的端到端定位由黑盒测试覆盖（`apps/server/tests/integration/session_subagent_transcript.rs`）。
- [x] 2.5 Implement：`transcript_jsonl/store.rs` 的 `locate_session_for_read` 新增 `SubSession` 精确分支、
  实现 `list_sub_transcripts`；`store/shared.rs` 转发。
- [x] 2.6 Implement：`codeagent/transcript/transcript.rs` 门面转发与 target 匹配补分支。

## 3. 本仓：会话服务（查询与投影）

- [x] 3.1 Write tests：`get_sub_session` 命中/父不匹配/未知子会话；`with_sub_session` 合并、过滤；
    创建出来的子代理会话 `parentType` 为 `parent`、根会话为 `root`。
- [x] 3.2 Implement：`session/registry.rs` + `session/lifecycle.rs` 给登记条目加 `parent_type`。
- [x] 3.3 Implement：`session/queries.rs` 的合并/过滤/`Facts.parent_type`/摘要回落与
  `get_sub_session`；`session/session.rs` 转发 `SessionApi::get_sub_session`。
- [x] 3.4 Implement：`plugin/codeagent/session_http.rs` 解析 `parentSessionId` / `withSubSession`；
  `plugin/codeagent/session_view.rs` 与 `session-controller` 的 `wire_session` 投影 `parentType`。
- [x] 3.5 Write tests：黑盒测试 `subagent_session_queries_are_scoped_by_parent_and_listed_on_request`。

## 4. 契约导出与 SDK

- [x] 4.1 Update：核心仓 `Cargo.toml` 固定契约修订 `12ce57b`，`cargo update` 刷新 `Cargo.lock`。
- [x] 4.2 Update：`python -B scripts/export_openapi.py` 与 `python -B scripts/generate_rust_sdk.py`
  刷新生成物（两者都在 `.gitignore` 内，不提交）。
- [x] 4.3 Fix：`apps/server/tests/integration/rust_sdk.rs` 的全局事件字段按契约改名为 `directory`（既有遗留）。

## 5. 黑盒与收尾

- [x] 5.1 Write tests：`apps/server/tests/integration/session_subagent_transcript.rs` 增加 `parentSessionId`
  命中/404、`withSubSession` 包含与 `parentType` 断言（含重启后）。
- [x] 5.2 Verify：`cargo test -p codeagent-plugin-session-management`（761+97 用例）、`
  cargo test -p codeagent-core --test integration session_subagent_transcript::`（2 个黑盒用例）。
- [x] 5.3 Verify：`cargo check --workspace --all-targets --locked` 通过。
- [x] 5.4 Verify：`cargo fmt -p codeagent-plugin-session-management -p codeagent-core --check`、
  `python -B scripts/check_test_layout.py`、`check_plugin_boundaries.py`、`check_ssot_layout.py`。
- [ ] 5.5 Ship：创建本仓 PR 并跟踪 CI 通过（本地 clippy/doc 因共享构建目录被并发进程占用未能跑完，
  由 CI 覆盖）。
