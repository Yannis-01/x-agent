# 会话转录延迟落盘任务

文件与取舍见 design.md；沿用现有工作树与中文注释约定。

## 1. 待落盘登记表

- [x] 1.1 Write tests：`tests/unit/codeagent/transcript/pending/tests.rs` 覆盖 `defer` 覆盖同 ID、`get`
  取副本、`is_pending`、`forget`、`relocate` 命中与未命中。
- [x] 1.2 Implement：新增 `codeagent/transcript/pending.rs`（`PendingInits` / `PendingInit`），在
  `codeagent/transcript/mod.rs` 导出；`plugin/codeagent/transcript.rs` 实现 `Service` 并在 `apply`
  里 `provide`，发布名为 `codeagent.transcript.pending-init` 的服务。

## 2. `Transcript` 物化

- [x] 2.1 Write tests：`tests/codeagent_transcript.rs` 的
  `a_deferred_init_is_materialized_right_before_the_first_entry`（init 先于本条条目、后续写入不再重建、
  登记本身不碰后端）与 `a_pending_session_answers_operations_without_touching_the_backend` /
  `deleting_a_pending_session_succeeds_without_a_routable_backend`。
- [x] 2.2 Implement：`Transcript` 加 `pending` 字段与 `pending_inits()`；`create_transcripts` 拆出
  `create_selected`；新增 `materialize` 并在 `append_entry` 前调用；`flush` / `relocate_transcript` /
  `delete_transcript` / `read_events` 按 design.md 3.3 处理待落盘会话。

## 3. 创建与收尾

- [x] 3.1 Write tests：`create_session_registers_synchronously_without_writing_the_transcript`
  （create 不调用 `create_transcripts`、第一条消息先写 init）、
  `create_session_defers_transcript_failures_to_the_first_write`（物化失败保留登记、恢复后重试）、
  `deleting_an_unmaterialized_session_succeeds_without_a_transcript`、`close_session_disposes_and_emits_closed`
  与 `operations_over_only_non_persistent_messages_are_not_persisted`（空会话关闭后打开 → NotFound）。
- [x] 3.2 Implement：`register_created` 改为 `pending.defer`；创建门闩清理、`finish_dispose`、
  `delete` 增加 `forget`；`Session::new` 增加 `PendingInits` 入参，`plugin/codeagent/session.rs`
  注入并声明依赖；顺手删掉已无读取方的 `SessionEntry::init_uuid`。

## 4. 记账类元数据延后

- [x] 4.1 Write tests：`a_pending_session_defers_the_branch_until_it_is_materialized`（gitbranch）与
  `a_pending_session_defers_the_cwd_record_until_it_is_materialized`（cwd：创建钩子与 `cd` 都跳过，
  第一条消息补写且不重复）；插件接线测试补 `FakePendingInitsPlugin`。
- [x] 4.2 Implement：`SessionMetaGitBranch::refresh` / `record`（及新增 `refresh_if_absent`）与
  `SessionMetaCwd::record_switch` / 创建钩子（及新增 `on_session_message`）跳过待落盘会话；两个插件
  新增 `message/created` 订阅补写并声明 `.require::<PendingInits>()`。

## 5. 列表过滤

- [x] 5.1 Write tests：`list_sessions_hides_sessions_without_a_title`（只有 init 的外来会话不列出、
  有标题但无消息的会话仍列出、不占分页名额、按 ID 查询不受影响）。
- [x] 5.2 Implement：`queries.rs::Listed::passes` 过滤标题回退到 `DEFAULT_TITLE` 的会话。

## 6. 装配与收口

- [x] 6.1 Update：`crates/core/bootstrap/src/service/default_plan.rs` 给 transcript 条目加
  `.provides(PendingInits::NAME)`，给 session、session-meta-cwd 与 session-meta-gitbranch 条目加
  `.requires(PendingInits::NAME)`；`crates/core/bootstrap/tests/default_plan_order.rs` 三个用例通过。
- [x] 6.2 Update：模块文档（`transcript/mod.rs`、`transcript.rs`、`session_meta_gitbranch`、
  `session_meta_cwd` 的触发时机）与 `queries.rs::list_sessions` 文档。
- [x] 6.3 Verify：`openspec validate session-lazy-persist-quick --strict`、
  `rustfmt --edition 2024 --check`（相对基线无新增漂移）、
  `cargo clippy -p codeagent-plugin-session-management --all-targets`（无新增告警）、
  `cargo test -p codeagent-plugin-session-management`（全绿）、
  `cargo check -p core-bootstrap --lib` 与 `--test default_plan_order`（通过），
  以及持久化内容清理审查（无临时脚本/快照遗留；`target/`、生成的 SDK 目录均在忽略列表内）。
