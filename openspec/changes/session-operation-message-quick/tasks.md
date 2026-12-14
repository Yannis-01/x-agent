## 1. 操作条目改为顶层 `type=operation`

文件及依据见 design.md 的文件结构表和 Test Design 表。契约仓的改动在 worktree `D:\Files\CodeAgentContracts-worktrees\session-operation-message\CodeAgentContracts`（分支 `feat/session-operation-message`）。

- [x] 1.1 Write tests for 契约（契约仓 `crates/context-management-contracts/tests`）：操作条目的 `type=operation` 与顶层 `subtype` 序列化、缺省字段不写出、`EntryType::from_disk("operation", _)` 判别
- [x] 1.2 Implement 契约：`OperationKind`、`OperationEntry`、`OperationEntryInput`；`TranscriptMessage` / `TranscriptMessageInput` 与 `EntryType` 增加 `Operation`；通过契约仓的格式化与测试
- [x] 1.3 Implement Core 本地契约：`EntryTypeExt` 增加 `operation` 磁盘标签，新增 `OperationEntryInputExt::new` 并导出
- [x] 1.4 Implement 写入：`codec::op_entry` 构造新形态条目；`message_api` 的四个 `plan_*` 按 `is_persist` 收拢区间；`lifecycle::reset_messages` 跟随新签名
- [x] 1.5 Implement 读取：`format::record_kind` 识别 `type=operation`；`replay::parse_op` 同时读新形态与 `op` 对象；`fork_tail_from_compact` 清掉顶层与 `op` 里的区间端点
- [x] 1.6 Write tests for 区间收拢与恢复（`tests/codeagent_session.rs`）：删除跳过多条不持久化消息、替换收拢到持久化区间、区间内无持久化消息时退化为 `insert`、全部不持久化时不写条目、回退锚点取最近持久化消息
- [x] 1.7 Write tests for 重放（`tests/unit/codeagent/transcript_jsonl/replay/tests.rs`）：新形态操作条目与升级前两种形态等价
- [x] 1.8 更新既有落盘断言与磁盘判别表：`tests/codeagent_session.rs`、`tests/session_message_blackbox.rs`、`tests/codeagent_support.rs`、`tests/support/in_memory_backend.rs`、`tests/unit/codeagent/session/codec/tests.rs`
- [x] 1.9 Verify：`cargo test -p codeagent-plugin-session-management`、`cargo check --workspace --all-targets --locked`、rustfmt、clippy `-D warnings`、rustdoc；静态门禁脚本
- [x] 1.10 整理提交：契约仓与 CodeAgentCore 各一个提交，`Cargo.lock` 指向契约分支提交
