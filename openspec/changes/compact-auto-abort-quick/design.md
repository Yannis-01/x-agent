## Context

自动压缩由 `session-management` 的 `compact-auto` 触发：agent loop 在 `BeforeTurnStart` 生命周期
waterfall 上等待 `CompactAuto::on_before_turn_start` 返回，达到阈值时它在返回前同步完成一次
`CompactService::request_compaction(trigger=Auto)`。

现状与取消相关的链路：

- `CompactRequest` 带 `cancellation`，压缩主流程 `Compact::guarded` 在令牌取消时以
  `CompactError::Aborted` 结束并丢弃进行中的上下文查询与引擎调用；提交前各步都有
  `check_request`。即主流程已经可随请求令牌取消，令牌归触发方所有。
- `compact_auto.rs` 构造请求时使用 `CancellationToken::new()`，没有任何地方取消它；代码里
  留有 TODO「接入 Run 取消后再改为随 Turn 中止」。`compact_reactive.rs` 有同样的 TODO。
- agent-runtime 受理中止：`AgentInstance::request_abort` 标记 `abort_requested`，经状态机发布
  `agent-runtime/agent.aborting` 与 `agent-runtime/loop.aborting`（载荷 `AgentLifecycle`，
  `run_id` 为被中止的 Run），随后 `LoopHandle::abort` 取消 Run 令牌 `LoopInput.cancellation`。
- Loop 侧 `lifecycle_waterfall` 直接 `.await` waterfall，不与 Run 令牌 select；而上下文装配
  `assemble_context` 是用 `tokio::select!` 对 `signal.cancelled()` 做了保护的。
- `LoopLifecycleHook` / `LoopPayload` 没有 `CancellationToken` 字段；`AgentRuntimeApi` 只有
  `status` / `active_run` / `abort*` 等方法，不返回令牌；agent-runtime 派发 waterfall 时也没有
  向 Cordis `Context` 挂类型化扩展（`Context::extend` / `ListenerContext::caller_context`
  全仓无使用）。

结论：在 context-management 内，`compact-auto` 目前唯一能观察到的中止信号是上述两个事件。

### 横切约定

- 只改上下文责任田内的 `session-management`；不改压缩主流程、本地契约与 agent-runtime。
- 日志只记流程：会话标识与固定的正文，不记提示词、摘要或模型请求。
- 注释与文档使用中文；拿不到 Run 令牌这件事在收尾汇报里说明，不在代码里留过期 TODO。

## Goals / Non-Goals

**Goals**

- Run 被受理中止后，它在途的自动压缩尽快以 `Aborted` 结束，`BeforeTurnStart` waterfall 随之
  返回，Loop 能继续走自己的中止收尾。
- 中止信号早于压缩登记到达时，该 Run 内更晚开始的压缩不调用引擎，直接以 `Aborted` 结束。
- 其他 Run 的中止不影响当前在途压缩；新 Run 不受旧中止记录影响。
- 中止的压缩沿用现有收尾：成对的 `compaction/started` 与 `reason=Aborted` 的
  `compaction/ended`，不计入熔断。

**Non-Goals**

- 不修手动压缩（`compact_http`）与响应式压缩的中止；由负责人另行决定。
- 不修改 `LoopLifecycleHook` 契约或 agent-runtime，不把 Run 令牌传进生命周期载荷。
- 不改 `Compact` 主流程。

## Decisions

### 在 compact-auto 内订阅中止事件，不动压缩主流程

取消令牌属于触发方：主流程已按请求令牌取消，缺的是 `compact-auto` 手里的令牌没人取消。因此
订阅放在 `CompactAutoPlugin`，由 `CompactAuto` 取消自己的令牌。主流程不订阅 agent-runtime
事件，也不感知 Run。

等契约或 agent-runtime 能把 Run 令牌随 `LoopLifecycleHook` 传下来时，`compact-auto` 改为直接
使用该令牌，本订阅即可删除。

