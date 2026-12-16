# SSE 总线：Cordis 全量发布 + 接收侧落盘（迁移过程）

目标形态：业务插件只发布带统一外层的领域事件（一次发布），归属和落盘全部收在
总线接收侧；客户端读取一律走 journal（账本），SDK 转换在输出侧完成。发布方不
等待落盘结果（fire-and-forget），失败由接收侧记日志报警，不向业务传播。

```
业务插件：emit 领域事件（信封 + 公开可见性标记）
      ↓ Cordis（进程内分发，业务订阅者照常收到）
总线接收侧 ingress：查可见性 → 查会话目录定归属 → 投影 → 落盘 journal
      ↓
journal（序号 / 水位 / 游标）→ 各连接按视图读取 → SDK 转换 → HTTP SSE
```

判断标准：每迁完一个生产者，它的 diff 里不应出现 `EventScopeBinding`。
语义铺开、句柄收拢。

## 迁移总表

| 事件 | 旧路径 | 状态 |
|---|---|---|
| 模型分片 `loop.llm_chunk_received` | 广播 + 投影二次发布 | **已迁**：一次发布，总线 ingress 落盘 |
| 内容块 `loop.llm_block_received` | 广播 + 投影二次发布 | **已迁**：同上 |
| 工具调用结束 `loop.tool_call_completed` | 广播 + 投影二次发布 | **已迁**：同上 |
| 工具进度 `loop.tool_call_progress` | 投影直写 | **已迁**：tool-runtime 纯发布，ingress 落盘并驱动实时预览 |
| 文件变更 `loop.tool_file_edited` / `loop.tool_file_watcher_updated` | 投影直写 | **已迁**：同上，一次变更两个视角各一条 |
| 模型实时流 `loop.live_token` / `loop.live_tool_phase` | transient 挂在 scope 上的 publish_sync | **已迁**：宿主只 emit，接收边界投影成原 wire 形态，客户端零感知 |
| 全局 / 配置事件 | Scope 直发 | 待迁（宿主统一发布口） |

## 已落地（增量 2：内容块、工具调用结束与 Scope 穿线拆除）

- **总线侧**：ingress 增加内容块与工具调用结束的接纳（共用一条落盘路径：
  可见性门禁 → 会话目录归属 → 投影 → 落盘）；不可渲染的块和被跳过的工具
  结果不发。投影只剩工具进度和文件事件两个分支。
- **业务侧（agent-runtime）**：`emit_block`、`notify_tool_completed` 改为
  纯发布；**整条 Scope 穿线拆除**——`loop_runtime/public_events.rs` 模块、
  `EventContext`（会话/轮次/公开三级作用域）、`engine.rs` 的会话绑定查找、
  `handle.rs` 的 `with_event_scope`、`ReplyEventEmitter` 的 scope 与取消
  令牌字段全部删除。运行失败不再因「会话未绑定事件作用域」发生。
- **契约**：`RuntimePublicEvent` 只剩 `ToolProgress` / `FileEdited` /
  `FileWatcherUpdated`（工具运行时仍在使用，等契约仓的类型化事件）。
- 验收标准达成：agent-runtime 的 diff 里不再出现 `EventScopeBinding`。

## 已落地（增量 1：模型分片）

- **总线侧**（sdk-integration）：
  - 新增 `sse_event_bus/ingress.rs`：类型化监听器统一接纳——可见性门禁、
    会话目录（`EventScopesService.session`）解析归属、`part_delta` 投影、
    `accept_sync` 落盘；失败只记日志（`public_chunk_rejected` /
    `public_chunk_append_rejected`），不回传发布方。
  - 宿主投影从 bootstrap 移入 `sdk_event_adapter/runtime_projection.rs`
    （`project_public_event`），总线与适配器共用同一份投影。
  - 单元测试：落盘正确性、三种拒绝路径（非公开 / 会话未绑定 / 无会话）、
    发布键（事件 uuid）去重。
  - 端到端测试（bootstrap）：挂完整服务 → 发一个类型化分片事件 →
    `/event` 收到 `message.part.delta` 且内容正确。
- **业务侧**（agent-runtime）：`emit_chunk` 只剩一次 `emit` + 可见性标记；
  删除二次发布和「落盘失败取消运行」逻辑。
