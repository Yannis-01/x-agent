## ADDED Requirements

### Requirement: 成功结束的运行不报告途中的错误

agent-runtime SHALL 只在运行没有成功结束时发布 `session.error`：运行结果为 `Completed` 时
MUST NOT 因为运行记录里保留着途中的错误（例如已被响应式压缩恢复的上下文超限）而发布
`session.error`。失败与中止的运行保持原有行为：有错误信息才发布，优先取最后一个 Loop 错误。

#### Scenario: 恢复成功的超限错误不下发

- **WHEN** 运行途中出现上下文超限，经响应式压缩后重试成功，运行结果为 `Completed`
- **THEN** 只发布 `session.completed{reason=completed}`，不发布 `session.error`

#### Scenario: 失败的运行照常报告

- **WHEN** 运行结果为 `Failed` 且运行记录里有错误
- **THEN** 发布带该错误的 `session.error`，载荷与此前一致（终态错误、不重试）
