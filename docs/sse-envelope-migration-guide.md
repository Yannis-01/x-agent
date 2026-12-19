# SSE 事件统一入口（第五入口）迁移指南

> 面向后续把旧入口事件搬进统一入口的同学。
> 配套清单：`docs/superpowers/plans/2026-12-17-sse-envelope-unification-checklist.md`
> 本文是操作手册，不随库提交；规则冲突时以清单和代码评审为准。

## 一、终态一句话

以后只有**一个入口**：插件把事件装进统一信封（`EventEnvelope`）→ 经自己的作用域 emit → 插件激活时在注册器（`EventMapping`）登记一条「这个事件发 SSE、实例级/全局发」→ 发布器按信封外层路由 → 信封整只进账本 → SSE 发送前才翻译成对外格式。

四个旧入口（旧闭包映射、总线自挂监听、内核接缝、直写口）逐个搬进来，搬完封死。

## 二、五个核心概念

| 概念 | 是什么 | 在哪 |
|---|---|---|
| 统一信封 | 事件外包装：编号(uuid)、事件名、时间、会话/工作区归属、可见范围、载荷 | `core-domain-events` 契约仓（`core_contracts::sse_event::PublicEventEnvelope` 即它的 Value 形态） |
| 发送范围 | `EventDelivery::Instance`（只按信封路由）/ `Global`（全局流一份，每个实例流也各一份） | `core-runtime-services` 的 `public_events` |
| 注册器 | `EventMapping::<E>::envelope(delivery)`（Args 是 Value 信封）或 `envelope_typed(delivery)`（Args 是 typed 信封）。**注册＝声明**，不写投影、不写路由 | 同上；映射经 `PublicEventMappingService` 在插件激活时登记 |
| 发布键 | `{信封编号}:{接收者}`。同一条事实重发只落一次账 | 发布器实现：sdk-integration `plugin/public_events.rs` |
| 账本与 wire | 账本保存信封。在 `sdk_event_adapter/conversions/` 下各领域文件的 `ADAPTERS` 中登记事件名和转换函数，`mod.rs` 汇总并检查重名，SSE 发送前转换 | conversions 目录 |

## 三、单个事件的迁移配方（四步）

以 `todo.updated` 为例（已迁的 8 条 agent-runtime 事件同理）：

1. **事件定义改成信封**：

```rust
impl Event for TodoUpdated {
    const NAME: &'static str = "todo.updated";
    type Args = EventEnvelope<TodoUpdatedProperties>; // typed 信封
    type Output = ();
}
```

2. **emit 侧构造信封**：编号用 UUIDv7 布局、时间用 RFC3339 毫秒。照抄现成实现：
`crates/core/plugins/tools-and-extensions/tool-task-list/src/plugin/event_envelope.rs`
（uuid 必须满足：36 位、第 15 位字符是 `4` 或 `7`、第 20 位是 `8/9/a/b`、连字符在第 9/14/19/24 位；时间戳必须形如 `2026-12-17T00:00:00.000Z`，共 24 字符。不满足会被账本整条拒绝。）

3. **注册改新形态**（插件激活时）：

```rust
EventMapping::<TodoUpdated>::envelope_typed(EventDelivery::Instance).into()
```

- 事件是会话/工作区级 → `Instance`；进程级（没有会话也没有工作区）→ `Global`。
- 载荷是纯 JSON 时用 `envelope`（Value 信封）；载荷是结构体时用 `envelope_typed`（映射内自动擦除成 JSON）。

4. **对外格式搬进翻译表**：原来闭包里的整形函数（改名、改字段名、拼外层字段）迁到
`crates/core/plugins/interfaces-and-services/sdk-integration/src/plugin/sdk_event_adapter/conversions/`
下的对应领域文件，在该文件的 `ADAPTERS` 中登记事件名和转换函数。只有新增领域时，才需要在 `mod.rs` 中声明模块并汇总它的 `ADAPTERS`。**映射和插件里不许再出现对外格式。**

