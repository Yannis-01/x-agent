## Why

v2 转录里，替换、插入、删除、回退四种编辑各写一条操作条目。操作条目现在写成 `type=system` 加 `subtype=v2op`，载荷塞进顶层 `op` 对象：

```json
{"type":"system","subtype":"v2op","op":{"kind":"replace","from":"…","to":"…","with":[…]}}
```

这带来两个问题：

1. **操作不是一等条目。** 会话消息已经按顶层 `type` 区分（`user`/`assistant`/`tool`/`system`/`attachment`/`extension`），操作却借用 `system` 再加一个保留 `subtype` 来伪装，读侧要在分类之前先特判 `v2op`，写侧要把载荷塞进 `op`。操作种类也藏在 `op.kind` 里，而不是条目顶层的 `subtype`。
2. **操作的持久化语义没有显式表达。** 操作是否落盘取决于区间里有没有持久化消息，但这个规则散落在 `persisted_bounds` / `next_persisted` / `inline_entries` 三个辅助函数里，没有一条「操作的 `is_persist`」这样的统一说法。内存视图与落盘转录本来就可能不一致（`is_persist == false` 的消息只在内存里），操作必须按同一规则收拢区间。

## What Changes

契约仓（CodeAgentContracts，分支 `feat/session-operation-message`）：

- 转录条目顶层 `type` 增加 `operation`；`EntryType` 增加 `Operation`，磁盘判别为 `("operation", _)`。
- 新增 `OperationKind`（`insert` / `delete` / `replace` / `rewind` / `compact`）。
- 新增 `OperationEntry` / `OperationEntryInput`：`subtype` 是操作种类，`from` / `to` 是持久化区间的起止消息 uuid，`anchor` 是持久化锚点消息的 uuid，`with` 是持久化的替换或插入消息。
- `TranscriptMessage` / `TranscriptMessageInput` 增加 `Operation` 变体。

CodeAgentCore（分支 `dsh-f7cb4eb0-b759`）：

- `crates/core/contracts/context-management-contracts`：`EntryTypeExt` 增加 `operation` 磁盘标签；新增 `OperationEntryInputExt::new`。
- context-management（session-management）：
  - `codec::op_entry` 改为构造 `type=operation` 的操作条目，操作种类写在顶层 `subtype`。
  - `message_api` 的四个写入计划按 `is_persist` 收拢区间：区间内没有持久化消息、替换的新消息也都不持久化时不写操作条目。
  - `transcript_jsonl::format::record_kind` 把 `type=operation` 归为操作条目，并保留 `type=op` 与 `system`+`v2op` 两种升级前写法的读取兼容。
  - `transcript_jsonl::replay::parse_op` 读取新形态（顶层 `subtype` 与载荷），同时兼容 `op` 对象；`fork_tail_from_compact` 同时清掉顶层与 `op` 里的区间端点。

## Capabilities

### New Capabilities

- `session-operation-message`：编辑操作是顶层 `type=operation` 的一等转录条目，操作种类写在 `subtype`，落盘区间按 `is_persist` 收拢。

### Modified Capabilities

无已发布的 openspec/specs 条目。

## Impact

- **涉及两个仓库。** 契约仓改动先在本地 worktree 落地，CodeAgentCore 的 `Cargo.lock` 指向契约分支提交；契约合入默认分支后执行 `cargo update`。
- **落盘格式变化。** 操作条目从 `type=system` + `subtype=v2op` + `op{…}` 改为 `type=operation` + `subtype=<kind>` + 顶层载荷。升级前写出的两种操作条目的转录照常读取。
- **行为不变。** 内存视图与落盘转录的差异规则不变：`is_persist == false` 的消息只留在内存里；编辑操作不改写旧条目，只追加一条操作条目。
- **测试。** 各 crate 的 `tests/` 目录；提交前执行 rustfmt、rustdoc、clippy 与 `cargo check --workspace --all-targets --locked`。
