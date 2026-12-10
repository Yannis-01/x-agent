# Proposal

## Why

AgentDesign 的《Agent 微内核（0号插件）架构设计说明书》V0.4 要求由 AgentKernel 强制实施提交门与“结果未知不抹除”不变量。当前 AgentCore v2 loop 仍以 `expected_revision=None` 追加会话事实，把已发起工具调用的中断记为 `Cancelled`，并在组装上下文时删除没有结果的调用；这些行为会分别造成幽灵写入和副作用历史丢失。

## What Changes

- 所有 loop 会话追加先读取当前消息修订，再以该修订执行条件追加；读取失败或修订冲突均使当前写入失败，不退回无条件写入。
- 已交给工具运行时的调用在取消后没有结果时返回 `OutcomeUnknown`；尚未发起的调用仍返回 `Cancelled`，取消与结果同时就绪时保留真实结果。
- 上下文装配保留缺少结果的 `ToolUse`，紧邻该调用补一条内容为 `tool outcome unknown` 的错误 `ToolResult`；已有完整工具交换不变，孤儿或乱序结果不冒充有效回执。
- 补充公开 loop 集成测试和工具批次单元测试，覆盖正常修订序列、修订竞争、取消竞态及未闭合调用恢复。
- 清理同 crate 四处阻断 `clippy -D warnings` 的存量等价写法（冗余数值转换、冗余解引用、单分支 match），不改变行为。

本变更不更名插件或公开服务，不新增 crate、端口、传输或持久化格式，也不宣称完成全部 AgentKernel 迁移。

## Capabilities

### New Capabilities

- `agent-kernel-invariants`: AgentKernel 迁移期由现有 agent-runtime v2 承载的会话条件提交、工具副作用终态和上下文历史保全行为。

### Modified Capabilities

无；仓内尚无已归档的对应 capability。

## Impact

影响 `agent-runtime` 的 v2 会话写入、工具批次执行、上下文装配及对应测试。复用现有 `SessionApi`、`ToolResult::OutcomeUnknown` 和模型内容块契约；不新增依赖，不改变 Cordis 服务名、事件名或外部 HTTP 协议。
