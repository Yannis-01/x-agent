## Context

需求见 `proposal.md`。本 change 同时修改契约仓和 CodeAgentCore，契约先行，CodeAgentCore 跟随新结构。

### 现状要点

- 转录条目按顶层 `type` 区分：`user` / `assistant` / `tool` / `system` / `attachment` / `extension`；`system` 再用顶层 `subtype` 区分 `init`、`compact_boundary`、`revert_boundary` 与普通系统消息。
- v2 编辑操作写成 `type=system`、`subtype=v2op` 的条目，载荷放在顶层 `op` 对象里：`{"kind":"replace","from":…,"to":…,"with":[…]}`。`transcript_jsonl::format::record_kind` 在调用契约判别之前先特判 `("op", _)` 与 `("system", Some("v2op"))`。
- 写入在 `session-management/src/codeagent/session/message_api.rs` 的四个 `plan_*` 里：`persisted_bounds` 取区间内第一条与最后一条 `is_persist` 消息的 uuid；`next_persisted` 取锚点起第一条持久化消息；`inline_entries` 只序列化 `is_persist` 的新消息。
- 读取在 `transcript_jsonl/replay.rs`：`parse_op` 从 `op` 对象读 `kind`/`from`/`to`/`anchor`/`with`，`apply_op` 按 uuid 定位区间与锚点。
- 会话消息（`Message`）已经是按类型区分的枚举，但操作不是会话消息：它只改视图，不进入 `messages()` 的返回。

### 横切约定

策略: 自主设计
参考源: 无；行为依据是本 change 的规格与用户确认的持久化规则。

- 契约仓的改动在 worktree `D:\Files\CodeAgentContracts-worktrees\session-operation-message\CodeAgentContracts`（分支 `feat/session-operation-message`）。
- CodeAgentCore 的改动在 worktree `.agents/worktrees/dsh-f7cb4eb0-b759`。本机联调通过进程级 git `url.<本地路径>.insteadOf` 配置把契约仓库地址重定向到契约 worktree，`Cargo.lock` 记录契约分支提交。
- 不修改 Cordis 的实现；业务调用使用 `get` 返回的 `ServiceRef` 和 `call`。
- 旧转录只做读取兼容，不做迁移：升级前写出的 `type=op` 与 `type=system`+`subtype=v2op` 两种操作条目照常重放。
- 测试放在各 crate 的 `tests/` 目录；数字字面量带类型后缀；提交前执行 rustfmt、rustdoc 和 clippy 检查。

### 知识路由

tags: []
routed_skills: []

本机没有安装 RustBot pack（`tools/rustbot-pack/dispatch`）和 `rb-knowledge-routing`，本次不做知识路由。

## Goals / Non-Goals

**Goals:**

- 编辑操作成为顶层 `type=operation` 的转录条目，操作种类写在顶层 `subtype`。
- 操作的持久化规则显式化：区间按 `is_persist` 收拢；区间内没有持久化消息、替换的新消息也都不持久化时不写操作条目。
- 读取侧同时兼容新形态与两种升级前形态。

**Non-Goals:**

- 不把操作放进会话消息视图：`messages()` 仍只返回会话消息。
- 不迁移旧转录：只为旧操作条目保留读取兼容。
- 不修改 `is_persist` / `is_mute` 的既有语义，也不修改事件发布规则。

## Decisions

### D1 操作是顶层 `type=operation` 的条目

`type` 取 `operation`，`subtype` 取操作种类：

```json
{
  "type": "operation",
  "subtype": "replace",
  "uuid": "…",
  "timestamp": "…",
  "from": "<持久化区间起点消息 uuid>",
  "to": "<持久化区间终点消息 uuid>",
  "with": [<持久化的替换消息条目>]
}
```

- `insert`：只有 `anchor` 与 `with`。`anchor` 是锚点处第一条持久化消息（末尾时省略，表示追加）。
- `delete`：只有 `from` / `to`。
- `replace`：`from` / `to` / `with`。
- `rewind`：只有 `anchor`。`anchor` 是回退点起第一条持久化消息；清空视图时省略。
- `compact`：与 `replace` 相同，只是操作种类是 `compact`，供 `post_compact_only` / `keep_pre_compact` 使用。

契约新增 `OperationKind`、`OperationEntry`、`OperationEntryInput`，并把 `Operation` 加进 `TranscriptMessage` / `TranscriptMessageInput` 与 `EntryType`。`OperationEntryInput` 的 `from` / `to` / `anchor` / `with` 在缺省时不序列化，避免写出 `null` 键。

### D2 操作的持久化按 `is_persist` 收拢

