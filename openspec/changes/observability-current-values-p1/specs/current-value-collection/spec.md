## Purpose

当前值的采集与导出规定已登记的回调在导出周期里怎样被读取、哪些数据点会被导出、出错与不合规时如何处理，以及可观测服务对自身的登记与导出如何计数。

## ADDED Requirements

### Requirement: 每个导出周期调用一次回调
每个导出周期，系统 SHALL 对每项有效登记调用一次回调。回调经观察接口提交的数据点 SHALL 以登记条目的名称和单位导出，Observable Gauge 的数值类型为条目登记的 `u64`、`i64` 或 `f64`，Observable UpDownCounter 的数值类型为 `i64`。

#### Scenario: Gauge 的整数数据点导出
- **WHEN** `kind` 为 `observable_gauge`、`number` 为 `i64` 的条目被登记，回调提交数值 `I64(7)`，随后经过一个导出周期
- **THEN** 导出结果中该条目有一个取值为 7 的 Gauge 数据点，不带维度

#### Scenario: Gauge 的无符号与浮点数据点导出
- **WHEN** `number` 为 `u64` 的 Gauge 条目的回调提交 `U64(9)`，`number` 为 `f64` 的 Gauge 条目的回调提交 `F64(1.5)`，随后经过一个导出周期
- **THEN** 两个条目各有一个取值为 9 与 1.5 的 Gauge 数据点

#### Scenario: UpDownCounter 的数据点导出
- **WHEN** `kind` 为 `observable_up_down_counter` 的条目被登记，回调提交数值 `I64(-2)`，随后经过一个导出周期
- **THEN** 导出结果中该条目有一个取值为 -2 的数据点，单位为条目登记的单位

#### Scenario: 每个周期只调用一次
- **WHEN** 一项有效登记先后经历两个导出周期
- **THEN** 回调共被调用两次

### Requirement: 未提交数据点的周期不产生数据点
回调正常返回但未提交任何数据点时，系统 SHALL 不为该登记导出数据点，且不计为失败。

#### Scenario: 回调未提交数据点
- **WHEN** 回调正常返回且未调用观察接口，随后经过一个导出周期
- **THEN** 该周期没有该登记的数据点，失败计数不变

### Requirement: 回调出错时本周期不出该点并计数
回调返回错误或 panic 时，系统 SHALL 丢弃该登记在本周期已提交的全部数据点，失败计数加一，并经导出 Meter 把失败计入 `obs.subscriber.error`；其他登记的回调与本周期数据点 SHALL 不受影响。

#### Scenario: 回调返回错误
- **WHEN** 回调先提交一个数据点，再返回错误
- **THEN** 本周期没有该登记的数据点，`obs.subscriber.error` 的导出值加一

#### Scenario: 回调 panic
- **WHEN** 回调在提交数据点之前 panic
- **THEN** 本周期没有该登记的数据点，`obs.subscriber.error` 的导出值加一，采集继续进行

#### Scenario: 其他登记不受影响
- **WHEN** 同一条目下两项登记中第一项的回调 panic，第二项的回调正常提交数据点
- **THEN** 本周期导出第二项的数据点，失败计数加一

### Requirement: 维度取值越界时归入 other 并计数
数据点的维度值不在该属性的登记取值范围内时，系统 SHALL 把该值替换为 `other` 并使违规计数加一，其余数据点照常导出；取值在范围内时原值导出。

#### Scenario: 取值不在登记范围内
- **WHEN** 维度属性 `transport` 的登记取值为 `sse` 与 `native_websocket`，回调提交的维度值为 `carrier`
- **THEN** 导出的数据点带 `transport="other"`，违规计数加一

#### Scenario: 取值在登记范围内
- **WHEN** 回调提交的维度值为 `sse`
- **THEN** 导出的数据点带 `transport="sse"`，违规计数不变

### Requirement: 同一导出周期内重复的数据点被拒绝
同一导出周期内，同一条目下维度值相同的数据点 SHALL 只导出第一个；其余 SHALL 被丢弃并使违规计数加一。

#### Scenario: 两项登记提交相同维度值
- **WHEN** 同一条目下两项登记都在本周期提交维度值为 `sse` 的数据点
- **THEN** 只导出一个 `transport="sse"` 的数据点，违规计数加一

#### Scenario: 两项登记提交不同维度值
- **WHEN** 两项登记分别提交维度值为 `sse` 与 `native_websocket` 的数据点
- **THEN** 导出两个数据点，违规计数不变

### Requirement: 不合规的数据点被拒绝
提交数据点时，数值类型与条目登记不符 SHALL 返回 `NumberTypeMismatch`（带登记的与实际提交的数值类型）；维度值数量与登记时不符 SHALL 返回 `DimensionCount`（带登记的与实际提交的数量）；单次回调提交的数据点超过 1024 个时，第 1025 个 SHALL 返回 `TooManyPoints`。

#### Scenario: 数值类型不符
- **WHEN** `number` 为 `i64` 的 Gauge 条目的回调提交 `U64(1)`
- **THEN** 观察接口返回 `NumberTypeMismatch { expected: I64, actual: U64 }`

#### Scenario: 维度值少于登记数量
- **WHEN** 登记时声明一个维度，回调提交数据点时不带维度值
- **THEN** 观察接口返回 `DimensionCount { expected: 1, actual: 0 }`

#### Scenario: 维度值多于登记数量
- **WHEN** 登记时声明一个维度，回调提交数据点时带两个维度值
- **THEN** 观察接口返回 `DimensionCount { expected: 1, actual: 2 }`

#### Scenario: 数据点数量达到上限
- **WHEN** 回调在一次调用中提交 1025 个数据点
- **THEN** 前 1024 个被接受，第 1025 个使观察接口返回 `TooManyPoints`

### Requirement: OTLP 关闭时零导出
宿主未提供导出 Meter 时，系统 SHALL 照常接纳并撤销登记，不创建任何导出仪表。

#### Scenario: 未提供导出 Meter 时登记被接纳
- **WHEN** 组件以空的挂载配置运行，一项登记被建立
- **THEN** 登记被接受，有效登记数为一

### Requirement: 自观测计数经导出 Meter 导出
宿主提供导出 Meter 时，系统 SHALL 以注册表登记的名称与单位导出 `obs.subscriber.error`（回调失败次数）与 `obs.schema.violation`（违规次数）两项计数。

#### Scenario: 失败与违规各发生一次后的导出
- **WHEN** 一次回调失败与一次违规各发生一次，随后经过一个导出周期
- **THEN** 导出结果中 `obs.subscriber.error` 的取值为一且单位为 `{error}`，`obs.schema.violation` 的取值为一且单位为 `{violation}`

### Requirement: 统计可读取
当前值登记服务 SHALL 提供统计读取，返回有效登记数、被拒绝的登记数、回调失败次数与违规次数。

#### Scenario: 初始统计为零
- **WHEN** 组件挂载后读取统计
- **THEN** 有效登记数、被拒绝的登记数、回调失败次数与违规次数均为零

#### Scenario: 统计反映登记与拒绝
- **WHEN** 一项登记被接受、另一项登记因类型不符被拒绝后读取统计
- **THEN** 有效登记数为一，被拒绝的登记数为一
