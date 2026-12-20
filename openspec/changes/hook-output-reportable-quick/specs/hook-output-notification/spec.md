# hook-output-notification

## ADDED Requirements

### Requirement: `session.hook_output` 只在批次含用户可见事实时发布

`hook-management` SHALL 仅在 Hook 批次存在用户可见事实时发布 `session.hook_output`：阻断（`decision == Deny` 或 `blocking_errors` 非空）、执行失败（`outcome != Success`）、`system_message`、`stop_loop`、`effects.display_content`、改写输入或替换工具输出。`additional_context` / `custom_instructions` 等模型侧上下文 SHALL NOT 作为发布理由。

#### Scenario: 成功批次只携带附加上下文时不发布

- **WHEN** 批次 `outcome == Success`，仅 `additional_contexts` 非空（或 `results` 里仅带 `additional_context` / `custom_instructions`）
- **THEN** 不发布 `session.hook_output`

#### Scenario: 阻断批次仍然发布

- **WHEN** 批次 `decision == Deny` 或 `blocking_errors` 非空
- **THEN** 发布 `session.hook_output`，`blocked` 为 true

#### Scenario: 系统消息仍然发布

- **WHEN** 批次 `results` 里任一条带 `system_message`
- **THEN** 发布 `session.hook_output`

#### Scenario: 静默成功批次不发布

- **WHEN** 批次 `outcome == Success` 且无任何可见事实
- **THEN** 不发布 `session.hook_output`（延续 7236570c 的行为）

## ADDED Requirements

### Requirement: SSE 事件载荷为人类可读文本

`session.hook_execution` 的 `output` SHALL 为原始 stdout+stderr 文本拼接；`session.hook_output` 的 `output` SHALL 为从批次提取的可读文本（system_message > display_content > blocking_errors），两者 SHALL NOT 携带 `HookResult` / `HookBatchResult` 的 JSON 序列化。

#### Scenario: hook_execution 的 output 为文本拼接

- **WHEN** hook 命令产出 stdout 与 stderr
- **THEN** `session.hook_execution` 的 `output` 为两者拼接文本，`stdout` / `stderr` 分列字段照旧

#### Scenario: hook_output 的 output 为可读文本

- **WHEN** SessionStart 批次的某条结果带 `system_message`
- **THEN** `session.hook_output` 的 `output` 为该文本，`source` 为 `"startup"`

### Requirement: hook_output 按事件类型白名单发布

`session.hook_output` SHALL 仅在 `SessionStart` / `Setup` 批次存在可展示内容时发布；其他声明式事件（PreToolUse / PostToolUse / Stop 等）的输出由 `session.hook_execution` 承担，SHALL NOT 发布 `session.hook_output`。

#### Scenario: PreToolUse 批次不发布 hook_output

- **WHEN** PreToolUse 批次带 system_message 或阻断
- **THEN** 不发布 `session.hook_output`

#### Scenario: SessionStart 批次有内容时发布

- **WHEN** SessionStart 批次带 system_message
- **THEN** 发布 `session.hook_output`，`source` 为 `"startup"`

#### Scenario: 非启动事件带 system_message 时发布可读文本

- **WHEN** 任一声明式事件（如 UserPromptSubmit）的批次带 `system_message` 或 `effects.display_content`
- **THEN** 发布 `session.hook_output`，`output` 为该消息的纯文本（不是批次 JSON），`source` 为 `"hook"`

#### Scenario: 非启动事件仅有阻断或失败诊断时不发布

- **WHEN** 任一非 SessionStart/Setup 事件的批次只有阻断、失败或解析错误诊断，无 `system_message` / `display_content`
- **THEN** 不发布 `session.hook_output`（输出由 `session.hook_execution` 承担）

#### Scenario: 阻断在任何事件上都发布

- **WHEN** 任一声明式事件的批次 `decision == Deny` 或 `blocking_errors` 非空
- **THEN** 发布 `session.hook_output`，`output` 为阻断原因纯文本，`blocked` 为 true

#### Scenario: systemMessage 不进模型上下文

- **WHEN** hook 返回 `systemMessage`
- **THEN** 该消息只经 `session.hook_output` 面向用户发布；模型上下文注入仍只走 `additionalContext`