操作的落盘区间不是内存里的完整区间，而是其中 `is_persist` 消息构成的区间：

- `delete` / `replace`：区间取 `[start, end]` 内第一条与最后一条持久化消息的 uuid。区间内没有持久化消息时，`delete` 不写条目；`replace` 退化为 `insert`，锚点是区间之后第一条持久化消息（没有则追加）。
- `insert`：`anchor` 取插入点起第一条持久化消息；没有持久化新消息时不写条目。
- `rewind`：`anchor` 取回退点起第一条持久化消息；回退点及其之后没有持久化消息时不写条目。清空视图（锚点为 `None`）时写一条不带 `anchor` 的 `rewind`。
- 替换或插入的新消息只序列化 `is_persist == true` 的那些。

因此内存视图与落盘转录可以不一致，重放后仍得到同一份可见历史：不持久化的消息在两侧都不出现，持久化消息的相对顺序与成员一致。

### D3 读取同时兼容三种形态

`record_kind` 把 `type=operation` 归为操作条目；`type=op` 与 `system`+`v2op` 仍归为操作条目。`parse_op` 优先按新形态读取顶层 `subtype` 与 `from` / `to` / `anchor` / `with`；`subtype` 不是已知操作种类时回退到 `op` 对象里的 `kind` 与载荷。未知操作种类仍记一条诊断并跳过该条目。

`fork_tail_from_compact` 复制压缩边界片段时，同时清掉顶层与 `op` 对象里的 `from` / `to`：这些端点指向源会话里被压缩掉的记录，新转录没有对应条目。

### D4 事务边界不变

写入流程（取写锁 → 修订仲裁 → 计划 → 持久化 → 应用视图 → 发布事件）不变。操作条目仍是本次写入唯一要持久化的条目（追加除外）；持久化失败时视图不变，不发布消息事件。

## 文件结构

| 仓库 | 文件 | 改动 |
| --- | --- | --- |
| CodeAgentContracts | `crates/context-management-contracts/src/transcript/transcript/types.rs` | `OperationKind`、`OperationEntry`、`OperationEntryInput`；`TranscriptMessage(Input)` 与 `EntryType` 增加 `Operation` |
| CodeAgentCore | `crates/core/contracts/context-management-contracts/src/transcript/transcript_ext.rs` | `EntryTypeExt` 增加 `operation` 磁盘标签；`OperationEntryInputExt::new` |
| CodeAgentCore | `crates/core/contracts/context-management-contracts/src/transcript/mod.rs` | 导出 `OperationEntryInputExt` |
| CodeAgentCore | `session-management/src/codeagent/session/codec.rs` | `op_entry` 构造 `type=operation` 条目 |
| CodeAgentCore | `session-management/src/codeagent/session/message_api.rs` | 四个 `plan_*` 按 `is_persist` 收拢区间 |
| CodeAgentCore | `session-management/src/codeagent/session/lifecycle.rs` | `reset_messages` 的清空操作改用新 `op_entry` |
| CodeAgentCore | `session-management/src/codeagent/transcript_jsonl/format.rs` | `record_kind` 识别 `type=operation` |
| CodeAgentCore | `session-management/src/codeagent/transcript_jsonl/replay.rs` | `parse_op` 兼容新形态；`fork_tail_from_compact` 清顶层区间端点 |
| CodeAgentCore | `session-management/tests/` | 落盘形状、区间收拢、重放与恢复的回归测试 |

## Test Design

| 用例 | 验证点 |
| --- | --- |
| `operation_entry_carries_its_kind_and_persisted_range` | 操作条目序列化为 `type=operation` + 顶层 `subtype` / `from` / `to`，缺省字段不写出 |
| `operation_entries_apply_their_persisted_range` | 重放把 `type=operation` 的 `delete` 应用到持久化区间 |
| `delete_persists_only_the_range_between_persistent_messages` | 内存删 A B C、落盘 `delete(A C)`，重开后视图为空 |
| `replace_narrows_its_persisted_range_to_persistent_messages` | 替换区间收拢到 B C，重开后仍是同一份视图 |
| `replace_without_a_persisted_range_still_persists_its_new_messages` | 区间内没有持久化消息时退化为 `insert`，新消息照常落盘 |
| `operations_over_only_non_persistent_messages_are_not_persisted` | 只有不持久化消息时不写操作条目 |
| `rewind_persists_the_nearest_persistent_anchor` | 回退锚点取最近一条持久化消息 |
| `compacted_source_forks_from_the_compact_boundary_and_keeps_the_summary` | 压缩边界片段复制时清掉区间端点，摘要仍在 |
