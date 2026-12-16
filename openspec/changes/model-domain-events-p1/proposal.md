# 模型域事件与 SDK 消息

## Why

同一轮对话中，网关第一次返回限流，Core 等待后又成功拿到回复。客户端需要知道此时该继续等待，还是结束生成。插件也需要区分会话换模、某个模型暂时不可用和整个目录获取失败。把这些情况混在一个报错里，会让用户看到重复报错，甚至在已经收到回复后被要求重新登录。

## What Changes

- 部署目录变化通过全局订阅发送。SDK 保留 `providers.refreshed` 和 `catalog.model.updated`，个人和工作区的目录信息不进入全局通知。

- 模型域为选模、目录、模型可用性、调用恢复与结果提供进程内通知。一次调用的重试、降级、失败和结果共用请求标识。
- 只有执行循环确认停止时才确认模型请求最终失败。客户端沿用 Agent 的终态错误出口。
- 将会话级事实按已绑定的工作区投递。无头模式或开启 `emitSdkMessage` 的客户端可以收到公开的单次调用结果。
- 为账号绑定与切换、企业排队和会话思考配置提供五个通知入口。上游写入方或网关需要提供事实，本变更不增加账号管理、队列调度或配置保存接口。

## Capabilities

### New Capabilities

- `model-domain-events` 覆盖进程内通知的触发条件、去重、调用关联及扩展入口。
- `model-event-delivery` 覆盖会话归属、公开 SSE 字段、终态去重和 SDK 输出开关。

### Modified Capabilities

无。当前主规格目录没有这两项能力的归档规格。

## Impact

涉及模型插件、Agent Runtime、Bootstrap 和 SDK 接入插件。沿用现有事件订阅接口，不更改选模持久化和工具进度通道。客户端使用 `retry` 和 `final` 区分重试与结束。调用记录持久化、TUI 文案和多端选模同步均不在范围内。

[设计与事件清单](design.md) · [进程内规格](specs/model-domain-events/spec.md) · [客户端规格](specs/model-event-delivery/spec.md) · [任务与验证](tasks.md)
