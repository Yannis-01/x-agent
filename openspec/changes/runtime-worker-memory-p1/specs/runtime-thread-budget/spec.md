# Spec Delta

## Purpose

约束 Core 的默认 Tokio worker 预算及显式覆盖规则，在保留运维调优能力的同时降低空载启动内存。

## ADDED Requirements

### Requirement: 默认 worker 上限

两个 worker 环境变量均未提供有效值时，Core SHALL 将可用并行度钳制到 1..=2 作为默认 worker 数量。

#### Scenario: 高核数使用默认配置

- **WHEN** 可用并行度为 20 且两个环境变量均未设置
- **THEN** Core 使用 2 个 Tokio worker

#### Scenario: 低核数使用默认配置

- **WHEN** 可用并行度为 0 或 1 且两个环境变量均未设置
- **THEN** Core 使用 1 个 Tokio worker

### Requirement: 显式环境变量覆盖

Core SHALL 优先使用有效的产品 worker 变量；产品变量缺失或非法时 SHALL 使用合法原生 Tokio 变量，且原生正整数 SHALL 保持原值。

#### Scenario: 产品变量覆盖原生变量

- **WHEN** 产品变量为 4 且原生变量为 16
- **THEN** Core 使用 4 个 Tokio worker

#### Scenario: 原生大值保持原值

- **WHEN** 产品变量未设置且原生变量为 128
- **THEN** Core 使用 128 个 Tokio worker

#### Scenario: 非法产品值回退

- **WHEN** 产品变量为 abc 且原生变量为 16
- **THEN** Core 使用 16 个 Tokio worker
