## Purpose

规定权限询问请求在等待回复、被拒绝和被批准始终允许时的行为，使审批插件与权限判断相互独立并具有明确的超时与连带处理规则。

## ADDED Requirements

### Requirement: Approval timeout

审批请求 SHALL 按 design.md D4-1 处理等待超时。

#### Scenario: Timeout unset
- **WHEN** 未配置超时时间，请求长时间没有回复
- **THEN** 请求保持等待状态

#### Scenario: Timeout configured
- **WHEN** 配置了正数超时时间且请求到期
- **THEN** 请求过期，等待方得到等同于拒绝的结果

### Requirement: Reject cascades

拒绝回复 SHALL 按 design.md D4-2 处理同一会话作用域内的其他等待中的请求。

#### Scenario: Timeout streak
- **WHEN** 同一会话连续超时的次数达到 design.md D3-5 规定的阈值
- **THEN** 等待结果附带可能无人值守的提示

#### Scenario: Reject cascades
- **WHEN** 用户拒绝一个等待中的请求
- **THEN** 同一作用域内其他等待中的请求被取消，等待方得到等同于拒绝的结果

#### Scenario: Approve does not cascade
- **WHEN** 用户批准一个等待中的请求
- **THEN** 同一作用域内其他请求保持原有状态

### Requirement: Always allow

始终允许 SHALL 按 design.md D4-3 执行授权方案。

#### Scenario: Always effects
- **WHEN** 用户对请求选择始终允许
- **THEN** 本次请求被批准，并按创建时确定的授权方案执行

#### Scenario: Always grant visible to rules
- **WHEN** 始终允许的授权方案是增加允许规则
- **THEN** 之后对同一调用的规则判断命中该规则

#### Scenario: Effect failure keeps approval
- **WHEN** 授权方案执行失败
- **THEN** 本次批准仍然有效，并标明长期授权没有生效