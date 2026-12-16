## 1. 转录条目改为消息协议形态

文件与依据见 design.md 的「文件结构」与「Test Design」表。

- [x] 1.1 Write tests for 编码与读取形状（`tests/unit/codeagent/session/codec/tests.rs`）：用户提示字符串/数组 `content`、工具结果并入 `type=user`、助手消息 `role` + `type=message` + 蛇形 `usage`、附件内层 `message`、system 信封只有块判别变化、旧 `part_type` 与 `type=tool` 不再识别
- [x] 1.2 Implement 编码与读取：`codec::encode_transcript_message` 按变体产出新形态；`project` / `conversation_from_disk` / `provider_from_disk` / `parse_blocks` 按新形态读取；`is_user_prompt` 判定写入 `isUserPrompt`
- [x] 1.3 Implement 通用字段与写入路径：`transcript::entry_value` 转调编码；`append_entry` 与 `with_entry_envelope` 补 `sessionId` / `version`；`message_api::inline_entries` 改走同一条编码并补 `sessionId`
- [x] 1.4 Implement 其余读取点：`lite.rs` 首条提示按新形态取文本；`replay.rs` 内联条目校验去掉 `tool`、附件改看 `message.type`；契约 `EntryType::from_disk` 去掉 `tool` 标签
- [x] 1.5 Implement 格式版本并入首条条目：删除版本头行；写入侧在空文件的第一条条目补 `format`，branch 基线指针自带 `format`，clone 与子代理第一条条目同样带上；读取侧从首条条目取格式版本，非空文件缺字段按不支持的格式拒绝；分支指针不占修订号
- [x] 1.6 Implement 助手消息的模型标识：agent-runtime 把产出回复的 `providerId` / `modelId` 写进助手消息扩展元数据；编码时搬进 `message.providerId` / `message.modelId`，其余扩展属性收进 `message.metadata`；读取时收回消息头元数据
- [x] 1.7 更新既有落盘断言与夹具：格式版本、附件内层 `message`、助手模型标识、`isUserPrompt`；`tests/codeagent_transcript_jsonl.rs`、`tests/codeagent_transcript.rs`、`tests/codeagent_session.rs`、`tests/codeagent_session_fork.rs`、`tests/codeagent_support.rs`、`tests/session_message_blackbox.rs`、`tests/session_attachment_blackbox.rs`、`tests/codeagent_message_meta.rs`、`tests/plugin/**`、`tests/support/in_memory_backend.rs`、`tests/unit/**`、`crates/core/contracts/context-management-contracts/tests/transcript_ext.rs`、`crates/core/bootstrap/tests/session_attachment_injection.rs`
- [x] 1.8 Write tests for 黑盒形状：`tests/session_message_blackbox.rs` 断言真实会话文件每行都有 `sessionId` / `version`、首条条目声明 `format`，用户提示带 `isUserPrompt`，没有 `type=tool` 行，重启后视图逐条不变
- [x] 1.9 Verify：`cargo test -p codeagent-plugin-session-management`、`cargo test -p context-management-contracts@0.1.0`、`cargo test -p core-bootstrap --test session_attachment_injection`、`cargo check --workspace --all-targets --locked`、rustfmt、clippy、rustdoc、`python -B scripts/check_test_layout.py`、`python -B scripts/check_plugin_boundaries.py`
- [x] 1.10 整理提交：单个提交，标题 `[Feature] 转录消息改为消息协议形态`
