# AgentRuntime 设计附录：属性定义

> 本文是 [AgentRuntime 详细设计 V1.3](../agent-runtime-design.md) 的一部分，包含原设计文档的 15.3 节。各章内容原样保留，章节编号沿用拆分前的设计文档。

### 15.3 属性定义

#### 15.3.1 标识与基础别名

| 类型 | 定义 | 含义 | 阶段 |
|---|---|---|---|
| `RuntimeId` | 不透明字符串 | Runtime 实例标识，插件激活时生成 | S0–⑦ |
| `AgentId` | 不透明字符串 | 业务 Agent 身份，由调用方分配 | ①–⑦ |
| `AgentType` | `String` | Agent 类型标签，用于策略与观测（契约当前为字符串） | ①–⑦ |
| `ToolName` | `String` | 工具名（契约当前为字符串） | ①–⑤ |
| `SessionId` | 不透明字符串 | 会话路由键，也是会话插件的查找键 | ①–⑦ |
| `AgentInstanceId` | 不透明字符串 | Runtime 内唯一；区分同一 Session 的新旧代际（只先后、不并存） | ①–⑦ |
| `RunId` | 不透明字符串 | 单次 Run 标识，与 Loop 的运行资格绑定 | ④–⑥ |
| `SubmissionId` | 不透明字符串 | 每条已受理输入的标识 | ④–⑥ |
| `AgentCtx` | `Arc<AgentContext>` | 实例上下文的共享句柄 | ①–⑥ |
| `AgentExtras` | `BTreeMap<String, Value>` | 按命名空间划分的扩展数据 | ①–⑤ |
| `settled_reports` | `VecDeque<(Instant, SubmissionReport)>` | 有界完成记录，供 `wait` 命中 | ⑥–⑦ |
| `report_waiters` | `HashMap<SubmissionId, watch::Sender<Option<SubmissionReport>>>` | 未结算输入的等待者，结算时 `send_replace` | ④–⑥ |

标识的唯一性由 Runtime 保证，不承诺单调递增整数形式；V2 的字符串格式见 §3。

#### 15.3.2 `RunAgentRequest`（阶段 ①–④）

| 字段 | 类型 | 含义 |
|---|---|---|
| `session_id` | `SessionId` | 路由键：找实例、找会话 |
| `prompt` | `Prompt` | 本次模型输入（一次性） |
| `agent_options` | `AgentOptions` | 实例配置；实例已存在时由准入 waterfall 按「非空即刷新」合并，只有身份字段冲突返回 `AgentOptionsConflict` |
| `steer` | `Option<bool>` | 是否插队，`None` 按插队处理；只有实例正在运行时影响入哪条队列 |

#### 15.3.3 `Prompt`（阶段 ④–⑤）

| 字段 | 类型 | 含义 |
|---|---|---|
| `text` | `String` | 输入正文；为空时入口校验拒绝 |
| `parts` | `Vec<PromptPart>` | v2 结构化片段，Runtime 与 Loop 只透传，不解析；`text` 由 text part 合并，非文本 part 不影响现有装配 |

#### 15.3.4 `AgentOptions`（阶段 ①）

| 字段 | 类型 | 含义 |
|---|---|---|
| `agent_id` | `AgentId` | 业务身份；根 Agent 与子 Agent 各自分配 |
| `parent_agent_id` | `Option<AgentId>` | 父 Agent 关联；与 `agent_id` 相同则拒绝 |
| `agent_name` | `String` | 展示名，参与日志低基数标签 |
| `agent_type` | `String` | 类型标签，供策略与观测使用 |
| `system_prompt` | `String` | 实例级 System Prompt，允许为空 |
| `extras` | `AgentExtras` | 扩展数据，缺省空对象 |
| `tool_policy` | `Option<ToolPolicy>` | 工具名单；缺省表示不额外限制 |
| `model` | `Option<ModelRef>` | 模型选择；未指定时快照为空，由模型服务解析会话或部署默认模型 |

#### 15.3.5 `ToolPolicy`（阶段 ①→⑤）

| 字段 | 类型 | 含义 |
|---|---|---|
| `allow` | `Option<Vec<String>>` | `None` = 不额外限制；`Some([])` = 禁用全部；`Some([..])` = 仅允许列表内 |
| `deny` | `Vec<String>` | 始终从允许集合剔除；`deny` 优先于 `allow` |

