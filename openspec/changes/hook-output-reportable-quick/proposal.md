## Why

声明式 Hook 批次完成后，`hook-management` 只要批次里存在任何"非默认字段"就发布 `session.hook_output`，且把整份归并后的 `HookBatchResult` 序列化进 `output`。7236570c 只过滤了完全静默的成功批次（无 hook 匹配、仅 allow），但成功批次只要带 `additionalContext` / `customInstructions` 等**模型侧事实**仍会发布。TUI 收到后把 `output` 当文本原样渲染，于是页面上出现大段内部批次 JSON。

对照旧 codeagent 的实现：`additionalContext` 只包 `<system-reminder>` 送模型，从不产生用户可见消息；`hook_success` 在 TUI 渲染为空。本仓里这些事实已由 `host.deliver` / `record` 投递给会话与模型，再对外广播一份内部批次 JSON 属于重复发布且泄漏内部结构。

## What Changes

- 收窄 `hook_output_reportable`：只有存在**用户可见事实**时才发布 `session.hook_output`——阻断（`decision == Deny` 或 `blocking_errors` 非空）、执行失败（`outcome != Success`）、`system_message`、`stop_loop`、`effects.display_content`。`additional_context` / `custom_instructions` 不再作为发布理由。
- 保持其余行为不变：载荷形状、`succeeded` / `command` / `blocked` 的派生、`session.hook_execution` 事件、`statusline` 消费路径均不受影响。

## Capabilities

### New Capabilities

- `hook-output-notification`：`session.hook_output` 只在批次含用户可见事实时发布。

### Modified Capabilities

无已发布的 openspec/specs 条目。

## Impact

改动位于 `crates/core/plugins/tools-and-extensions/hook-management`（`exec/runner.rs` 的 `hook_output_reportable` 及 `tests/unit/exec/runner.rs`）。不改契约（`HookOutputPayload`）、wire DTO、sdk-integration 适配器与外部契约仓。

## 2. 对齐 CodeAgentCLI 的 SSE 事件语义

`session.hook_output` 的触发范围、`source`、`output` 与 `session.hook_execution` 的 `output` 对齐 3.x 约定：`hook_output` 仅在 SessionStart/Setup 批次有可展示内容时发布且载荷为可读文本；`hook_execution.output` 为 stdout+stderr 文本拼接，不再序列化内部结构。
