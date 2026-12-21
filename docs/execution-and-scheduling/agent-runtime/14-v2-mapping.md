# AgentRuntime 设计：V2 实现映射与命名

> 本文是 [AgentRuntime 详细设计 V1.3](../agent-runtime-design.md) 的一部分，包含原设计文档的第 16 章。各章内容原样保留，章节编号沿用拆分前的设计文档。

## 16. V2 实现映射与命名

本章记录 V2 源码对 V1.3 名词的落地方式：§16.1 是后缀词表，§16.2 是旧名到新名的映射，§16.3 列出 V2 与 V1.3 已确认的行为差异。除本章列出的差异外，正文的语义、不变量与阶段划分仍然有效。

### 16.1 后缀词表

| 后缀 | 含义 | 生命周期 | 例子 |
|---|---|---|---|
| `Ctx` | 跨 Run 稳定、只读的共享上下文 | 实例创建到销毁 | `AgentCtx = Arc<AgentContext>` |
| `Handle` | 调用方持有的能力句柄，指向固定代次/固定 Run | 可长于被控对象 | `AgentHandle`、`LoopHandle` |
| `Instance` | 有身份、有状态、有生命周期的活体对象 | 实例 | `AgentInstance` |
| `Options` | 调用方传入、规范化前的构造输入 | 单次请求 | `AgentOptions` |
| `Config` | 部署期不可变的运行时配置 | Runtime | `RuntimeConfig` |
| `Disposition` | 对受理/控制请求的即时判定，不含终态结果 | 单次调用 | `RunDisposition`、`AbortDisposition` |
| `Receipt` | 已受理的证明，携带标识 | 单次调用 | `RunAgentReceipt`、`AbortReceipt` |
| `Report` | 一次 Run/Submission 的终态结果 | 结算后 | `LoopReport`、`RunReport`、`SubmissionReport` |
| `Snapshot` | 某一时刻的只读观测 | 即用即弃 | `AgentSnapshot`、`LoopSnapshot` |
| `Record` | 已结算、需保留或审计的事实 | 可后查 | `SettlementRecord`、`ContinuationRecord` |
| `Entry` | 映射中的条目（已发布实例或进行中的创建） | 映射项 | `entries` 项、`CreationSlot` |
| `Key` | 查找键 | 调用 | `ReportKey` |
| `Slot` | 按会话共享的创建槽位 | 创建期 | `CreationSlot` |
| `Future` | 共享的创建结果 | 创建期 | `CreationFuture` |
| `Stage` | 单次 Run 内部进度 | 单次 Run | `RunStage` |
| `Lifecycle` | 实例/运行时生命周期 | 对象全程 | `InstanceLifecycle`、`RuntimeLifecycle` |
| `Delegate` | 由组合根注入的服务适配器 | 运行时 | `SessionDelegate` |
| `Factory` | 每 Run/实例的构造器 | 运行时 | `LoopFactory` |
| `Api` | 对外业务接口契约 | Runtime 代次 | `AgentRuntimeApi` |
| `Controller` | 实现契约、持有 ctx 与内部调度服务的门面 | Runtime 代次 | `AgentRuntimeController` |
| `Service` | 内部调度实现，不实现对外契约 | Runtime 代次 | `AgentRuntimeService` |
| `Plugin` | Cordis 插件适配对象，实现 `Plugin` 并发布服务 | 插件代次 | `AgentRuntimePlugin`、`LlmRuntimePlugin` |

规则：

- 构造期用 `Options/Slot/Future`；运行期用 `Instance/Handle/Worker`；销毁期用 `Closing/Closed/Disposed/Report`。
- 同一概念按形态分名：`AgentOptions`（输入）→ `AgentContext`（规范化快照）→ `AgentInstance`（活体）→ `AgentSnapshot`（观测）→ `SubmissionReport`（终态）。
- 禁用 `data/result/tmp/item/value` 这类泛词；局部变量也要能读出对象或动作。

### 16.2 类型映射