Runtime 只做规范化（去重、排序、剔除空名）；工具解析、权限判定与执行并发不在 Runtime。

#### 15.3.6 `RuntimeConfig`（阶段 S0）

| 字段 | 类型 | 含义 |
|---|---|---|
| `max_instances` | `usize` | 活跃实例上限，超出返回 `InstanceLimit` |
| `max_pending_inputs` | `usize` | 单实例队列上限，超出返回 `QueueFull`（V2 直接读实例持有的 `RuntimeConfig`） |
| `creation_timeout` | `Duration` | 会话准备时限，超出返回 `CreationTimeout`（V2 的实例构造不在计时内） |
| `drain_timeout` | `Duration` | dispose / shutdown 等待 worker 退出的时限 |
| `outcome_retention` | `Duration` | 完成记录保留期，过期返回 `ReportExpired` |
| `outcome_capacity` | `usize` | 每实例完成记录条数上限 |
| `default_model` | `ModelRef` | 契约保留字段；Runtime 不读取，未指定模型时由模型服务解析 |
| `default_tool_policy` | `ToolPolicy` | `AgentOptions.tool_policy` 的缺省值（默认不额外限制） |

#### 15.3.7 `AgentContext`（阶段 ①–⑤）

| 字段 | 类型 | 含义 |
|---|---|---|
| `identity` | `AgentIdentity` | 运行时、会话与实例三元组；替代 V1.3 的顶层 `session_id` / `runtime_id` / `agent_instance_id` |
| `generation` | `u64` | Runtime 分配的实例代次序号；同一 Session 重建实例时递增 |
| `agent_id` | `AgentId` | 规范化后的业务身份 |
| `parent_agent_id` | `Option<AgentId>` | 父 Agent 关联 |
| `agent_name` | `String` | 展示名 |
| `agent_type` | `String` | 类型标签 |
| `system_prompt` | `String` | 实例级 System Prompt |
| `extras` | `Option<AgentExtras>` | 扩展数据；未声明时为 `None` |
| `tool_policy` | `Option<ToolPolicy>` | 规范化后的工具名单；未声明时为 `None` |
| `model` | `Option<ModelRef>` | 模型快照；未指定模型时为 `None` |

`AgentContext` 是纯数据：不含 prompt、会话历史、LoopContext、服务端口或回调。

#### 15.3.8 `AgentIdentity`（阶段 ⑦）

| 字段 | 类型 | 含义 |
|---|---|---|
| `runtime_id` | `RuntimeId` | 所属 Runtime |
| `session_id` | `SessionId` | 会话 |
| `agent_instance_id` | `AgentInstanceId` | 实例代际 |

用于事件、快照、日志的身份三元组；`AgentContext::identity()` 生成。

#### 15.3.9 `CreationSlot` / `CreationTokens`（阶段 ①–③）

`CreationSlot`：

| 字段 | 类型 | 含义 |
|---|---|---|
| `agent_options` | `AgentOptions` | 本次创建的规范化配置；`Join` 请求的配置必须与之一致 |
| `tokens` | `CreationTokens` | 代次与三条取消来源 |
| `result` | `CreationFuture<H>` | `Shared<BoxFuture<Result<(Arc<AgentInstance<H>>, RunAgentReceipt), AgentError>>>`；等待者共享同一结果 |
| `task` | `Mutex<Option<JoinHandle<()>>>` | 守卫任务：无条件轮询 `result`，保证取消后也能完成清理 |

`CreationTokens`：

| 字段 | 类型 | 含义 |
|---|---|---|
| `generation` | `u64` | 本次创建的实例代际；防止迟到发布覆盖新实例 |
| `aborted` | `CancellationToken` | 创建者请求被丢弃 → `CreationInterrupted` |
| `closed` | `CancellationToken` | 会话在创建期间被 dispose → `ClosingDuringCreation` |
| `shutdown` | `CancellationToken` | Runtime 退役 → `RuntimeClosed` |

创建 future 结束前调用 `withdraw_creation`：仅当 `creating` 里仍是本代次时移除，避免旧创建撤销新条目。

#### 15.3.10 `InstanceAcquisition`（阶段 ①）

