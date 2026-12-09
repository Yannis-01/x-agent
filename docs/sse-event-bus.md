# SSE 事件总线详设

## 1. 目标与边界

用一套实例流、全局流和权威快照替换临时会话 SSE。持久事实负责恢复状态，Token 负责即时预览；断线后以业务状态为准。旧 SSE 路由不再注册，HTTP 分页和 WebSocket 保持各自协议。

| 层 | 职责 | 实现入口 |
|---|---|---|
| L0 契约 | 事件、发布确认、来源、回放策略、快照和总线 Service | `core-contracts`（事件信封与 SSE 事件语义）、`sdk-integration-contracts`（`services` 模块中的事件总线 Service） |
| SDK 接入 L2 | 序号、缓存、广播、定向增量、SSE 编码、重放和发布任务 | `codeagent-plugin-sdk-integration` |
| 会话存储 L2 | 业务事务、outbox、短期回放表、权威快照和数据完整性检查 | `codeagent-plugin-session-management` |
| 组合根 | Cordis 装配、HTTP 鉴权、停机信号和服务端观测 | `core-bootstrap` |
| 消费者 | 范围校验、去重、快照重建和重连 | Rust SDK、Web、TUI |

业务事务通过 outbox 发布事实；总线依赖公共来源和存储端口，不查询业务表。业务适配器负责目录、所有者、审批状态和最终态。插件生命周期、Service 发布和代次取消集中在 `plugin` 模块。

## 2. 事件契约

| 分类 | 示例 | 持久化与回放 | 失败后的处理 |
|---|---|---|---|
| durable | 会话生命周期、Turn 状态、最终消息、审批事实 | 短期缓存和 SQLite | 回放或权威快照 |
| transient | `message.part.delta`、`message.part.updated` | 不持久化、不回放 | 清除预览，以最终消息补齐 |
| transport | `server.connected`、`server.heartbeat`、`server.replay_truncated` | 由连接现场产生 | 重连或重新取快照 |

实例流还推送运行时的会话生命周期事件：`session.state_changed`、`session.status`、`session.idle`、`session.completed` 与 `session.error`。它们属于会话范围，载荷只带会话 ID，`directory` 由组合根按会话登记（存储层登记优先，缺省回退会话服务登记）补齐后注入 `properties`；两处都没有登记的会话丢弃该条通知。这些类型只在实例流上发布：不进入全局流的 `GLOBAL_EVENT_TYPES` 白名单，也不写回放表（`LiveOnly`）。一次 Run 的终态以 `session.completed` 的 `reason` 为准（`completed`/`failed`/`aborted`）；`session.error` 与之并列发出，被取消的 Run 同样带一条 `cancelled` 错误，客户端不应把它当作失败终态；有错误的运行里 `session.error` 紧跟在 `session.completed` 之后，再往后是状态事件（顺序见 [Agent Runtime 事件设计](execution-and-scheduling/agent-runtime-events.md) 第 7 节）。新实例创建完成时对外状态已经是 `busy`，状态机没有 `idle → busy` 迁移，因此首次 Run 只补发一条 `session.status(busy)`，不产生 `session.state_changed`。

事件 ID 为 `evt_<sequence>`，兼容旧协议。sequence 在当前总线实例内单调递增，上限为 `i64::MAX`；初始参考 ID 为 `evt_0`，第一条事件为 `evt_1`。总线重建后序号重新开始，ID 不保证跨实例唯一，也不是持久投递确认。epoch 作为独立的实例身份保留，不再拼入 ID；它使用系统随机源生成 128 位身份，编码为 32 位小写十六进制，随机源失败则启动失败。不依赖 epoch 文件。

durable 另有稳定 `sourceID`、单调 `sourceSequence`。来源序号在 JSON 传输中使用十进制字符串，避免 JavaScript 大整数失真。它与业务会话序号、传输序号分别使用，不能相互代替。

