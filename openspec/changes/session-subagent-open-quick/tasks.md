# 子代理会话精确打开增量任务

## 1. 契约仓：`open_session` 增加父会话断言

- [x] 1.1 Implement：`context-management-contracts/src/session/session/api.rs` 把 `open_session` 改为
  `(session_id, cwd, parent_session_id: Option<&SessionId>)`，文档写清「`Some` 是事实断言、只在该父会话
  目录的 `subagents/` 下精确定位、不回退全局扫描；`None` 与变更前一致；已登记会话忽略断言」。
- [x] 1.2 Implement：`core-wire/src/requests/session/mod.rs` 的 `SessionMessagesQuery` 增加可选
  `parentSessionId`（`rename = "parentSessionId"`，缺省不出现）。
- [x] 1.3 Write tests：`core-wire/tests/openapi_wire.rs` 新增
  `session_messages_query_accepts_the_parent_assertion`，钉住可选、`camelCase` 与缺省省略。
- [x] 1.4 Verify：`cargo fmt -p context-management-contracts -p core-wire --check`（改动文件无差异）、
  `cargo check -p context-management-contracts -p core-wire --all-targets`、
  `cargo test -p core-wire`（14 + 7 用例全绿）通过。
- [x] 1.5 Ship：提交 `f6584c2` 并推送到 fork 分支 `feat/session-subagent-open`，PR
  CodeAgentContracts !90。

## 2. 本仓：会话打开路径

- [x] 2.1 Write tests：`tests/unit/codeagent/session/lifecycle/tests.rs` 新增断言命中、断言父不匹配、
  无断言仍可定位三个用例。
- [x] 2.2 Implement：`codeagent/session/lifecycle.rs` 的 `open` / `read_history` 增参并按参数选择
  `TranscriptTarget::{SubSession, Session}`；`restored_context` 增加「init 记录 → 断言」回退。
- [x] 2.3 Implement：`codeagent/session/session.rs` 的 `SessionApi::open_session` 转发新参数。
- [x] 2.4 Update：仓内全部 `open_session` 调用点补 `None`（`fork.rs`、`compact.rs`、`context/mod.rs`、
  `context/request.rs`、`context_btw/runner.rs`、`session_meta_cwd.rs`、`session_http.rs`、`context_http.rs`、
  `agent-coordination/recovery.rs`）。
- [x] 2.5 Update：6 处 `SessionApi` 测试假实现签名适配（`tests/support/*`、`codeagent_context.rs`、
  `plugin/codeagent_session.rs`、`agent-coordination`/`agent-runtime`/`session-controller` 假实现）。
- [x] 2.6 Fix：`transcript_jsonl/store.rs` 的 `locate_sub_session_for_read` 在命中登记项 / 路径缓存时
  同样校验断言父会话（`sub_session_parent` 从落点反推父会话），并补 store 单测
  `sub_session_lookup_checks_the_parent_even_when_the_session_is_registered`——否则查询侧先采纳后，
  打开侧会把传错的父会话静默放过。

## 3. 本仓：线上入口

- [x] 3.1 Implement：`plugin/codeagent/session_http.rs` 的消息端点解析可选 `parentSessionId` 并透传给
  `open_session`；非 UUID 形状按既有口径 400。
- [x] 3.2 Write tests：黑盒 `subagent_session_messages_are_scoped_by_the_parent_assertion` 覆盖父会话
  断言命中（200）与父不匹配（404）；该用例独立成函数，避免把会话登记进注册表后影响删除语义用例。

## 4. 集成与黑盒

- [x] 4.1 Write tests：`tests/codeagent_session.rs` 覆盖 `open_session(child, Some(parent))` 恢复消息与
  `parent_id`、`open_session(child, Some(other))` 为 `NotFound`、`open_session(child, None)` 仍可读。
- [x] 4.2 Write tests：`apps/server/tests/integration/session_subagent_transcript.rs` 新增消息端点黑盒用例。
- [x] 4.3 Verify：`cargo test -p codeagent-plugin-session-management`（770 + 全部目标）、
  `cargo test -p codeagent-core --test integration session_subagent_transcript::`（3 个黑盒用例）、
  `cargo test -p codeagent-plugin-agent-coordination -p codeagent-plugin-session-controller` 全绿。

## 5. 验证与收尾

- [x] 5.1 Verify：`cargo fmt -p codeagent-plugin-session-management -p codeagent-core
  -p codeagent-plugin-agent-coordination -p codeagent-plugin-session-controller --check` 通过；
  `cargo check --workspace --all-targets --locked` 除下列既存失败外通过；
  `cargo clippy -p codeagent-plugin-session-management -p codeagent-plugin-agent-coordination
  -p core-bootstrap --all-targets` 无新增告警；`cargo doc -p codeagent-plugin-session-management
  --no-deps` 无新增告警。
- [x] 5.2 Verify：`python -B scripts/check_test_layout.py`、`check_plugin_boundaries.py`、
  `check_ssot_layout.py` 通过。
- [x] 5.3 Update：`Cargo.toml` 与 `master` 逐字节一致（不引入 `rev`）；只把 `Cargo.lock` 里 18 个
  CodeAgentContracts 包的 source 提交指到 !90 的 merge commit `f6584c2`。
- [x] 5.4 Review：`[patch]` 已整段删除；`openspec/changes/session-subagent-open-quick/` 为本次产物；
  无临时脚本、无测试输出残留（`.cac/` 为会话侧未跟踪目录，不属本变更）。
- [x] 5.5 Ship：创建本仓 PR #335（单笔提交，基于 `upstream/master`），跟踪 CI 通过。

## 6. 验证记录

- 契约仓：`cargo check -p context-management-contracts -p core-wire --all-targets` 通过；
  `cargo test -p core-wire` 全绿（含新增 `session_messages_query_accepts_the_parent_assertion`）。
  提交 `f6584c2`，PR CodeAgentContracts !90。
- 本仓：`cargo test -p codeagent-plugin-session-management` 770 个单测 + 全部集成/黑盒目标全绿；
  `cargo test -p codeagent-core --test integration session_subagent_transcript::` 3 个黑盒用例全绿。
- 已知既存失败（与本变更无关，HEAD 上同样失败）：`codeagent-sdk` 的 `test "contract"` / `test "runtime"`
  与 `codeagent-core` 的 `test "rust_sdk"`——`GlobalEvent` 无 `directory` 字段、`codeagent_sdk::v2::Client`
  无 `call` 方法；`codeagent-plugin-session-management` 的 `session_meta_cwd` / `session_statusline`
  文档冗余链接告警、`agent-runtime` 的 `v2/runtime/inheritance.rs` 格式差异同样既存。
- 已知环境问题（与本变更无关）：`core-bootstrap` 的 `context_events_stream` 与
  `permission_events_stream` 在本机因事件流无法打开而失败，前置提交（`3572cd3a`）已用 `git stash`
  在干净 HEAD 复现。
- 收尾：契约默认分支 head `0381a00` 含 !68（会话消息改按类型区分的枚举），Core 侧适配在 PR #267；#267 合入后 `cargo update` 一次，`Cargo.lock` 自然回到默认分支，无需改 `Cargo.toml`。