| 变体 | 负载 | 含义 |
|---|---|---|
| `Live` | `Arc<AgentInstance<H>>` | 实例已发布，直接复用 |
| `Join` | `Arc<CreationSlot<H>>` | 他人正在创建，等待同一 future 结果 |
| `Create` | `Arc<CreationSlot<H>>` | 本请求发起创建并拥有该 slot |

#### 15.3.11 `AgentInstance`（阶段 ①–⑦）

| 字段 | 类型 | 含义 |
|---|---|---|
| `agent_context` | `AgentCtx` | 实例上下文，跨 Run 共享 |
| `session_id` | `SessionId` | 实例所属会话；用于代次校验与摘除 |
| `agent_options` | `AgentOptions` | 规范化后的配置，供复用一致性校验 |
| `runtime_config` | `Arc<RuntimeConfig>` | 容量、超时与保留策略 |
| `state` | `Mutex<InstanceState>` | 全部调度事实；短临界区，不跨 `await` |
| `snapshot_updates` | `watch::Sender<AgentSnapshot>` | 快照发布通道 |
| `worker_wakeup` | `Arc<Notify>` | 唤醒常驻 worker |
| `worker_task` | `AsyncMutex<Option<JoinHandle<()>>>` | 常驻 worker 的 join 句柄；`dispose` 时等待 |

#### 15.3.12 `SessionDelegate` / `SessionData`（阶段 ②）

| 接口/类型 | 成员 | 含义 |
|---|---|---|
| `SessionDelegate` | `query_session(SessionQueryInput)` | 只查询存在性，返回 `Option<SessionData>`；不加载、不创建 |
| | `resume_session(SessionResumeInput)` | 把落盘数据加载到会话插件内存；成功返回 `SessionData` |
| | `create_session(SessionCreateInput)` | 在会话插件内存中新建会话；已存在时返回 `AlreadyExists` |
| `SessionData` | `session_id` / `exists` / `in_memory` | 会话标识、记录是否存在、是否已加载到内存 |

`SessionDelegateError` 分为 `Unavailable` / `NotFound` / `AlreadyExists` / `Failed(String)`：`query_session` 失败统一映射 `SessionUnavailable`；`create_session` 的 `AlreadyExists` 回退一次 `resume_session`、其余失败映射 `SessionCreateFailed`；`resume_session` 的 `NotFound` 映射 `SessionNotFound`、其余失败映射 `SessionLoadFailed`。

#### 15.3.13 `InstanceState`（阶段 ④–⑦）

| 字段 | 类型 | 含义 |
|---|---|---|
| `lifecycle` | `InstanceLifecycle` | 实例生命周期 |
| `fault` | `Option<AgentError>` | 故障标记（`run()` panic、报告身份不匹配等） |
| `followup` | `FollowupQueue` | 排队输入（FIFO）：`push` / `pop` / `insert_ordered` / `take_all` |
| `steer` | `SteerQueue` | 插队输入：`push` / `take_first` / `take_all`（下一轮上下文装配时一次性出队） |
| `active_run` | `Option<ActiveRun<H>>` | 当前 Run；空表示未占用 |
| `settled_reports` | `VecDeque<(Instant, SubmissionReport)>` | 有界完成记录，按写入顺序淘汰过期项 |
| `report_waiters` | `HashMap<SubmissionId, watch::Sender<Option<SubmissionReport>>>` | 未结算输入的等待者 |
| `next_submission_seq` | `u64` | `SubmissionId` 序号计数器 |
| `next_run_seq` | `u64` | `RunId` 序号计数器 |
| `snapshot_version` | `u64` | 快照版本，每次 `publish_snapshot` 递增 |

`InstanceState` 同时受 `std::sync::Mutex` 保护；worker 的存在与 join 由 `AgentInstance.worker_task` 持有，不在状态里重复记录。

#### 15.3.14 `InstanceLifecycle`（阶段 ③–⑦）

| 变体 | 含义 | 可做 |
|---|---|---|
| `Active` | 已发布，可接纳输入 | 执行、abort、wait |
| `Closing` | 正在清理 | abort（幂等）、dispose、只读查询 |
| `Closed` | 已关闭并移出映射 | 只读历史终态 |