业务事件不再使用 `SessionRoutingContext` 或 `ownerID`。`core_contracts::sse_event::SessionEventArgs<T>` 包含 `session_id: String`、`directory: Option<String>` 和 `properties: T`。映射层将 directory 放进事件 payload；有目录时按目录分发，没有目录（包括 null、空字符串或空白）时进入全局 SSE，不受事件类型白名单限制。这个规则也适用于分片事件；有目录的既有分片仍走会话定向通道。HTTP 访问授权与快照权限校验独立保留。

```rust,ignore
SessionEventArgs {
    session_id: session_id.clone(),
    directory: Some(directory.clone()), // None 表示全局事件
    properties: MessageCompactDeltaProperties { text: "hello".into() },
}
```

## 3. 发布、确认与顺序

```text
业务状态 + outbox 在同一事务提交
→ 按 source_sequence 读取待投递事实
→ durable 串行分配序号、写回放表并确认 outbox
→ 更新缓存和 durable 提交水位
→ 广播
→ 锁外执行 listener
```

发布返回 `Persisted` 或 `LiveOnly`。只有 `Persisted` 表示持久提交，允许确认 outbox。写库失败时保留待投递事实、通知连接降级，并拒绝成功的快照屏障；恢复后重试。不能用日志代替失败信号。

已确认 source ID 的重试返回原确认；LiveOnly 的重试可能再次实时通知，消费者按来源序号去重。最早未确认事实阻止屏障越过，后续事实不能掩盖缺口。

SQLite 在确认事务内要求来源为最早未确认项；直接发布同样受此约束，乱序返回 SourceOutOfOrder，不确认来源、不广播。生产持久模式下 LiveOnly 不进入持久回放缓存、不推进提交水位；显式内存测试模式仅维护易失的回放水位。

分配序号和 durable 提交水位分开。transient 与等待写库的事件不推进持久游标。durable 提交顺序与广播顺序一致；transient 走会话定向通道，不等待 durable 写库。

## 4. 回放与恢复

连接先订阅实时广播，再发 connected，然后处理 `Last-Event-ID`。同运行且缓存覆盖完整时走缓存，否则查询 SQLite。缓存保存淘汰水位，不能仅凭游标事件仍在缓存便认定中间事件齐全。

SQLite 检查游标是否保留与读取后续事件必须处于同一读事务，覆盖全局和会话回放，不能依赖调用方串行锁代替存储快照。

非法、超前、跨 epoch 或窗口失效的游标触发 `server.replay_truncated`，不会把错误的大序号留作实时去重水位。持久化降级时同样通知重置。消费者收到后清除临时预览并重新读取权威快照。

回放策略为 `Always`、`CheckPending`、`Never`。审批请求使用 CheckPending，业务 gate 复验当前仍待处理且未过期；已处理或过期请求不重复弹出。无 gate 确认则不回放，挂起状态仍可从快照恢复。

### 权威快照屏障

1. 消费者先建立 SSE，保留连接上的事件。
2. 来源适配器在同一数据库读事务中读取状态和 outbox 高水位 H。
3. 等待 H 以内的事实全部获得持久确认，再返回本次运行的游标 C、H 和状态。
4. 消费者用快照重建投影，跳过 source sequence 不大于 H 的事实，继续应用更新。

快照覆盖会话、Turn、消息、工具结果、活动队列和未处理审批，并提供客户端既有 Session 投影。读取前和读取事务内校验业务事实完整性；发现损坏后复验隔离，返回 `409 session_recovery_required`。

屏障等待上限 5 秒。范围最多 1000 个会话，各投影最多 10000 条记录，总 JSON 最多 16 MiB；超限或不可用时失败，不返回部分状态。活动屏障持有保留租约，清理不能提前删掉 H 对应的确认映射。

## 5. HTTP 与路由

| 端点 | 用途 |
|---|---|
| `GET /api/v1/event` | 实例事件流；可选 directory、session_id、workspace |
| `GET /api/v1/global/event` | 全局生命周期流 |
| `GET /api/v1/event/snapshot` | 同范围权威快照和屏障 |

