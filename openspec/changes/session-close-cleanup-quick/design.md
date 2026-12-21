## Context

基线上若干 session-management 组件已有 `SessionClosedEvent` 清理（如 `context-prompt`、`context-attachments`、`context-history-prune`、`session-media`），但审计发现仍有会话键状态未在关闭时释放。删除未打开的会话不会发 `closed`，只发 `session/next/deleted`，因此每个清理监听都要成对覆盖 `SessionClosedEvent` 与 `SessionDeletedEvent`。

### 横切约定

只修改 `crates/core/plugins/context-management/session-management/` 下的文件；不改契约仓类型、不改事件形状、不改磁盘格式。日志与错误语义保持不变。新增中文解释性注释。清理入口统一命名为 `forget_session(&SessionId)`，先关闭再删除也幂等。

## Goals / Non-Goals

目标：`session/next/closed` 与 `session/next/deleted` 到达后，对应会话在各组件内存表里的条目被移除；已删除但未打开的会话同样被清理。

非目标：不改会话持久化文件内容；不改 `memory-management` 已有清理；不改事件发布时序；不改跨进程共享的回执表语义（`JsonlStore` 的 receipts 与 deleted 墓碑保留）。

## Decisions

### 文件结构

| 文件 | 职责 | 依据 |
|---|---|---|
| crates/core/plugins/context-management/session-management/src/codeagent/context_persist/persist.rs | 新增 `forget_session` 删除 `states` 条目 | specs/session-lifecycle/spec.md |
| crates/core/plugins/context-management/session-management/src/plugin/codeagent/context_persist.rs | 订阅 closed/deleted 调用清理 | 同上 |
| crates/core/plugins/context-management/session-management/src/codeagent/session_history/session_history.rs | 新增 `forget_session` 删除 effects/checkpoints；`SessionHistory` 改为可克隆共享？否，仅加方法 | 同上 |
| crates/core/plugins/context-management/session-management/src/plugin/codeagent/session_history.rs | 持有 `Arc<SessionHistory>` 并订阅 closed/deleted | 同上 |
| crates/core/plugins/context-management/session-management/src/codeagent/session_revert/session_revert.rs | 新增 `forget_session` 删除 locks/pending | 同上 |
| crates/core/plugins/context-management/session-management/src/plugin/codeagent/session_revert.rs | 订阅 closed/deleted 调用清理 | 同上 |
| crates/core/plugins/context-management/session-management/src/codeagent/context_btw/runner.rs | 新增 `forget_session` 清缓存 | 同上 |
| crates/core/plugins/context-management/session-management/src/plugin/codeagent/context_btw.rs | 订阅 closed/deleted 调用清理 | 同上 |
| crates/core/plugins/context-management/session-management/src/codeagent/context/mod.rs | `unregister_session` 一并清 system prompt 覆盖与 tool phase | 同上 |
| crates/core/plugins/context-management/session-management/src/plugin/codeagent/context.rs | 追加 deleted 事件监听 | 同上 |
| crates/core/plugins/context-management/session-management/src/plugin/codeagent/session_meta.rs | 事实索引增加删除并在 closed/deleted 清理 | 同上 |
| crates/core/plugins/context-management/session-management/src/codeagent/session_meta_title/session_meta_title.rs | 新增 `forget_session` 清退避表 | 同上 |
| crates/core/plugins/context-management/session-management/src/plugin/codeagent/session_meta_title.rs | 订阅 closed/deleted 调用清理 | 同上 |
| crates/core/plugins/context-management/session-management/src/plugin/codeagent/session_meta_cwd.rs | 追加 closed 监听（已有 deleted） | 同上 |
| crates/core/plugins/context-management/session-management/src/plugin/codeagent/session_meta_gitbranch.rs | 追加 closed 监听（已有 deleted） | 同上 |
| crates/core/plugins/context-management/session-management/src/codeagent/compact_range/state.rs | 新增删除墓碑清理 | 同上 |
| crates/core/plugins/context-management/session-management/src/plugin/codeagent/compact_range.rs | 订阅 deleted 清理墓碑 | 同上 |
| crates/core/plugins/context-management/session-management/src/codeagent/transcript/transcript.rs | 新增 `forget_session` 清 selections/incomplete_imports/init_locks/import_locks/pending | 同上 |
| crates/core/plugins/context-management/session-management/src/plugin/codeagent/transcript.rs | 订阅 closed/deleted 调用清理 | 同上 |
| crates/core/plugins/context-management/session-management/src/codeagent/transcript_jsonl/store.rs | 新增 `forget_session`：排空该会话队列后移除 sessions/path_cache/relocate_locks/operation_locks 并失效读取缓存 | 同上 |
| crates/core/plugins/context-management/session-management/src/plugin/codeagent/transcript_jsonl.rs | 订阅 closed/deleted 调用清理 | 同上 |

### 清理语义

- 成对订阅：所有新增清理同时监听 `SessionClosedEvent` 与 `SessionDeletedEvent`，重复事件幂等。
- `Context::unregister_session` 是关闭/删除的主入口，额外清除 `system_prompts` 与 `tool_phase`，避免同一会话 ID 重开沿用旧系统提示或残留工具阶段。
- `JsonlStore::forget_session` 先尝试 `flush_queues` 再移除登记，防止未落盘条目因写侧初始化状态丢失；`receipts`（跨代次幂等回执）与 `deleted` 栅栏集合保留。
- `compact_range` 关闭时保留 tombstone 阻止旧请求写回，删除时移除该会话的 tombstone；closed 后再 deleted 由 `forget` 清理。

## Test Design

| 场景 | 输入及字面量期望 | 测试 |
|---|---|---|
| context-persist 清理 | 写入 states 后 `forget_session`，`snapshot_state` 不含历史 seen（seen_ids 为空） | context_persist::persist::forget_session_drops_replacement_state |
| session-history 清理 | 记录 effect 与 checkpoint 后 `forget_session`，`get_effects` 为空且回退报告无 checkpoint | integration::codeagent_session_history::forget_session_clears_memory_effects_and_checkpoints |
| session-revert 清理 | 记录 pending 后 `forget_session`，`pending_revert` 返回 `None` | 现有 session_revert 测试或新增 |
| context 清理 | 会话写系统提示覆盖并关闭，重开后取不到旧覆盖 | codeagent_context 会话测试 |
| facts 索引清理 | 创建事件登记后 `remove`，tags 为空 | plugin::session_meta::remove_clears_session_facts |
| 标题退避清理 | 失败退避后 `forget_session`，`in_retry_backoff` 为假 | session_meta_title 单元测试 |
| 转录层清理 | 选型表登记后 `forget_session`，selected_index 为 None，锁表清空 | transcript 单元/集成测试 |
| JSONL 清理 | 打开会话后 `forget_session`，sessions/path_cache 为空，下一次写入仍成功 | transcript_jsonl 集成测试 |
| 事件接线（deleted 未打开） | 挂载插件后直接 emit `SessionDeletedEvent`，对应状态被清 | 各插件测试或单元验证 |

## Validation

`cargo fmt --all --check`、`cargo check -p codeagent-plugin-session-management --all-targets --locked`、`cargo test -p codeagent-plugin-session-management`、`cargo clippy -p codeagent-plugin-session-management --all-targets -- -D warnings`、`cargo doc -p codeagent-plugin-session-management --no-deps`。若工作区其他 crate 依赖受影响，额外运行 `cargo check --workspace --all-targets --locked`。
