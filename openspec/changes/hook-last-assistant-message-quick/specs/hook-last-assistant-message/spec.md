# hook-last-assistant-message

## ADDED Requirements

### Requirement: Stop 系事件 stdin 注入 last_assistant_message

`hook-management` SHALL 在 `Stop` / `StopFailure` / `SubagentStop` 三个事件的 hook stdin 中注入 `last_assistant_message`：值为最后一条 assistant 消息的纯文本（text 块 `\n` 拼接后 trim）；取不到时为 JSON null。

#### Scenario: Stop 带最后 assistant 消息

- **WHEN** 会话最后一条 assistant 消息含 text 块，Stop hook 触发
- **THEN** stdin 的 `last_assistant_message` 为该文本

#### Scenario: StopFailure 带最后 assistant 消息

- **WHEN** Run 以失败结算，会话里已有 assistant 消息
- **THEN** StopFailure 的 stdin 含 `last_assistant_message`

#### Scenario: SubagentStop 带本轮模型输出

- **WHEN** 子代理 loop 的 `BeforeLoopEnd` 触发 SubagentStop
- **THEN** stdin 的 `last_assistant_message` 为 `turn.model_response`；空串时为 null

#### Scenario: 无 assistant 消息时为 null

- **WHEN** 会话里没有 assistant 消息
- **THEN** `last_assistant_message` 为 null，hook 照常执行
