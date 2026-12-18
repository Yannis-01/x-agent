## MODIFIED Requirements

### Requirement: 注册表文件是指标与维度属性的唯一来源

系统 SHALL 以契约仓的 `contracts/registry/metrics.json` 与 `contracts/registry/attributes.json` 作为内核层指标与维度属性的唯一来源。指标条目的字段为 `name`、`kind`、`number`、`unit`、`description`、`dimensions`、`source`；`kind` 取 `counter`、`observable_gauge`、`observable_up_down_counter` 之一；`number` 取 `u64`、`i64`、`f64` 之一。属性条目的字段为 `name`、`usage`、`type`、`values`、`description`；`usage` 取 `dimension`、`detail`、`local_only` 之一（三种用途来自架构 G.4 第 10 条）；`type` 只允许 `enum`。两个文件都带 `version` 字段，取值为“主版本.次版本”。

#### Scenario: 注册表登记自观测计数与内存监控指标

- **WHEN** 读取 `contracts/registry/metrics.json`
- **THEN** `version` 为 `1.1`，`metrics` 恰含九项：`obs.subscriber.error`（`kind` 为 `counter`、`number` 为 `u64`、`unit` 为 `{error}`、`dimensions` 为空）、`obs.schema.violation`（`kind` 为 `counter`、`number` 为 `u64`、`unit` 为 `{violation}`、`dimensions` 为空），以及七项 `kind` 为 `observable_gauge` 的内存监控指标：`codeagent.process.memory.bytes`（`number` 为 `u64`、`unit` 为 `By`、`dimensions` 为 `memory_type`、`runtime`、`role`）、`codeagent.process.sessions.active`（`u64`、`{session}`、`dimensions` 为 `runtime`、`role`）、`codeagent.process.memory.page_faults`（`u64`、`{fault}`、`dimensions` 为 `runtime`、`role`）、`codeagent.process.memory.lifecycle.bytes`（`u64`、`By`、`dimensions` 为 `memory_type`、`runtime`、`role`、`trigger`）、`codeagent.process.sessions.lifecycle.active`（`u64`、`{session}`、`dimensions` 为 `runtime`、`role`、`trigger`）、`codeagent.process.memory.lifecycle.page_faults`（`u64`、`{fault}`、`dimensions` 为 `runtime`、`role`、`trigger`）、`codeagent.process.uptime.seconds`（`f64`、`s`、`dimensions` 为 `runtime`、`role`、`trigger`）

#### Scenario: 注册表登记四个维度属性

- **WHEN** 读取 `contracts/registry/attributes.json`
- **THEN** `version` 为 `1.1`，`attributes` 恰含四项，`usage` 均为 `dimension`、`type` 均为 `enum`：`memory_type`（取值 `rss`、`peak_rss`、`virtual`）、`runtime`（取值 `rust`）、`role`（取值 `server`、`headless`）、`trigger`（取值 `startup`、`shutdown`）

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
- **THEN** 版本常量为 `1.1`，保留值常量为 `other`

#### Scenario: 属性标识覆盖四个属性

- **WHEN** 遍历 `AttributeId` 的全部变体
- **THEN** 结果恰为 `MemoryType`、`Runtime`、`Role`、`Trigger`，顺序与注册表一致
