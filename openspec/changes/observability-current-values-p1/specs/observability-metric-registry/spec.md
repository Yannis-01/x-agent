## Purpose

契约注册表的指标子集是内核层指标名、仪表类型、数值类型、单位与维度属性的唯一来源；由它生成的 Rust 标识供内核代码引用，生成物与注册表保持逐字节一致。

## ADDED Requirements

### Requirement: 注册表文件是指标与维度属性的唯一来源
系统 SHALL 以契约仓的 `contracts/registry/metrics.json` 与 `contracts/registry/attributes.json` 作为内核层指标与维度属性的唯一来源。指标条目的字段为 `name`、`kind`、`number`、`unit`、`description`、`dimensions`、`source`；`kind` 取 `counter`、`observable_gauge`、`observable_up_down_counter` 之一；`number` 取 `u64`、`i64`、`f64` 之一。属性条目的字段为 `name`、`usage`、`type`、`values`、`description`；`usage` 取 `dimension`、`detail`、`local_only` 之一（三种用途来自架构 G.4 第 10 条）；`type` 只允许 `enum`。两个文件都带 `version` 字段，取值为“主版本.次版本”。

#### Scenario: 初版登记两项自观测计数
- **WHEN** 读取 `contracts/registry/metrics.json`
- **THEN** `version` 为 `1.0`，`metrics` 恰含两项：`obs.subscriber.error`（`kind` 为 `counter`、`number` 为 `u64`、`unit` 为 `{error}`、`dimensions` 为空）与 `obs.schema.violation`（`kind` 为 `counter`、`number` 为 `u64`、`unit` 为 `{violation}`、`dimensions` 为空）

#### Scenario: 初版没有维度属性
- **WHEN** 读取 `contracts/registry/attributes.json`
- **THEN** `version` 为 `1.0`，`attributes` 为空数组

### Requirement: 生成物与注册表逐字节一致
生成物 `src/registry/generated.rs` SHALL 与生成器对注册表的输出逐字节一致，比较前 SHALL 把 CRLF 与 LF 两种行尾视为相同；该核对 SHALL 作为契约 crate 的测试执行。

#### Scenario: 生成物与注册表一致
- **WHEN** 注册表改动后已重新生成生成物，并运行契约 crate 的测试
- **THEN** 逐字节核对测试通过

#### Scenario: 注册表改动后生成物过期
- **WHEN** `metrics.json` 中任一条目的 `unit` 被改动而未重新生成生成物
- **THEN** 逐字节核对测试失败，失败信息包含重新生成所需的 `OBSERVABILITY_REGISTRY_WRITE=1`

### Requirement: 生成器拒绝不合法的注册表
生成器遇到下列任一情况 SHALL 报错并指明出问题的条目，不生成代码：指标名重复；指标名不符合命名规则（小写字母开头，段内只含小写字母、数字、下划线，段之间以点分隔）；`kind` 与 `number` 的组合不在允许范围内；`dimensions` 引用了未登记的属性；`dimensions` 引用了 `usage` 不是 `dimension` 的属性；枚举属性的 `values` 为空、含重复项或含保留值 `other`。`kind` 与 `number` 的允许组合为：`counter` 只配 `u64`；`observable_gauge` 可配 `u64`、`i64`、`f64`；`observable_up_down_counter` 只配 `i64`。

#### Scenario: 指标名重复
- **WHEN** `metrics.json` 含两个名为 `obs.dropped` 的条目
- **THEN** 生成器报错，错误信息包含 `obs.dropped`

#### Scenario: 指标名不符合命名规则
- **WHEN** `metrics.json` 含名为 `Obs.Dropped` 的条目
- **THEN** 生成器报错，错误信息包含 `Obs.Dropped`

#### Scenario: 仪表类型与数值类型的组合不合法
- **WHEN** 某条目的 `kind` 与 `number` 为下列组合之一：`counter` 配 `i64`、`counter` 配 `f64`、`observable_up_down_counter` 配 `u64`、`observable_up_down_counter` 配 `f64`
- **THEN** 生成器报错，错误信息包含该条目的 `name`

#### Scenario: 仪表类型与数值类型的组合合法
- **WHEN** 某条目的 `kind` 与 `number` 为下列组合之一：`counter` 配 `u64`、`observable_gauge` 配 `u64`、`observable_gauge` 配 `i64`、`observable_gauge` 配 `f64`、`observable_up_down_counter` 配 `i64`
- **THEN** 生成器接受该条目

#### Scenario: 维度引用未登记的属性
- **WHEN** 某条目的 `dimensions` 含 `transport`，而 `attributes.json` 没有该属性
- **THEN** 生成器报错，错误信息包含 `transport`

#### Scenario: 维度引用不是维度用途的属性
- **WHEN** 某条目的 `dimensions` 含 `transport`，而该属性的 `usage` 为 `detail`
- **THEN** 生成器报错，错误信息包含 `transport`

#### Scenario: 枚举属性的取值不合法
- **WHEN** 某个 `type` 为 `enum` 的属性，其 `values` 为空数组、含重复项，或含保留值 `other`
- **THEN** 生成器报错，错误信息包含该属性的 `name`

### Requirement: 生成的标识携带注册表版本与定义
生成物 SHALL 导出注册表版本常量、每个已登记指标一个变体的只增枚举 `MetricId`、每个已登记属性一个变体的只增枚举 `AttributeId`、保留值常量 `OTHER_DIMENSION_VALUE`，以及由标识取得定义的途径。变体名由条目名按点与下划线拆段后转为大驼峰得到。

#### Scenario: 由标识取得指标定义
- **WHEN** 以 `MetricId::ObsSubscriberError` 取得定义
- **THEN** `name` 为 `obs.subscriber.error`，`kind` 为 `counter`，`number` 为 `u64`，`unit` 为 `{error}`，`dimensions` 为空

#### Scenario: 由标识取得另一项指标定义
- **WHEN** 以 `MetricId::ObsSchemaViolation` 取得定义
- **THEN** `name` 为 `obs.schema.violation`，`kind` 为 `counter`，`number` 为 `u64`，`unit` 为 `{violation}`，`dimensions` 为空

#### Scenario: 生成物导出版本与保留值
- **WHEN** 读取生成物的版本常量与保留值常量
- **THEN** 版本常量为 `1.0`，保留值常量为 `other`

#### Scenario: 初版没有属性标识
- **WHEN** 遍历 `AttributeId` 的全部变体
- **THEN** 结果为空