### 订阅 `agent.aborting` 与 `loop.aborting`

`request_abort` 对运行中的 Run 两个事件都会发布；立即关闭实例（`ShutdownMode::AbortActive`）
时 Loop 正在运行则只发布 `loop.aborting`。两个订阅共用同一个处理函数，重复到达是幂等的。

### 会话状态按 Run 归属

`AutoCompactTrackingState` 增加：

- `in_flight`：在途压缩所属的 Run 与取消令牌；`begin_compaction(run_id)` 在允许触发时创建
  令牌并登记，返回 `Option<CancellationToken>`，已有在途压缩时返回 `None`。`InFlightCompaction`
  守卫析构时清空，与现有 `compacting` 标记同一生命周期，future 被丢弃时也能复位。
- `aborting_run`：最近一次受理中止的 Run。

`CompactAuto::on_run_aborting(session_id, run_id)` 记录 `aborting_run`，并只取消 `in_flight`
属于同一 Run 的令牌；事件没有 `run_id` 时取消该会话任意在途压缩（保守处理，当前运行时对
活动 Run 的中止总是带 `run_id`）。

### 中止早于压缩登记

轮次开始到登记之间有 `.await`（解析模型），中止事件可能先到。`begin_compaction(run_id)` 发现
`aborting_run` 等于本次 Run 时，创建的令牌直接处于已取消状态：请求仍进入主流程，由主流程
开头的 `check_request` 以 `Aborted` 结束，不调用引擎，过程事件照常成对发布。按 Run 标识比对，
新 Run 不受影响，也不需要额外的复位逻辑。

会话状态在中止事件到达时不存在则创建：中止只发生在有活动 Run 的会话上，该会话随后关闭时
照常由 `session.closed` 清理。

### 测试策略

- 单元测试（`tests/unit/codeagent/compact_auto/tests.rs`）：状态层的取消、跨 Run 不取消、中止后
  开始即取消。
- 集成测试放在 `tests/codeagent_compact_auto/abort.rs`：它是 `tests/codeagent_compact_auto.rs`
  的子模块，复用后者的夹具，布局与 `codeagent_compact_prepare/*`、`codeagent_context/*` 一致。
  压缩替身按请求令牌取消，与主流程的 `guarded` 行为一致；agent-runtime 中止事件的外层构造
  放进 `tests/support/agent_runtime_events.rs`。主流程对令牌取消的响应此前没有测试覆盖，
  补 `tests/integration/codeagent_compact/cancellation.rs`：引擎不返回时令牌取消后以 `Aborted`
  结束且不改写会话。端到端用 `tests/integration/session_compact_auto_abort_blackbox.rs`：真实
  agent-runtime、会话、上下文、compact 与 compact-auto 在同一进程内挂载，经 abort 接口中止后
  Run 以被中断结束、压缩以 `Aborted` 收尾，下一个 Run 照常压缩。

## Risks

- **事件时序**：两个事件在 agent-runtime 释放实例状态锁之后、`LoopHandle::abort` 之前发布；
  处理函数只锁 compact-auto 自己的会话状态，不调用 agent-runtime，不存在锁顺序问题。
- **订阅是异步监听器**：取消在事件分发后很快发生，Loop 在 waterfall 上等待的 future 由令牌
  唤醒，不依赖监听器与 Loop 任务之间的同步。
- **夹具改动**：压缩替身增加按令牌取消的分支，原有用例的令牌从不取消，行为不变；原集成
  测试必须原样通过。

## Migration

无数据或配置迁移。行为变化只有一处：Run 被中止时在途的自动压缩以 `Aborted` 结束。

## Open Questions

- 手动压缩在会话空闲时进行，agent-runtime 的中止返回 `NotRunning` 且不发布事件，context-management
  内无法感知；需要改动 `session-controller` 的 abort 端点或 agent-runtime，由负责人决定。
- `compact_reactive.rs` 的续推询问同样拿不到 Run 令牌，本变更不处理。
