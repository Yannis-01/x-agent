## Purpose

把 Profile 中的 `feature_flags` 映射作为远程配置覆写接入求值链，并经授权的 Profile 运维接口热更新与持久保留。

## ADDED Requirements

### Requirement: 热更新整表替换
授权的 Profile 更新显式提交 `feature_flags` 时，系统 SHALL 用提交的映射替换整张映射；提交空映射即清除全部远程覆写。

#### Scenario: 提交新映射
- **WHEN** 更新提交 `flag: true` 并确认
- **THEN** 该键评估为 true 且来源为远程覆写，其他原有键不再生效

#### Scenario: 提交空映射
- **WHEN** 更新提交空映射并确认
- **THEN** 所有远程覆写被清除，评估回到其余来源

### Requirement: 跨重启保留
已确认接受的映射 SHALL 在服务重启后保留，启动配置不得把它当作非法覆盖拒绝。

#### Scenario: 重启后评估
- **WHEN** 服务以原始启动配置重启
- **THEN** 先前接受的映射仍然生效

### Requirement: 状态响应
Profile 状态响应 SHALL 携带当前生效的 `feature_flags` 映射，缺省为空映射。

#### Scenario: 读取状态
- **WHEN** 授权客户端读取 Profile 状态
- **THEN** 响应中的映射与当前生效值一致
