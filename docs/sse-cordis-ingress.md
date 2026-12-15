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
| 工具进度 | 投影直写（无类型化事件） | 阻塞：需契约仓新增类型化事件 |
| 文件变更 `file.edited` / `file.watcher.updated` | 投影直写（无类型化事件） | 阻塞：需契约仓新增类型化事件 |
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

## 未落地（按优先级）

1. **接收侧排队 + 批量落盘**：见根目录 `flint.md`（Flink credit 流控）。
   所有入口共用一条有界队列、攒批 fsync；ingress 的 `accept_sync` 同步写
   是临时形态，队列化时统一替换。监听器是同步回调，入队若用阻塞式，
   背压可顺着 Cordis 顶回发布方（待批量刷盘落地后实测再定）。
2. **工具进度 / 文件变更**：契约仓（CodeAgentContracts）缺类型化事件，
   需要先在契约仓登记公开事件类型，再按同款迁移；生产者是 tool-runtime
   的 `progress_publication.rs` / `file_edit_publication.rs`。完成后删除
   `RuntimePublicEvents` 投影整条路径。
3. **全局 / 配置事件**：宿主统一走一个极小的发布口（也是 emit 一个信封
   事件），随后删除生产者直写 journal 的 API。
4. **清理**：`event_scopes.rs` 的 publish 家族、128 许可、两条 1024 单写
   通道在队列化后整体删除；`EventScopesService` 瘦身为 bind / release /
   查归属三件事。

## 依赖与风险

- **框架假设**：Cordis 监听器同步分发且按 emit 顺序（顺序契约压在这上面）。
  建议记入 Cordis followup 台账；框架若改异步分发，这里是雷区。
- **归属信任模型已变**：从「宿主签发的 Scope」变为「Cordis 可信 + 会话目录
  校验」。会话未绑定的分片直接丢弃，不降级为全局。
- **可靠性语义已变**：落盘失败不再停止执行（已拍板，报警器保留）。重开
  后的去重靠发布键（事件 uuid）。
- **兼容**：journal 里新旧格式并存（分片是新写入路径，其余事件仍是投影
  路径），读取和回放两条路径输出保持一致（由现有测试覆盖）。

## 验收要点（全量迁移完成时）

- 每个生产者迁移后 diff 零新增总线符号；
- 同源事件序号严格递增；断线按游标续读不重不漏；
- 关闭重开 journal 后，发布键去重生效，事件不丢不重；
- 全局事件一条记录、三处订阅各见一次；
- 混合新旧格式的历史回放输出一致。
