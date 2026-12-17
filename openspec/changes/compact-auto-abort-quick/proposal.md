# 自动压缩随 Run 中止

## 问题

自动压缩在 agent loop 的 `BeforeTurnStart` 生命周期里同步等待压缩完成。`compact-auto` 发起
压缩时使用独立的 `CancellationToken::new()`（`compact_auto.rs` 留有 TODO），agent-runtime 受理
中止时只取消 Run 自己的令牌，压缩感知不到：用户中止后 Loop 仍停在轮次开始，直到摘要生成
结束（截止时间 10 分钟）才停下。

根因：

- `LoopLifecycleHook` / `LoopPayload` 不携带 Run 的取消令牌，`AgentRuntimeApi` 也没有暴露活动
  Run 令牌的入口，`compact-auto` 在生命周期回调里拿不到令牌；
- agent-runtime 的 `lifecycle_waterfall` 等待 waterfall 时不与 Run 令牌做 select。

## 方案

在 context-management 内完成：`compact-auto` 订阅 agent-runtime 受理中止时发布的
`agent-runtime/agent.aborting` 与 `agent-runtime/loop.aborting`，按会话取消该 Run 在途的自动
压缩令牌。压缩主流程已经支持随请求令牌取消（`guarded` 在取消时以 `Aborted` 结束并丢弃引擎
调用），不需要改动。

- 会话状态登记在途压缩所属的 Run 与令牌；中止事件到达时取消同属一个 Run 的令牌。
- 事件早于压缩登记到达时（轮次开始到登记之间有 `.await`），记下已中止的 Run：该 Run 内更晚
  开始的压缩拿到已取消的令牌，主流程在调用引擎前以 `Aborted` 结束。
- 中止的压缩沿用现有收尾：发布 `reason=Aborted` 的 `compaction/ended`，不计入熔断。

## 范围

- 只改 `crates/core/plugins/context-management/session-management/` 下 `compact-auto` 的实现、
  插件适配与测试。
- 不改压缩主流程、手动压缩（`compact_http`）、响应式压缩与契约。手动压缩，以及「把 Run 的
  取消令牌经生命周期载荷传下来、届时去掉事件订阅」，由负责人另行决定。
