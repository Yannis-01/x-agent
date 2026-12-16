# 子代理会话转录落点与 parent_type 增量任务

## 1. 契约：ParentType 与创建位置

文件及依据见 design.md §1–§3。

- [x] 1.1 Verify：契约改动只动 `session/session/types.rs`（新增 `ParentType`）与 `transcript/transcript/api.rs`（`create_transcripts` 加 `Option<SessionId>` 参数），`cargo check -p context-management-contracts --all-targets` 通过。
- [x] 1.2 Implement：`session/session/types.rs` 新增 `ParentType`（`root` / `fork_root` / `parent`）；**不改** `SessionContext` / `ForkOptions` 的字段，`ForkOptions.agent_id` 只更新文档语义（给出即子代理形态、文件名用目标会话 ID）。
- [x] 1.3 Implement：`transcript/transcript/api.rs` 把 `create_transcripts` 改为 `(session_id, working_directory, parent_session_id: Option<SessionId>)`，契约仓只声明、不带实现。
- [x] 1.4 Update：契约仓 `cargo fmt` / `cargo check -p context-management-contracts --all-targets`。

## 2. 本仓：init 条目与创建入参

- [x] 2.1 Write tests：`codec` 的 `init_entry` 写出 `parentType`（三种取值）、`project` 读回 `InitInfo.parent_type`、旧 init 缺字段时为 `None`。
- [x] 2.2 Implement：`codec.rs` 的 `init_entry` 增参并写 `parentType`，`project` 投影 `parent_type`。
- [x] 2.3 Implement：`lifecycle.rs` 的 `CreateParts` 增 `parent_type`（`parent_session_id.is_some()` → `Parent`，否则 `Root`，仅本仓内部与 init 条目使用），`write_init_entry` 调 `create_transcripts(session, cwd, context.parent_session_id)`。

## 3. 本仓：fork 落点

- [x] 3.1 Write tests：`fork_session(agent_id: None)` 落 `{project}/{target}.jsonl` 且 init 为 `fork_root`；`fork_session(agent_id: Some(..))` 落 `{project}/{source}/subagents/agent-{target}.jsonl` 且 init 为 `parent`。
- [x] 3.2 Implement：`session/fork.rs` 的 `target_paths` 按 `agent_id.is_some()` 选目录（文件名用目标会话 ID），`register_forked_session` 写 `parent_type`。

## 4. 本仓：转录后端定位与删除

- [x] 4.1 Write tests：`layout` 的 `find_session_agent_file` 两级精确匹配、`session_dir_of` 三种形态、`list_session_ids` 包含子代理会话；`store` 的 `create_transcripts` 按位置落点、老数据可读可续写、删除子/父会话的文件与目录。
- [x] 4.2 Implement：`layout.rs` 的两级扫描与 `list_session_ids`；`store.rs` 的 `locate_or_derive` / `locate_session_for_read` / `locate_session_for_write` / `session_dir_of` 支持 Agent 位置。
- [x] 4.3 Implement：`store/delete.rs` 的两级定位与子会话目录清理；`store/append.rs` 与 `store/fork.rs` 的 `ensure_transcript_file` 调用点适配。

## 5. 本仓：派发层与调用点

- [x] 5.1 Implement：`agent-coordination/src/subagent/execute_inherited.rs` 传 `parent_type: Some(Parent)`；`plugin/codeagent/session_fork.rs` 与 `session_fork_http.rs` 改为 `parent_type: None`。
- [x] 5.2 Update：仓内所有 `create_transcripts` 调用点（含测试 fake）补 `location` 参数。

## 6. 验证与收尾