#### 15.3.15 `AcceptedInput`（阶段 ④–⑤）

| 字段 | 类型 | 含义 |
|---|---|---|
| `submission_id` | `SubmissionId` | 本条输入的标识，回执与 `wait` 的键 |
| `prompt` | `Prompt` | 输入内容，被 worker 消费后移出队列 |
| `origin` | `InputOrigin` | 本条输入的来源：用户提交，还是插件生成。受理时确定，随输入交给 Loop |
| `limits` | `LoopLimits` | 本次 Run 的限额；未设置的项不施加对应上限 |

#### 15.3.16 `ActiveRun`（阶段 ④–⑥）

| 字段 | 类型 | 含义 |
|---|---|---|
| `run_id` | `RunId` | 本次 Run 标识 |
| `submission_id` | `SubmissionId` | 触发它的输入 |
| `stage` | `RunStage` | 本次 Run 的进度 |
| `cancellation_token` | `CancellationToken` | 协作取消令牌，随 `LoopInput.cancel` 交给 Loop |
| `pending_prompt` | `Option<Prompt>` | 待执行输入；被唯一 worker 取走后置空 |
| `loop_handle` | `Option<Arc<H>>` | `create` 成功后写入的句柄；`run()` 返回后随 `ActiveRun` 回收。进入续推占位时提前置空 |
| `abort_requested` | `bool` | 是否已受理针对本次 Run 的 Abort（调度事实，不改写结果） |
| `origin` | `InputOrigin` | 本次 Run 输入的来源，受理时确定 |
| `limits` | `LoopLimits` | 本次 Run 的限额，受理时确定 |
| `agent_context` | `Option<Arc<AgentContext>>` | 本次 Run 交给 Loop 的 Agent 上下文；Run 结束后的续推询问把它原样交给监听器 |

#### 15.3.17 `RunStage`（阶段 ④–⑥）

| 变体 | 含义 | 进入点 |
|---|---|---|
| `Pending` | 已分配 RunId 与取消令牌，worker 还没调用 `create` | `begin_run`：空闲受理时预留，或结算后为队首先行预留 |
| `Running` | `create` 已成功、`run()` 执行中，控制权在 Loop（宿主借用通道在交出输入后也进入此阶段） | `execute_run` 中 `create` 成功后；宿主派发在发送成功后 |
| `Finishing` | `LoopReport` 已返回，Runtime 正在写终态、唤醒等待者、回收 `ActiveRun` | `settle_run` 在取出 `ActiveRun` 之前 |
| `Continuing` | 终态已交付，正在询问插件是否续推；`ActiveRun` 留在活动槽位里，槽位保持占用 | `settle_run` 第一段末尾，这次 Run 满足续推询问的条件时 |

`Continuing` 不是一个对外状态：这段时间 Agent 保持 `Running`，对外状态是忙。续推被采纳时，活动槽位的阶段变为新 Run 的 `Pending`；续推被放弃时 `ActiveRun` 被回收。

#### 15.3.18 `RunInput`（阶段 ⑤）

| 字段 | 类型 | 含义 |
|---|---|---|
| `run_id` | `RunId` | 本次 Run 标识 |
| `submission_id` | `SubmissionId` | 触发输入 |
| `prompt` | `Prompt` | 本次输入 |
| `cancellation` | `CancellationToken` | 协作取消令牌 |

只在 `create` 前组装为 `LoopInput`，随句柄创建一次性使用，不持久保存；`LoopContext` 由 Loop 在 `run()` 内部构造。

#### 15.3.19 `RunReport` / `RunExit`（阶段 ⑤–⑥）

| 字段 | 类型 | 含义 |
|---|---|---|
| `run_id` | `RunId` | 与 `ActiveRun.run_id` 对齐 |
| `outcome` | `LoopOutcome` | `LoopReport.outcome` 原样透出：Completed / Interrupted / Stopped / Failed |
| `reply` | `Option<String>` | `LoopReport.reply` 直取 |
| `stop_reason` | `Option<StopReason>` | `LoopReport.stop_reason` 直取 |
| `turn_count` | `usize` | `LoopReport.turns.len()` |
| `usage` | `UsageSummary` | `LoopReport.usage` 直取 |
| `safe_exit` | `bool` | `run()` 正常返回且 `LoopReport.cleanup` 已完成、可释放且无错误；`false` 时实例置 `fault` |
| `errors` | `Vec<LoopError>` | `LoopReport.errors` 原样透出 |

