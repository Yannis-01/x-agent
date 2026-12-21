## Why

sddp hook-trace 实测对比 CodeAgentCLI 3.x 与 AgentCore 的 Stop 系事件 stdin：3.x 在 `Stop` / `StopFailure` / `SubagentStop` 三个事件注入 `last_assistant_message`（最后一条 assistant 消息的纯文本），AgentCore 三处均缺失，属 3.x 兼容性完整度缺口。sddp 当前无 hook 消费该字段（非阻塞），但补齐后 Stop 类 hook 无需读取 transcript 即可检查最终响应。

## What Changes

- `SubagentStop`：从 `hook.payload.turn.model_response`（`LoopTurn`，本轮模型输出文本）取值注入。
- `Stop` / `StopFailure`：经 `SessionService.get_session_messages` 从消息列表末尾找最后一条 `Message::Assistant`，提取 `MessageBlock::Text` 用 `\n` 拼接、trim 后注入；读不到时为 JSON null（对齐 3.x 的 `undefined` 语义）。
- 新增 `last_assistant_message` 辅助函数（`plugin/bridge.rs`），复用已有 `last_user_prompt` 的 SessionService 调用模式。

## Capabilities

### New Capabilities

- `hook-last-assistant-message`：Stop 系三个事件的 stdin 注入 `last_assistant_message`。

### Modified Capabilities

无已发布的 openspec/specs 条目。

## Impact

改动位于 `crates/core/plugins/tools-and-extensions/hook-management`（`plugin/bridge.rs` 三处事件构造 + 辅助函数）。不改契约、不改外部契约仓（`LoopTurn.model_response`、`SessionService`、`Message`/`MessageBlock` 均已存在）。