- [x] 6.1 Verify：`cargo fmt --check`、`cargo check --workspace --all-targets --locked`、`cargo clippy --workspace --all-targets`、`cargo doc --workspace --no-deps` 无新增告警。
- [x] 6.2 Verify：`cargo test -p codeagent-plugin-session-management`（单元 + 集成 + 黑盒）、`cargo test -p codeagent-plugin-agent-coordination`。
- [x] 6.3 Verify：`python -B scripts/check_test_layout.py`、`python -B scripts/check_plugin_boundaries.py`、`python -B scripts/check_ssot_layout.py`。
- [x] 6.4 Review：持久化内容清理审查（临时 patch、测试输出、`tmp/` 残留），确认 `[patch]` 未进提交。

## 7. 验证记录

- 契约仓：`cargo check -p context-management-contracts --all-targets` 通过；改动在本地 worktree
  `feat/session-parent-type` 上单笔提交（只动 `session/session/types.rs` 与
  `transcript/transcript/api.rs`），Core 用临时 `[patch]` 指向它联调。
- 本仓：`cargo check --workspace` 通过；`cargo test -p codeagent-plugin-session-management`
  （657 + 全部测试目标）与 `cargo test -p codeagent-plugin-agent-coordination`（全部）全绿。
- `cargo fmt -p codeagent-plugin-session-management -p codeagent-plugin-agent-coordination --check`、
  `cargo clippy ... --all-targets`（无新增告警）、`cargo doc ... --no-deps`（无新增告警）。
- `python -B scripts/check_test_layout.py`、`check_plugin_boundaries.py`、`check_ssot_layout.py` 通过。
- 已知既有失败（与本变更无关）：`cargo check -p codeagent-sdk --tests` 的
  `clients/agent-client-sdk/rust/tests/runtime.rs:1063` 调用了 `pub(crate)` 的 `Client::call`，
  在未打补丁的 HEAD 上同样失败。
- 待办：契约仓 PR 合入后，Core 把 `Cargo.lock` 的 context-management 契约刷到含该改动的版本
  （仍需先完成 `SessionDirectory` 迁移，即 Core !269）。

## 8. 黑盒与交付

- 黑盒：`apps/server/tests/integration/session_subagent_transcript.rs` 以真实 `LocalService`（生产组合根、真实
  `transcript-jsonl`、真实磁盘）驱动 `POST /api/v2/session` 建父/子会话，断言子代理转录落在
  `{parent}/subagents/agent-{child}.jsonl`、无自己的主文件、会话列表不含子会话、重启后按会话 ID
  恢复、删除父会话后子转录消失。`cargo test -p codeagent-core --test integration session_subagent_transcript::` 通过。
- 交付：契约 PR CodeAgentContracts !80；Core PR !300（单笔提交，基于 `upstream/master`）。
- 合并方式：契约把 `create_transcripts` 改成带 `Option<SessionId>` 参数（契约仓不带实现、Rust 无默认参数），
  属于签名级破坏，**必须与 Core PR 同批合入**；用户已确认两个 PR 一起合。
- 依赖顺序：Core 的锁仍钉 context-management 契约在 `4a5c9a5`；同批合入时需一并把锁刷到含该改动的
  契约版本，而契约 master 上还有未消费的 `SessionDirectory` 迁移（Core !269）——那笔要先进。
- 权限：rit-cac 两个仓都拒绝当前令牌创建分支（pre-receive），两个 PR 均从 `fengzhibin1` 的 fork 发起。

## 9. 同时合入的落地方式

- Core 的 `Cargo.toml` 把 16 个 CodeAgentContracts 包（`context-management-contracts` 及其依赖的
  `core-contracts` / `agent-runtime-contracts` / `model-access-contracts` / `authorization-and-approval-contracts`
  等）统一 `rev` 钉到契约 PR 的提交 `0a1af3c`，`Cargo.lock` 随之刷新。
- 效果：Core PR 自己就能构建，不依赖契约 PR 先合；cargo 能从 `rit-cac` 按需取到该提交（GitCode 含 MR 引用）。
- 收尾：契约 PR 合入后，把 16 处 `rev` 去掉、`cargo update` 一次即可回到「跟随默认分支」。