- **契约**：`RuntimePublicEvent` 删除 `Chunk` 变体。
- 测试改造：agent-runtime `scoped.rs` 分片断言改为「类型化事件已发布」。

## 已落地（增量 5：实时流脱离 Scope 直写）

- **模型实时流不再挂在 Scope 上**：transient 的持久腿从 `binding.publish_sync`
  改为发布两个类型化事件（契约仓 `loop.live_token` / `loop.live_tool_phase`），
  接收边界投影回与原 wire 逐字段一致的属性（turnID/attemptID/streamSequence/
  occurredAt），发布键沿用 `{attempt}:{id}` 保留去重语义。
- **发布失败语义**：从「取消执行」改为记日志（与分片同决策）。
- **实时预览**：`live_progress` 的工具进度摄入从旧投影的 `record()` 搬进
  `AcceptedProgress::ToolProgress`，投影闭包只负责落盘投影。
- 依赖契约提交 `248defb`（在 `f68e98c` 之上），合入后锁文件指向新提交。

## 已落地（增量 6：账本存信封，翻译归出口）

- **写入侧不再投影**（本次架构纠正）：总线 8 个领域监听（分片、内容块、
  工具结束 / 进度、文件变更双视角、实时流）收到的 `EventEnvelope<P>`
  原样落盘——journal 记录的事件名是领域事件名（`agent-runtime/loop.*`），
  载荷是业务载荷，wire 格式不再固化进账本。总线对业务零知识：入口只做
  信封门禁（可见性、会话归属、目录解析），不看载荷内容。
- **读侧 SDK 转换**（sdk-integration `conversions/runtime.rs`）：按记录的
  事件名分发，8 个领域名各配一个转换函数——反序列化业务载荷、复用 wire
  投影、产出 SDK 帧。投影无输出的事实（被跳过、结果未知的工具调用）
  在这里跳过（入账但不外发）；旧 wire 名记录没有对应转换，保持原样直通，
  历史数据回放输出不变。
- **时间确定性**：wire 帧的时间字段（`time` / `timestamp` / `occurredAt`）
  一律取信封时间戳。投影挪到读侧后不再取当前时间，同一条记录每次回放
  输出一致。
- **大输出外置适配**（bootstrap `media_content.rs`）：会话媒体提取在写侧
  最后一次改写载荷（这是存储关注点，不是翻译），新增领域载荷路径——
  工具进度 `output`/`full_output`、工具结束 `result` 输出与错误详情；
  旧 wire 路径保留（内核投影与 session 映射仍是 wire 写入方）。
- **目录登记换血**：准入目录不再登记无写入方的 wire 名
  （`message.part.delta`、`session.next.tool.progress`、`file.edited`、
  `file.watcher.updated`），改为 8 个领域事件名；`message.part.updated`
  与 hook 两名保留（仍有 wire 写入方）。
- **验收**：`typed_model_chunks_reach_the_workspace_stream` e2e——业务只
  emit 领域信封，账本记领域名，SSE 出口输出逐字段与迁移前一致的 SDK 帧。

## 未落地（按优先级）

1. **hook 审计事实**：`RuntimePublicEvent` 只剩 `HookExecution` /
   `HookOutput` 两个变体走旧投影（hook-management 生产）；契约仓登记
   类型化事件后按同款迁移，迁完删除 `RuntimePublicEvents` 投影整条路径。
2. **全局 / 配置事件**：宿主统一走一个极小的发布口（也是 emit 一个信封
   事件），随后删除生产者直写 journal 的 API。
3. **清理**：`event_scopes.rs` 的 publish 家族与它自己的 1024 单写通道
   （现在只用于串行化 emit，真正落盘已归总线队列）在工具事件迁移后整体
   删除；`EventScopesService` 瘦身为 bind / release / 查归属三件事。
   scope 侧的 128 许可与「满了就等」的新语义不一致，届时一并裁决。

## 已落地（增量 4：满了就等 + 额度随排空速率伸缩）

- **溢出策略改为等待**（已拍板）：队列满时发布方原地等待，不再返回
  Busy。背压顺着 Cordis 的同步回调顶回生产者，系统收敛到写入线程的
  速度；持续过载属于容量问题，交给物理扩容。异步发布方（`append_async`）
  转到阻塞线程池等待，不占异步工作线程；同步发布方在 tokio 多线程环境
  下先 `block_in_place` 腾挪任务再等。
