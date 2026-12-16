## Why

恢复 AgentRuntime 后，独立打印偶尔在摘要或运行时插件等待依赖时提前退出。自定义上下文还可能向模型暴露实例明确拒绝的工具。

## What Changes

等待已挂载的摘要和运行时插件就绪，保留失败和超时返回。恢复旧运行时对上下文工具清单的实例策略过滤。

## Capabilities

### New Capabilities

- `runtime-rollback` 定义恢复旧运行时后的启动与工具清单行为。

## Impact

仅涉及 Core 启动装配和旧 Loop 的请求上下文。保持工具执行端鉴权和外部契约不变。
