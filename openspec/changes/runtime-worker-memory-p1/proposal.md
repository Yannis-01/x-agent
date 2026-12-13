# Proposal

## Why

空载启动实测显示，默认 Tokio worker 上限 8 在本机形成 75.11 MiB 工作集和 27.11 MiB 私有字节；worker=2 时分别降至 61.20 MiB 和 24.21 MiB。两轮 16 并发会话创建均全部成功，worker=2 未出现一致吞吐下降，因此可在保留显式覆盖的前提下收紧默认值。

## What Changes

- 未设置 `CODEAGENT_TOKIO_WORKER_THREADS` 与 `TOKIO_WORKER_THREADS` 时，将默认 worker 上限从 8 调为 2。
- 保留产品变量优先级、合法旧变量原值沿用、非法值回退和低核数设备至少 1 个 worker 的语义。
- 更新默认值单元测试，并保存空载及并发会话创建 A/B 证据。

## Capabilities

### New Capabilities

- `runtime-thread-budget`: Core 默认 Tokio worker 数量及显式环境变量覆盖规则。

### Modified Capabilities

无。

## Impact

影响 Core 运行时默认并发度和对应单元测试。无公开 HTTP/API、持久化格式、依赖或打包配置变更。dist/LTO 与其他启动初始化项只作对照，不在本 change 中修改。