| 旧名 | 新名 | 说明 |
|---|---|---|
| `Directory<H>` | `AgentRegistryHandle<H>` | `Arc<Mutex<AgentRegistry<H>>>` |
| `Registry<H>` | `AgentRegistry<H>` | 会话映射与门禁 |
| `Entry<H>` | `entries` 项 / `CreationSlot<H>` | 已发布实例 / 进行中的创建 |
| `SessionSlot` | `SessionId` | 会话查找键 |
| `Creation<H>` | `CreationSlot<H>` | 字段 `agent_options`、`tokens`、`result`、`task` |
| `Reservation<H>` | `CreatorGuard` | 创建者丢弃时取消 `aborted` 令牌 |
| `Acquired<H>` | `InstanceAcquisition<H>` | `Live` / `Join` / `Create` |
| `acquire` | `acquire_instance` | 注册表入口 |
| `Instance<H>` | `AgentInstance<H>` | 字段 `agent_context`、`session_id`、`agent_options`、`runtime_config`、`snapshot_updates`、`worker_wakeup`、`worker_task` |
| `State<H>` | `InstanceState<H>` | 字段 `lifecycle`、`fault`、`active_run`、`followup`、`steer`、`settled_reports`、`report_waiters`、`next_submission_seq`、`next_run_seq`、`snapshot_version` |
| `Active<H>` | `ActiveRun<H>` | 字段 `run_id`、`submission_id`、`stage`、`cancellation_token`、`pending_prompt`、`loop_handle`、`abort_requested`、`consumed_steers` |
| `Accepted` | `AcceptedInput` | 字段 `submission_id`、`kind`、`sequence`、`prompt` |
| `InputKind` | `QueueKind` | `Steer` / `Followup` |
| `submit` | `accept_input` | 实例/运行时受理 |
| `start` | `begin_run` | 分配 RunId 并预建活动槽 |
| `publish` | `publish_snapshot` | 实例快照发布 |
| `record` | `record_settlement` | 写入终态 |
| `prune` | `prune_expired_reports` | 过期回收 |
| `drain_queue` | `settle_pending_inputs` | 队列结算 |
| `request_abort` | `request_abort` | 保留，语义已清楚 |
| `begin_close` | `begin_shutdown` | 实例关闭 |
| `join` | `join_worker` | 等待 worker |
| `check_open` | `ensure_accepting` | 状态门禁 |
| `check_admission` | `check_acceptance` | 实例受理检查 |
| `verify_generation` | `verify_current_generation` | 句柄代次校验 |
| `wait_report` | `await_report` | 等待终态 |
| `Key` | `ReportKey` | `Submission` / `Run` |
| `work` | `run_worker` | worker 入口 |
| `execute` | `execute_run` | 一次 Run 执行 |
| `settle` | `settle_run` | 折算与结算 |
| `InMemorySession` | `InMemorySessionDelegate` | 实现 `SessionDelegate` |
| `AgentRuntime`（六字段调度器） | `AgentRuntimeService<F, S>` | 字段 `ctx`、`runtime_id`、`runtime_config`、`loop_factory`、`session_preparer`、`conversation_history`、`instance_directory` |
| `AgentRuntime`（服务） | `AgentRuntimeController { ctx, service }` | 实现 `AgentRuntimeApi`；业务入口由 Controller 暴露 |
| `AgentService` | （合并进 `AgentRuntimeController`） | 不再单独存在 |
| `with_model(&self, ...)` | `LlmRuntimePlugin` 发布 `LlmRuntimeService` | Loop 在模型请求阶段通过 `plugin_ctx` 解析 |
| `Factory`（插件适配器） | `AgentRuntimePlugin` | 仅类型改名；适配器入口在 `src/plugin.rs`，不再与 `LoopFactory` / `AgentFactory` 混名 |

公共契约名、`AgentRuntimeController`、`AgentRuntimeService`、`AgentHandle`、`LoopFactory`、`LoopHandle`、`LoopContext`、`LoopReport` 保持不动。

### 16.3 V2 与 V1.3 的已知差异

- **常驻 worker。** `AgentInstance::new` 在构造时 `spawn` 唯一 worker，worker 用 `Notify` 等待输入并常驻；`InstanceState` 没有 `worker_active` / `worker` 字段。V1.3 §8.1 的“空即退出、按需拉起”尚未实现。
- **创建顺序为先会话、后实例。** 创建者路径先 `prepare_session`（受 `creation_timeout` 约束），成功后才在注册表锁内构造 `AgentInstance` 并发布；V1.3 §5.1 的“先实例、后会话”未实现。构造是本地同步动作且不可失败，因此差异只影响 `creation_timeout` 的覆盖范围。
- **`creation_timeout` 只覆盖会话准备。** 实例构造不单独计时；`CreationTimeout` 表示会话准备超时（`prepare_session` 外层 `timeout`）。
- **`AgentFactory` 已内联。** V2 没有独立的 Factory 类型，等价的规范化与构造是 `AgentRuntimeService::normalize_request` + `AgentInstance::new`；按会话共享的创建 future 与 `CreatorGuard` 保留了创建期的并发收敛语义。
- **Controller / Service / Instance 三层。** `AgentRuntimeController` 是唯一注册的 Cordis 服务并实现 `AgentRuntimeApi`；`AgentRuntimeService` 只提供内部调度函数（不实现契约）；`AgentInstance` 持有 `ctx` 执行单会话 Run。接口契约位于 `core-services/src/execution-and-scheduling/runtime.rs`（`AgentRuntimeApi`）；实例句柄留在插件内部。
- **Cordis 上下文沿链路下传。** `PluginRunContext` 由 Controller 传给 Service，再随实例交给 worker；契约 `AgentContext` 保持纯数据与可序列化，不携带框架对象。
- **模型是可选的 Cordis 服务。** 宿主可在挂载 Controller 前以 `codeagent.agent-runtime.llm` 发布 `LlmRuntimeService`。Loop 在请求阶段查找服务，缺席时以零次模型调用完成。
- **宿主接入边界。** V1 持久 Turn 内核与后台派发循环已移除。`bootstrap-runtime/src/scheduler.rs` 通过队列接收审批续期请求，维护和停机时等待在途请求结束。宿主不再轮询活动 Turn，也不再通过旧调度器重试或恢复 Turn。V2 Runtime 在宿主中服务 `/api/v2/session/{id}/prompt_async`、`/api/v2/session/{id}/abort` 与只读的 `GET /api/v1|v2/session/status`。状态接口只读 `AgentSnapshot.agent_state.status`：`idle` / `busy` / `requires_action` 由 Runtime 状态机按实例事实与 Run/Loop 算出，本层不做二次判定；`requires_action` 对应 `permission.asked` 已到达、该会话的待审批计数尚未归零。V2 只保留进程内 `run_agent` 一条运行入口，宿主持久 Turn 的接入待后续补齐。