## 四、四个旧入口怎么接

**A. 旧闭包映射（约 40 条，大头）**
按第三节的配方逐条迁。旧闭包里做的三件事分别有去处：
- 选路由 → 删掉，路由由信封外层推导（信封 `session_id` 填对即可）；
- 整形载荷 → 搬进 conversions 表；
- 填 `parent_session_id` → 见第六节「待定项」。
一个业务域一个提交，迁完跑该域全部测试 + 混合账本守护测试。

**B. 总线自挂监听（agent-runtime 8 条，已双轨）**
已经走新路径（注册器映射与旧监听并存，同编号自动去重）。剩余动作只有拆旧轨：删 `sdk-integration/…/sse_event_bus.rs` 里 8 个自挂监听与 `ingress.rs` 的监听函数，跑吞吐守护测试（2000 条分片须保持 30 秒内）确认不回退。**不要**动 `ingress.rs` 里的 `AcceptedProgress` / `reconstruct_progress`——实时预览靠它。

**C. 内核接缝（kernel 5 条）**
白名单投影器（`agent-kernel/src/publish/projector.rs`）**保留在 emit 之前**——它是策略不是通道。改法：投影产物直接组装成信封事件 emit，经注册器登记；`SsePublicationBus` 接缝（`bootstrap/src/events/agent_kernel_sink.rs`）随之删除，幂等交给信封编号。

**D. 直写口（生命周期 4 条 + hook 2 条 + CatalogUpdated）**
发射方（宿主/runner 代码）改为：构造信封（进程级事件用 `Global`）→ 经 process binding 发 `publish_input`。然后删掉 `bus.append` 直写调用点：
`bootstrap-runtime/src/service/startup.rs`、`bootstrap-runtime/src/lib.rs`、`bootstrap-runtime/src/service/serving.rs`、`hook-management/src/exec/runner.rs`。
注意：迁成 Global 后这些事件会**新出现在实例流上**（既定语义），逐个确认消费方是否接受。

## 五、每次迁移的验证清单

- [ ] `cargo check --workspace --all-targets --locked`（基线破损除外：bootstrap-runtime 一处、tool-deferred-discovery 一处、sdk-integration sse_boundaries 两处、agent-runtime 一处，均为合并列车遗留）
- [ ] `python -B scripts/check_test_layout.py`、`python -B scripts/check_plugin_boundaries.py`
- [ ] 该域全部测试绿
- [ ] `mixed_journal_replays_consistently`（混合账本守护）绿
- [ ] 对外 wire 帧与迁移前**逐字节一致**（老客户端红线）

## 六、红线与常见坑

1. **别在映射或插件里写对外格式**——wire 逻辑只允许出现在 conversions 目录。
2. **信封外层就是路由**：`session_id` 填错 = 事件发错人；未绑定的会话会被静默丢弃（不报错，看 warn 日志 `public_envelope_session_unbound`）。
3. **同键不同载荷会被拒**：发布键是 `{编号}:{接收者}`，同一编号的事件重发时载荷必须一致，否则账本报冲突。
4. **旧记录永远合法**：不带信封的旧记录读侧自动补合成信封，wire 输出不变——不要为「统一格式」去刷旧数据。
5. **`envelope` 与 `envelope_typed` 别混用**：一个事件类型只能有一种 Args。
6. **待定项（D3）**：`parent_session_id` 放哪（信封 meta vs 发布器提取）尚未定案——迁 task-jobs / agent-coordination 之前必须先定；注意远端刚合入「会话生命周期事件带出父会话」相关改动，先对齐再动。
7. **性能**：逐 token 级事件迁移后跑一次 `chunk_envelope_throughput_stays_within_budget`。

## 七、现在到哪了（2026-12-17）

- 统一入口全链路已建成并提交（9 个提交，master）。
- 8 条 agent-runtime 信封事件已双轨接入（新旧两路同键去重）。
- 下一步：拆旧轨（B 的收尾）→ A 按域搬 → C/D 收口 → 门禁锁死。
