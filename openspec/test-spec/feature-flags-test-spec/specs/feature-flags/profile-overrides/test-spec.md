# 测试规格 · Profile 覆写

来源为 `feature-flags-p1/specs/feature-flags/profile-overrides/spec.md`。

## 被测单元清单

- Profile 整表合并（集合）覆盖热更新替换与清除。
- Profile 快照（状态机）覆盖跨重启恢复及读取状态。

## 测试因子表

| 被测单元 | 因子 | 取值 | 方法论 |
| --- | --- | --- | --- |
| Profile 整表合并 | 待提交映射 | 两个键、一个键、空映射 | 边界值 |
| Profile 快照 | 数据状态 | 初始快照、确认后、带原启动配置重启 | 状态迁移 |

## 测试场景

### Test Scenario: S-profile_replace-1

- **Given** 当前 Profile 含两条已生效覆写
- **When** 授权客户端确认仅含其中一键的新映射
- **Then** SHALL 用新映射替换整表，响应与求值均不保留被省略的键

### Test Scenario: S-profile_restart-1

- **Given** 已确认通过热更新修改的映射
- **When** 以原启动配置重启并读取状态
- **Then** SHALL 加载先前确认的映射，状态与评估同值

### Test Scenario: S-profile_status-1

- **Given** Core 的 Profile 状态响应包含顶层 `feature_flags` 字段
- **When** 现有 Rust SDK 调用 `ProfileOperator::status`
- **Then** SHALL 读出原有状态字段，且 `ProfileStatus` 保持原有 Rust 字段结构

## 负空间场景

### Test Scenario: S-profile_replace-neg-1

- **Given** 已确认生效的 Profile 覆写
- **When** 授权客户端确认空映射并重启
- **Then** SHALL 维持空映射且不恢复已清除的覆写，评估回到其余来源

## 属性不变式

- 已确认的映射与接口展示值一致，省略的键不会在后续重启时回填。