- **额度动态化（credit）**：在途容量不再是常数。写线程按排空速率的滑动
  平均估计「目标等待时间内能消化多少条」（Little 定律），据此有节制地
  伸缩——磁盘快则额度大、缓冲深；磁盘慢则额度小、背压早。预热 8 批不
  调节；单次调节幅度不超过 25%，避免速率抖动打摆；上下限可配置
  （`EventBusOptions`：容量上限 1024 / 下限 16 / 目标等待 250ms）。
  缩容只拦后续接纳，已入队照常处理；扩容立即放行等待者。
- **关闭语义补全**：最后一个 `EventBus` 引用消失时关闭队列，写线程清尾
  退出，线程不再泄漏（原实现依赖通道断开）。
- **修一个并发 bug**：条件变量通知原先不持锁，存在「已检查未入睡」窗口
  的丢唤醒；所有唤醒改为持锁通知。
- **观测扩展**：`write_queue_stats` 新增背压等待次数（`waits`）与排空
  速率（`drain_per_second`）；容量字段反映当前动态额度。

## 已落地（增量 3：接收侧统一队列 + 批量落盘）

- **Journal 批量追加**（`agent-event-journal`）：`append_batch` 一次锁定、
  批内连续分配序号、整批一次 fsync（WAL group commit）。批内同键去重与
  冲突判定；无效请求只影响自己。单条 `append` 是批量接口的单元素包装，
  行为不变（既有 16 项日志测试全数通过）。
- **总线统一写入队列**（sdk-integration `bus.rs`）：删除原先各自独立的
  1024 异步通道、128 许可信号量和追加互斥锁；所有写入（ingress、
  `accept_sync`、`append_async`、身份路径 `append`）排进一条有界队列
  （默认 1024，满返回 Busy）。专职写入线程攒批：队列排空即提交、条数与
  字节封顶；单写线程天然串行，通知不再需要锁。
- **回执语义不变**：同步与异步等待方都在批次刷盘后拿到结果（仍是
  「已持久化」）；fire-and-forget 入口（`enqueue_publication`）供不等待
  的发布方使用。
- **背压可观测**：`SseEventBusObservation.queued_operations` 现在是真实
  队列深度；新增 `SseEventBusService::write_queue_stats()`（排队深度、
  容量、提交条数、批次数、最近批次大小）。
- **压测**：`bench_write_queue_throughput`（ignored，需 --release 手动跑）
  覆盖串行 / 突发 / 大载荷；保序回归 32 连发与 200 条突发全落盘为常规测试。
  实测（本机）：串行 560 条/秒（批大小 1，逐条 fsync 上限不变）；突发
  1024 在途 32,146 条/秒（平均批 253）；4KB 载荷 12,797 条/秒——突发
  负载约 57 倍提升，flint.md 的 10~100 倍假设在突发场景兑现。

## 依赖与风险

- **框架假设**：Cordis 监听器同步分发且按 emit 顺序（顺序契约压在这上面）。
  建议记入 Cordis followup 台账；框架若改异步分发，这里是雷区。
- **归属信任模型已变**：从「宿主签发的 Scope」变为「Cordis 可信 + 会话目录
  校验」。会话未绑定的分片直接丢弃，不降级为全局。
- **可靠性语义已变**：落盘失败不再停止执行（已拍板，报警器保留）。重开
  后的去重靠发布键（事件 uuid）。
- **兼容**：journal 里新旧格式并存（8 个领域事件存信封；内核投影、session
  映射、hook 与 permission 旧路径仍写 wire 名），读侧按事件名分流：领域名
  走翻译、wire 名直通，混合历史回放输出一致（由现有测试覆盖）。

## 验收要点（全量迁移完成时）

- 每个生产者迁移后 diff 零新增总线符号；
- 同源事件序号严格递增；断线按游标续读不重不漏；
- 关闭重开 journal 后，发布键去重生效，事件不丢不重；
- 全局事件一条记录、三处订阅各见一次；
- 混合新旧格式的历史回放输出一致。
