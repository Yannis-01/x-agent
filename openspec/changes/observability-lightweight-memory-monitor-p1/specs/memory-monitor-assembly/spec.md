# Spec Delta

## Purpose

约束轻量内存监控插件在 Core 中的装配输入与登记：配置只取设计默认值、采样间隔限定在合法范围，并作为可观测域的已交付插件登记到 Core 插件清单。

## ADDED Requirements

### Requirement: 默认配置

插件 SHALL 以设计默认值作为配置：采样关闭、采样间隔 30 秒、宿主机内存采集关闭。

#### Scenario: 默认配置等于设计值

- **WHEN** 使用插件的默认配置，且三个配置环境变量均未设置
- **THEN** 采样开关为关闭、采样间隔为 30 秒、宿主机内存采集为关闭

### Requirement: 配置项可由环境变量覆盖

插件 SHALL 经 environment-management 插件声明并读取三个环境变量：`CODEAGENT_LIGHTWEIGHT_MEMORY_MONITOR_SAMPLING_ENABLED`（采样开关）、`CODEAGENT_LIGHTWEIGHT_MEMORY_MONITOR_SAMPLING_INTERVAL_SECONDS`（采样间隔，单位秒）、`CODEAGENT_LIGHTWEIGHT_MEMORY_MONITOR_HOST_MEMORY_ENABLED`（宿主机内存采集开关），并在激活时读取一次。开关变量 SHALL 只接受 `true`、`false`、`1`、`0`；间隔变量 SHALL 只接受 1 到 60 的整数。任一变量取值非法时，插件准备 SHALL 失败。

#### Scenario: 设置采样开关后启用采样

- **WHEN** 采样开关环境变量设为 `true`，其余两个变量未设置
- **THEN** 插件激活后开始采样，启动边界点样本存在

#### Scenario: 采样间隔取环境变量的值

- **WHEN** 采样开关环境变量设为 `true`，采样间隔环境变量设为 `1`
- **THEN** 插件激活后 1.2 秒内出现周期样本

#### Scenario: 宿主机内存开关取环境变量的值

- **WHEN** 采样已启用，宿主机内存开关环境变量设为 `true`
- **THEN** 周期样本含宿主机内存

#### Scenario: 非法的采样间隔导致启动失败

- **WHEN** 采样间隔环境变量取 `61`、`abc` 或 `0`
- **THEN** 插件准备失败并报告采样间隔越界

#### Scenario: 非法的开关取值导致启动失败

- **WHEN** 采样开关环境变量取 `yes`
- **THEN** 插件准备失败并报告开关取值非法

### Requirement: 采样间隔范围

采样间隔 SHALL 只接受 1 秒到 60 秒（含两端）；超出范围时插件准备 SHALL 失败并报告采样间隔越界。

#### Scenario: 间隔 1 秒与 60 秒可接受

- **WHEN** 采样间隔取 1 秒或 60 秒
- **THEN** 插件准备成功

#### Scenario: 小于 1 秒被拒绝

- **WHEN** 采样间隔取 999 毫秒
- **THEN** 插件准备失败并报告采样间隔越界

#### Scenario: 大于 60 秒被拒绝

- **WHEN** 采样间隔取 60 秒加 1 毫秒
- **THEN** 插件准备失败并报告采样间隔越界

### Requirement: 插件登记

插件 SHALL 以逻辑插件 ID `lightweight_memory_monitor` 登记在 Core 插件清单的可观测域下，并标记为已交付。

#### Scenario: 插件已登记到清单

- **WHEN** 按 Core 插件清单生成插件目录
- **THEN** 该插件的目录项为已交付，所属域为可观测域，实现 crate 为 `codeagent_plugin_lightweight_memory_monitor`
