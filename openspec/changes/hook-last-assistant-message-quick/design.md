# Stop 系 Hook 事件注入 last_assistant_message

## Context

3.x 在 `Stop` / `StopFailure` / `SubagentStop` 三个事件的 stdin 注入 `last_assistant_message`（最后一条 assistant 消息的纯文本，`extractTextContent` 提取 text 块 `\n` 拼接后 trim，空则 undefined）。AgentCore 三处事件构造均在 `plugin/bridge.rs`，当前均未注入该字段。

### 横切约定

策略: 自主设计
参考源: `bridge.rs::last_user_prompt`（SessionService 调用模式）；3.x `event-dispatchers.ts:384-470` 的取值语义（已由实测文档确认，无需访问 3.x 源码）。

- 业务代码只改 `crates/core/plugins/tools-and-extensions/hook-management`；不改契约与外部契约仓。
- 测试放在 crate 的 `tests/`；`src/` 不放内联用例。
- 日志只记固定文案，不记消息内容。

## Goals / Non-Goals

目标：三个 Stop 系事件的 stdin 带上 `last_assistant_message`，取值语义对齐 3.x。

边界：不改 Stop 系事件的其他字段；不改 `hook_output` / `hook_execution` SSE 事件；不新增读取 transcript 文件的路径。

## Decisions

### 文件结构

路径缩写仅用于本表：H=`crates/core/plugins/tools-and-extensions/hook-management`。

| 文件 | 职责 | 依据 | 归属任务 |
|---|---|---|---|
| H/src/plugin/bridge.rs | `last_assistant_message` 辅助函数；三处事件注入 | D1、D2 | 1.2 |
| H/tests/hooks.rs 或既有 Stop 系集成测试 | 断言 stdin 含字段 | D3 | 1.1 |

### D1. SubagentStop 直接读 LoopTurn

`hook.payload.turn.model_response: String` 即本轮模型输出文本，`BeforeLoopEnd` 时 turn 是最后一轮，语义正确。空串输出 `null`（对齐 3.x `|| undefined`）。

### D2. Stop / StopFailure 经 SessionService

`LoopContinuationInput.turn` 是 `TurnSummary`，不含 `model_response`，须经 `SessionService.get_session_messages` 取消息视图，从末尾找 `Message::Assistant`，`MessageBlock::Text` 用 `\n` 拼接、trim，空则 `None`。复用 `register` 已接收的 `sessions` 句柄，在 listener 闭包创建前捕获。服务缺席或读取失败降级为 null，不阻断 hook。

### D3. 测试口径

集成测试用既有 `mount` + `Host` 夹具：向 SessionService 写入 assistant 消息后触发 Stop，断言 hook 收到的 stdin 含 `last_assistant_message`；StopFailure 同理；SubagentStop 走 LoopLifecycle 载荷断言。无 assistant 消息时字段为 null。

## Risks / Trade-offs

- Stop 时多一次 `get_session_messages` 调用：Stop 每轮一次，且 `last_user_prompt` 已有同模式调用，开销可接受。
- 会话关闭后读取失败：降级 null，不阻断。

## Migration Plan

一次性合入；无数据迁移。字段只增不改，旧 hook 不受影响。

## Open Questions

无。
