# 收窄 session.hook_output 的发布条件

## Context

声明式 Hook 批次在 `exec/runner.rs` 归并完成后，`hook_output_reportable(&batch)` 决定是否发布 `session.hook_output`。该谓词当前把 `additional_contexts`、`custom_instructions`、`additional_context` 等**模型侧事实**也算作发布理由；而 `output` 字段是整份 `HookBatchResult` 的 JSON 序列化，TUI 收到后原样展示，导致页面出现内部批次 JSON。

这些模型侧事实在 Core 内已由 `host.deliver`（逐条 `HookResult` 投递给会话）与 `record`（`additional_contexts` 进会话上下文）消费，`session.hook_output` 对它们是重复广播。`session.hook_execution` 承担单条执行的审计通知，不受本 change 影响。

### 横切约定

策略: 自主设计
参考源: `exec/runner.rs::hook_output_reportable` 与 `tests/unit/exec/runner.rs::blocking_and_informative_batches_are_reported`；旧 codeagent `AttachmentMessage.tsx`（`hook_success` 不渲染、`additionalContext` 只送模型）的分层口径。

- 业务代码只改 `crates/core/plugins/tools-and-extensions/hook-management` 的 `exec/runner.rs` 与 `tests/unit/exec/runner.rs`；不改契约、wire DTO 与 sdk-integration。
- 测试放在 crate 的 `tests/`；`src/` 不放内联用例（沿用现有 `#[path]` 挂载）。
- 发布判定是纯函数，不引入日志与状态。

## Goals / Non-Goals

目标：`session.hook_output` 只在批次存在用户可见事实时发布；成功且只携带模型侧上下文（`additionalContext` / `customInstructions`）的批次不再发布。

边界：不改 `HookOutputPayload` 形状（`output` 仍为批次 JSON，避免破坏现有消费方与读侧适配）；不改变 `session.hook_execution` 的发布；不调整 `statusline` 的独立消费路径；不处理 TUI 侧渲染（另仓职责）。

## Decisions

### 文件结构

路径缩写仅用于本表：H=`crates/core/plugins/tools-and-extensions/hook-management`。

| 文件 | 职责 | 依据 | 归属任务 |
|---|---|---|---|
| H/src/exec/runner.rs | 收窄 `hook_output_reportable`，只认用户可见事实 | D1 | 1.2 |
| H/tests/unit/exec/runner.rs | 覆盖静默上下文不发布、阻断/失败/消息/stop_loop/display_content 仍发布 | D1、D2 | 1.1 |

### D1. 发布理由只认用户可见事实

`hook_output_reportable` 的分支收敛为：

```text
batch.decision.is_some()
    || !batch.blocking_errors.is_empty()
    || batch.outcome != HookOutcome::Success
    || batch.stop_loop
    || batch.updated_input.is_some()
    || batch.updated_tool_output.is_some()
    || batch.updated_mcp_tool_output.is_some()
    || batch.results.iter().any(|result| {
        !result.succeeded
            || result.reason.is_some()
            || result.system_message.is_some()
            || result.effects.display_content.is_some()
    })
```

移除的三项：`!batch.additional_contexts.is_empty()`、`result.additional_context.is_some()`、`result.custom_instructions.is_some()`。它们是模型侧通道（已由 `host.deliver` / `record` 消费），不是用户可见输出；Claude 风格 hook 的纯文本 stdout 会稳定产生 `additional_context`，保留该项会让"成功即发布"重新出现。

`updated_input` / `updated_tool_output` / `updated_mcp_tool_output` / `result.reason` 保留：改写输入与替换工具输出是调用方可感知的行为变更，阻断 reason 与 `blocking_errors` 对应，均属用户可见事实。

### D2. 测试口径

单测直接断言谓词，延续 `7236570c` 的 `silent_success_is_not_reported_as_hook_output` / `blocking_and_informative_batches_are_reported` 结构：

- 不发布：带 `additional_contexts` 的成功批次；`results` 里带 `additional_context` / `custom_instructions` 的成功批次。
- 发布：`decision == Deny`、`blocking_errors` 非空、`outcome == Failed`、`system_message`、`stop_loop`、`effects.display_content`、`updated_input`（各一条）。

## Risks / Trade-offs

- 依赖 `session.hook_output` 接收"成功但带 additionalContext"批次的客户端不再收到该事件；这类客户端应改用 `session.hook_execution` 或模型侧上下文通道，旧 codeagent 也没有等价的用户可见事件。
- `HookOutputPayload.output` 仍是批次 JSON，泄漏内部结构的问题本 change 不解决（见 Non-Goals），后续可单独调整载荷形状。

## Migration Plan

一次性合入；无数据迁移。`HookOutputPayload` 形状不变，现有消费方无需改动。

## Open Questions

无。

## 2. 对齐 CodeAgentCLI 的 SSE 事件语义

### 2.1 `session.hook_output` 的触发范围（事件类型白名单）

对齐 3.x：`session.hook_output` 不对所有声明式事件发射，只在 `SessionStart` / `Setup` 批次有可展示内容时发射；PreToolUse / PostToolUse / Stop 等的输出由 `session.hook_execution` 承担。Core 的 statusline 走 session-statusline 插件的独立 HTTP 路径，不经通用批次路径，不受影响。

判定函数：

```text
hook_output_reportable_for_sse(hook_name, batch) =
    matches!(hook_name, "SessionStart" | "Setup") && hook_output_reportable(batch)
```

### 2.2 `session.hook_output` 的 `source` 语义化

`source` 从声明式事件名改为语义化来源标识：`SessionStart` / `Setup` → `"startup"`，其余（防御性）→ `"hook"`。`HookOutputPayload` 字段类型不变。

### 2.3 `session.hook_output` 的 `output` 改为可读文本

从批次中提取人类可读文本，优先级：`system_message` > `effects.display_content` > `blocking_errors` 拼接。不再序列化整份 `HookBatchResult`。

### 2.4 `session.hook_execution` 的 `output` 改为 stdout+stderr 文本

`emit_hook_execution` 的 `output` 从 `serde_json::to_string(&result)` 改为原始 stdout+stderr 文本拼接（`HookExecutionPayload` 字段类型不变，`stdout` / `stderr` 字段照旧分列）。

### 2.5 用户可见消息通道不按事件类型收口（修订 2.1）

验证中发现 2.1 的纯事件白名单会砍断 `systemMessage` 的用户可见出口：3.x 由 `hook_system_message` typed attachment 承接该通道，Core 的 TUI 无等价物，`HookExecutionPayload` 也没有 `system_message` 字段。因此 `hook_output_reportable_for_sse` 改为**用户可见事实与事件类型无关**：批次带 `system_message` / `effects.display_content`（hook 面向用户的显式消息）或阻断（Deny / blocking_errors，用户必须看到为什么被拦）时**任何事件**都发布，`output` 为纯文本（`system_message` > `display_content` > `blocking_errors` 拼接），不会喷 JSON；仅执行失败/解析错误诊断时按 SessionStart/Setup 白名单（3.x 走 debug 日志，非启动事件不发布）。`systemMessage` 是 UI 消息，与旧 codeagent/3.x 一致**不进模型上下文**（模型侧通道是 `additionalContext`，走 `HookContextQueue`）。

实测（headless 事件账本）：UserPromptSubmit 带 systemMessage → `{"source":"hook","output":"hello from UserPromptSubmit hook"}`；阻断 → `{"output":"blocked by verify hook","blocked":true}`；parse 失败诊断 → 不发布；`additionalContexts`/`target_invocation_id`/`blockingErrors` 等 JSON 标记 0 次。