`RunExit` 是一次 Run 的结算输入：`Report(RunReport)` 表示拿到报告；`StartFailed(LoopCreateError)` 表示未进入 Loop；`Unsafe(UnsafeExit)` 表示没有可用报告（`UnsafeExit { LateResult, WorkerPanic(JoinError) }`）。后两者不产生 `RunReport`；V2 的等价载体是 `execute_run` 的 `Result<Option<LoopReport>, AgentError>`，`StaleReport` / `WorkerFaulted` 分别对应身份不匹配与 panic。

#### 15.3.20 `RunAgentReceipt` / `RunDisposition`（阶段 ④）

| 类型 | 字段 | 含义 |
|---|---|---|
| `RunAgentReceipt` | `submission_id` | 本次输入标识 |
| | `instance_id` | 受理它的实例代际 |
| | `disposition` | 见下 |
| `RunDisposition` | `Started { run_id: RunId }` | 实例空闲：`ActiveRun(Pending)` 已建，携带 RunId |
| | `Queued { position: usize }` | 实例忙碌：输入在队列中的位置（1 起，入队后队列长度） |

#### 15.3.21 `SubmissionReport` / `SubmissionOutcome` / `NotProcessedReason`（阶段 ⑥–⑦）

| 类型 | 字段/变体 | 含义 |
|---|---|---|
| `SubmissionReport` | `submission_id` | 本条输入 |
| | `run_id` | 实际执行的 Run；未启动为 `None` |
| | `outcome` | 见下 |
| | `abort_requested` | Runtime 是否受理过 Abort |
| | `errors` | Runtime 侧错误归集（`Vec<AgentError>`） |
| `SubmissionOutcome` | `Executed(RunReport)` | 已执行，包装折算后的 Loop 报告 |
| | `CancelledBeforeStart` | 启动前被取消，未调用 Loop |
| | `NotProcessed(NotProcessedReason)` | 已受理但未执行 |

| `NotProcessedReason` | 含义 |
|---|---|
| `Failed { run_id, errors }` | 前一 Run 非正常结束；携带其 `run_id` 与原始 `LoopError` 列表 |
| `StartFailed` | `LoopFactory::create` 失败，未进入 Loop（实例不 fault） |
| `Faulted` | 实例进入 `fault`（`run()` panic / 报告不可信） |
| `Closing` | 实例进入 `Closing` |

#### 15.3.22 `AgentSnapshot` / `AgentStatus`（阶段 ⑦）

| 类型 | 字段/变体 | 含义 |
|---|---|---|
| `AgentSnapshot` | `identity` | 实例身份三元组 |
| | `status` | 派生状态（只由调度事实） |
| | `active_run` | 当前 RunId |
| | `loop_status` | 读取时采样的 `LoopHandle::status()`，不单独发布；`watch` 快照中恒为 `None` |
| | `abort_requested` | 当前 Run 是否受理过 Abort |
| | `queued_inputs` | 排队队列长度 |
| | `version` | 快照版本 |
| `AgentStatus` | `Idle` / `Running` | 只发布这两个；`Interrupting / Faulted / Disposing / Disposed` 仅为契约兼容保留，Runtime 不再发布 |

#### 15.3.23 `AbortReceipt` / `AbortDisposition`（阶段 ⑦）

| 类型 | 字段/变体 | 含义 |
|---|---|---|
| `AbortReceipt` | `instance_id` | 目标实例代际 |
| | `run_id` | 被取消的 Run；空闲时为 `None` |
| | `disposition` | 见下 |
| `AbortDisposition` | `Accepted` | 已登记并派发取消 |
| | `AlreadyInterrupting` | 已处于中断流程 |
| | `NotRunning` | 无活动 Run |
| | `StaleRun` | 指定 RunId 已过期（仅句柄侧 `abort_run`） |

#### 15.3.24 `RuntimeLifecycle` / `ShutdownMode`（阶段 S0 / ⑦）

| 类型 | 变体 | 含义 |
|---|---|---|
| `RuntimeLifecycle` | `Open` / `Closing` / `Closed` | Runtime 门禁 |
| `ShutdownMode` | `Graceful` / `AbortActive` | 关闭策略：排空 / 取消后关闭 |

