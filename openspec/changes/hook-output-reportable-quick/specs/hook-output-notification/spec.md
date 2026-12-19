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
