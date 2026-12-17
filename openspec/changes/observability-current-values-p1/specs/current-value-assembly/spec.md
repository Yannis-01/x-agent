## Purpose

当前值登记组件在 Core 中的装配规定 bootstrap 怎样把导出 Meter 交给组件、组件何时就位，以及组件归属于哪个逻辑插件。

## ADDED Requirements

### Requirement: bootstrap 把导出 Meter 作为可选挂载输入
bootstrap SHALL 在 OTLP 导出启用时把它创建的导出 Meter 提供给当前值登记组件，未启用时不提供；组件在两种情况下都挂载。

#### Scenario: OTLP 导出未启用
- **WHEN** 本地服务在未配置 OTLP 导出的进程中打开
- **THEN** 当前值登记服务可用，统计中的有效登记数为零

#### Scenario: OTLP 导出启用
- **WHEN** bootstrap 创建了 OTLP 导出用的指标 Provider
- **THEN** bootstrap 提供的导出 Meter 可被取得

### Requirement: 组件先于其他运行时插件就位
bootstrap SHALL 在运行时装配链挂载其他插件之前挂载当前值登记组件。

#### Scenario: 本地服务打开后服务可用
- **WHEN** 本地服务打开完成
- **THEN** 可从运行时取得 `codeagent.observability.currentvalues` 服务

### Requirement: 组件归属可观测逻辑插件
当前值登记组件 SHALL 归属逻辑插件 `observability_service`，由其工厂挂载与退役。

#### Scenario: 工厂挂载并退役组件
- **WHEN** 经 `observability_service` 的工厂挂载当前值登记组件，再退役它
- **THEN** 挂载期间服务可取得，退役后服务不可取得