#### 15.3.25 `AgentError`（全程）

| 变体 | 含义 |
|---|---|
| `InvalidInput` / `ConfigError` | 入参或配置非法 |
| `NotFound` / `Closing` / `ClosingDuringCreation` / `Disposed` / `RuntimeClosed` | 生命周期与代际 |
| `InstanceLimit` / `QueueFull` / `CreationTimeout` / `CreationInterrupted` | 容量、超时与创建中断 |
| `WorkerFaulted` / `InstanceFaulted` | worker / 实例故障 |
| `LoopCreateFailed` | `LoopFactory::create` 失败，输入未进入 Loop |
| `SessionUnavailable` / `SessionLoadFailed` / `SessionCreateFailed` / `SessionNotFound` | 会话准备失败 |
| `AgentOptionsConflict` | 同 Session 实例身份不一致（`agent_id`/`parent_agent_id`），运行期旋钮由准入阶段刷新 |
| `StaleInstance` / `StaleReport` | 旧实例句柄失效 / `LoopReport` 身份与当前 Run 不匹配 |
| `CancelledBeforeStart` | 输入在进入 Loop 前被取消 |
| `CleanupTimeout` / `ReportExpired` / `UnknownId` | 清理与结果查询 |

#### 15.3.26 `AgentHandle`（阶段 ④ / ⑦）

| 字段 | 类型 | 含义 |
|---|---|---|
| `agent_instance` | `Arc<AgentInstance<H>>` | 绑定固定代次的实例引用 |
| `registry_handle` | `Weak<Mutex<AgentRegistry<H>>>` | 注册表弱引用；用于代次校验（`verify_current_generation`） |

方法集：`identity` / `status` / `subscribe_status` / `wait` / `wait_run` / `wait_idle` / `abort` / `abort_run` / `dispose`。`AgentHandle` 不是存储结构，而是调用方持有的能力凭证；实例 `Closed` 后仍可读取未过期的历史终态。

#### 15.3.27 外部契约类型（不在本设计定义）

| 类型 | 来源 | 用途 | 阶段 |
|---|---|---|---|
| `ModelRef` | 模型模块 | provider / model / reasoning effort / max_tokens | ①–⑤ |
| `ToolName` | `core-contracts` | 工具名；契约当前是 `String` | ①–⑤ |
| `LoopStatus` | Loop 模块 | Idle / Running / Interrupting / Completed / Stopped / Failed，Runtime 只读 | ⑤–⑦ |
| `LoopSnapshot` | Loop 模块 | `snapshot()` 的返回（身份、状态、轮数）；`status()` 只返回 `LoopStatus` | ⑤–⑦ |
| `LoopOutcome` / `LoopError` | Loop 模块 | Run 主结论与结构化错误 | ⑤–⑥ |
| `LoopReport` | Loop 模块 | 一次 Run 的完整报告，`RunReport` 的折算来源 | ⑤–⑥ |
| `UsageSummary` | Loop 模块 | Token 等用量汇总 | ⑤–⑥ |
| `StatusReceiver` | Runtime 自身 | `subscribe_status()` 的返回（`watch::Receiver<AgentSnapshot>`；V1.3 概念名） | ④–⑦ |
| `LoopInput` | Loop 模块 | `create` 的入参，由 `AgentContext` + `ActiveRun`（或 `RunInput`）拼装 | ⑤ |
| `LoopHandle` / `AbortResult` | Loop 模块 | 执行、取消与状态观测；`abort()` 只确认受理 | ⑤–⑦ |
| `LoopFactory` / `LoopCreateError` | Loop 模块 | 每次 Run 的创建入口与创建失败原因 | ⑤ |
| `StopReason` | Loop 模块 | 停止原因，由 Loop 内部登记，Runtime 只透传 | ⑤–⑦ |
| `Prompt` | `core-contracts` | 本次输入，直接放入 `LoopInput`（V1.3 概念名 `AgentInput` 已不存在） | ④–⑤ |
| `SessionDelegateError` | 会话插件 / 服务 | 会话错误分类：Unavailable / NotFound / AlreadyExists / Failed(String) | ② |
