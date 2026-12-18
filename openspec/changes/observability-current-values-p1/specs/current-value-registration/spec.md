## Purpose

当前值登记服务让持有排队长度、积压等当前值的模块，把读取这些值的回调登记给可观测服务，并由可观测服务在每个导出周期读取；登记的名字与维度受契约注册表约束。

## ADDED Requirements

### Requirement: 发布当前值登记服务
组件挂载成功后，系统 SHALL 在所在上下文发布名为 `codeagent.observability.currentvalues` 的当前值登记服务；无论宿主是否提供导出 Meter 都发布。

#### Scenario: 未提供导出 Meter 时发布服务
- **WHEN** 以空的挂载配置挂载组件
- **THEN** 可从上下文取得 `codeagent.observability.currentvalues` 服务

#### Scenario: 提供导出 Meter 时发布服务
- **WHEN** 以含导出 Meter 的挂载配置挂载组件
- **THEN** 可从上下文取得 `codeagent.observability.currentvalues` 服务

### Requirement: 只接受与登记条目类型相符的可观察条目
`register_gauge` SHALL 只接受 `kind` 为 `observable_gauge` 的条目，`register_up_down_counter` SHALL 只接受 `kind` 为 `observable_up_down_counter` 的条目；其余情况 SHALL 返回 `KindMismatch`，其中 `expected` 为条目登记的类型，`requested` 为所用方法对应的类型（`register_gauge` 对应 `observable_gauge`，`register_up_down_counter` 对应 `observable_up_down_counter`）。

#### Scenario: 对计数条目登记 Gauge
- **WHEN** 对 `obs.subscriber.error`（`counter`）调用 `register_gauge`
- **THEN** 返回 `KindMismatch { metric: "obs.subscriber.error", expected: Counter, requested: ObservableGauge }`

#### Scenario: 对计数条目登记 UpDownCounter
- **WHEN** 对 `obs.schema.violation`（`counter`）调用 `register_up_down_counter`
- **THEN** 返回 `KindMismatch { metric: "obs.schema.violation", expected: Counter, requested: ObservableUpDownCounter }`

#### Scenario: 对 Gauge 条目用错方法
- **WHEN** 对 `kind` 为 `observable_gauge` 的条目调用 `register_up_down_counter`
- **THEN** 返回 `KindMismatch`，`expected` 为 `ObservableGauge`，`requested` 为 `ObservableUpDownCounter`

#### Scenario: 对 UpDownCounter 条目用错方法
- **WHEN** 对 `kind` 为 `observable_up_down_counter` 的条目调用 `register_gauge`
- **THEN** 返回 `KindMismatch`，`expected` 为 `ObservableUpDownCounter`，`requested` 为 `ObservableGauge`

#### Scenario: 类型相符的 Gauge 登记
- **WHEN** 对 `kind` 为 `observable_gauge` 的条目调用 `register_gauge`
- **THEN** 登记被接受，返回的登记句柄处于有效状态

#### Scenario: 类型相符的 UpDownCounter 登记
- **WHEN** 对 `kind` 为 `observable_up_down_counter` 的条目调用 `register_up_down_counter`
- **THEN** 登记被接受，返回的登记句柄处于有效状态

### Requirement: 维度必须已登记且属于该条目
登记时声明的每个维度属性 SHALL 已在注册表登记、`usage` 为 `dimension`，并出现在该条目的 `dimensions` 中；否则 SHALL 返回 `UnknownDimension`，`metric` 为条目名，`attribute` 为该维度属性名。

#### Scenario: 维度不属于该条目
- **WHEN** 登记 `obs.subscriber.error` 时声明维度 `runtime`
- **THEN** 返回 `UnknownDimension { metric: "obs.subscriber.error", attribute: "runtime" }`

#### Scenario: 维度属于该条目
- **WHEN** 登记一个 `dimensions` 含 `transport` 的条目时声明维度 `transport`
- **THEN** 登记被接受

### Requirement: 登记是调用方 Fiber 的 effect
登记成功后，撤销登记 SHALL 作为调用方 Fiber 的 effect 执行：调用方 Fiber 卸载时登记随之撤销。调用方的上下文没有 Fiber 时 SHALL 返回 `CallerUnavailable`；调用方 Fiber 正在卸载、无法再登记 effect 时 SHALL 返回 `CallerClosing`。

#### Scenario: 调用方没有 Fiber
- **WHEN** 以运行时根上下文作为调用方发起登记
- **THEN** 返回 `CallerUnavailable`

#### Scenario: 调用方 Fiber 卸载后登记被撤销
- **WHEN** 某插件在自身上下文中登记成功，随后该插件被卸载
- **THEN** 登记句柄不再有效，之后的导出周期不再调用该回调

### Requirement: 登记项有上限
同一调用方插件的有效登记 SHALL 不超过 4096 项（架构 LLD 的每插件登记项上限），同一代次的有效登记总数 SHALL 不超过 65536 项；超出时 SHALL 返回 `Capacity`，且不改变已有登记。

#### Scenario: 单个插件达到上限
- **WHEN** 同一插件已有 4096 项有效登记，再登记一项
- **THEN** 返回 `Capacity`

#### Scenario: 撤销后可再次登记
- **WHEN** 已达上限的插件撤销一项登记后再登记一项
- **THEN** 登记被接受

#### Scenario: 同一代次达到上限
- **WHEN** 同一代次已有 65536 项有效登记，其他插件再登记一项
- **THEN** 返回 `Capacity`

### Requirement: 登记可显式撤销
登记句柄 SHALL 支持显式撤销；撤销后句柄不再有效，之后的导出周期不再调用该回调；重复撤销 SHALL 无副作用。句柄被丢弃时 SHALL 视同撤销。

#### Scenario: 显式撤销
- **WHEN** 对有效的登记句柄调用撤销，随后经过一个导出周期
- **THEN** 该周期的导出中没有该登记的数据点，有效登记数减一

#### Scenario: 重复撤销
- **WHEN** 对同一登记句柄撤销两次
- **THEN** 有效登记数只减一

### Requirement: 提供方退役后拒绝登记
提供方组件退役后，`register_gauge` 与 `register_up_down_counter` SHALL 返回 `Closed`；退役前建立的登记 SHALL 全部失效。

#### Scenario: 退役后登记
- **WHEN** 组件退役后调用 `register_gauge` 或 `register_up_down_counter`
- **THEN** 返回 `Closed`

#### Scenario: 退役前的登记失效
- **WHEN** 组件退役
- **THEN** 退役前建立的登记句柄不再有效

### Requirement: 采集期间不得登记
在导出周期的回调执行期间发起的登记 SHALL 返回 `Reentrant`。

#### Scenario: 在回调内登记
- **WHEN** 某登记的回调在导出周期内执行时发起另一项登记
- **THEN** 返回 `Reentrant`