三者均通过现有读取凭据鉴权，响应不缓存。当前本机服务主体为 local-user；设备凭据仍受现有所有者及读取权限校验。显式 session/目录在建立连接前校验，失败返回 404；连接存续期间复验凭据和绑定范围。

实例 durable 流按所有者和 directory 硬过滤，session_id 额外接入该会话 transient 通道；同目录其它会话事实由消费者按 sessionID 软分流。workspace 当前仅保留参数，不提供隔离保证。

实例数据为 `{id, sourceID, sourceSequence, type, properties}`；全局数据为 `{directory, payload:实例数据}`。properties 保留 sessionID、可选 parentSessionID 及源头业务上下文。只有 durable 帧写 SSE `id:`，增量与传输信号均不写。

全局白名单仅含 `session.created`、`session.updated`、`session.archived`、`session.restored`、`session.deleted`、`session.next.deleted`、`server.instance.disposed`。缺目录的业务事件不得借进程事件豁免传播。

会话删除事务清除持久 SSE 副本和旧来源，生成最小删除通知；发布删除通知时清除该会话缓存。失效来源不能由在途重试重新持久化。绑定会话不存在或被隔离后终止连接。

会话关闭（`session/next/closed`）对客户端产生 `session.deleted`：关闭后会话不再可用，沿用它兼容既有客户端。会话删除（`session/next/deleted`）产生 `session.next.deleted`。两者都只带会话 ID。

## 6. 执行、容量与生命周期

异步端口使用有界工作队列，最多 128 个操作。同步 SQLite、回放 gate、完整性校验和维护在 blocking 工作线程执行；队列满返回 Busy。后台定期维护窗口，空闲时也执行清理。慢存储和慢 gate 不阻塞连接心跳。

listener、gate 锁外执行并隔离 panic；可撤销注册租约随业务域释放。已开始的同步回调允许完成，取消会阻止后续扫描。同步发布端口用于明确的阻塞场景；生产 durable 发布使用异步端口。

内存积压默认总量 50000、单会话 2500；durable 广播容量 4096，transient 定向容量 512。无接收者的增量不建通道。接收落后时发重置信号，由快照恢复最终状态。

回放表按 TTL、条数及自身分配字节治理；条数清理夹断负 LIMIT，TTL 只删除连续旧前缀。业务表和共享 WAL 不计作 SSE 表容量，不由 SSE 强制 checkpoint。已确认 outbox 按窗口策略清理；未确认事实保留，活动屏障保护映射。

生产必须配置持久化；显式禁用持久化时拒绝启动。故障期间保留降级状态，探测和容量复验成功后才能恢复。

Cordis 代次取消后拒绝新操作、排空已接纳发布和回调，释放注册与通道。服务停机、Edge 退役、设备撤权均终止连接；回放阶段同样响应取消。

## 7. 消费者与观测

SDK、Web、TUI 统一使用新 SSE 和屏障快照。SSE 恢复重建投影；临时预览在断线、终止、隔离时清除。传输元数据由适配器处理，传给既有 Token/工具投影的负载只包含业务字段。最终正文读取持久消息。

Rust SDK 的 subscribe_events 与 resume_events 均返回 ResumedSubscription：包含 snapshot、reset_projection 和 subscription。SSE 总是交付可重建的快照，不要求调用方旧游标与最新快照相等；调用方按重置标记应用快照，再消费后续事件。此返回类型替换原 subscribe_events 的 EventSubscription 返回值，仓内调用方同步迁移。

状态页提供总线活跃连接、排队、积压、定向通道、持久/实时确认、回放请求、缓存/存储回放次数、截断、落后和持久化降级状态。原有连接建立/关闭指标继续覆盖新 SSE。指标不含会话 ID 或正文。

状态接口 event_delivery.sse 的 active_connections 使用总线真实活跃流数；业务积压尚未采样时 sampled_connections 为 0，页面显示“积压未采样”，不得表示为无活跃连接或已观测到零积压。

实施状态及验收命令见 [交付清单](sse-event-bus-todo.md)。公开 Rust API 继续通过 [统一 API 入口](rust-cordis-api/index.html) 阅读。
