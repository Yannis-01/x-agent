# AgentRuntime 设计：AgentContext 与 AgentInstance

> 本文是 [AgentRuntime 详细设计 V1.3](../agent-runtime-design.md) 的一部分，包含原设计文档的第 6 章。各章内容原样保留，章节编号沿用拆分前的设计文档。

## 6. `AgentContext` 与 AgentInstance

### 6.1 `AgentContext` 结构

```rust
pub type AgentCtx = Arc<AgentContext>;

pub struct AgentContext {
    /// 运行时、会话与实例三元组（来自 AgentIdentity）
    pub identity: AgentIdentity,

    /// Runtime 分配的实例代次序号；同一 Session 重建实例时递增
    pub generation: u64,

    // 业务身份（来自 AgentOptions，规范化后写入）
    pub agent_id: AgentId,
    pub parent_agent_id: Option<AgentId>,
    pub agent_name: String,
    pub agent_type: String,
    pub mode: Option<String>,
    /// 派发形态：None = 主代理，Some = 同步 / 后台 / 继承型 fork 子代理
    pub agent_kind: Option<AgentKind>,

    // 扩展与工具名单（来自 AgentOptions，未声明时为 None）
    pub system_prompt: String,
    pub extras: Option<AgentExtras>,
    pub tool_policy: Option<ToolPolicy>,

    // 模型快照：来自 AgentOptions；未指定时为 None，不注入运行时默认值
    pub model: Option<ModelRef>,
}

pub type AgentExtras = BTreeMap<String, Value>;

pub struct AgentIdentity {
    pub runtime_id: RuntimeId,
    pub session_id: SessionId,
    pub agent_instance_id: AgentInstanceId,
}

impl AgentContext {
    pub fn identity(&self) -> AgentIdentity;
}
```

### 6.2 字段来源与构造规则

```mermaid
flowchart LR
    subgraph IN["AgentOptions · 调用方"]
        A1["agentId / parentAgentId<br/>agentName / agentType"]
        A2["systemPrompt / extras"]
        A3["model / toolPolicy"]
    end
    subgraph CFG["RuntimeConfig · 插件配置"]
        C1["默认工具策略"]
    end
    subgraph OUT["AgentContext · 每个 Run 现拼（同一实例多 Run 不共享）"]
        O1["业务身份（规范化）"]
        O2["能力与扩展"]
        O3["执行配置快照（准入合并结果）"]
        O4["identity（runtimeId + sessionId + agentInstanceId）+ generation"]
    end
    A1 --> O1
    A2 --> O2
    A3 --> O3
    C1 -->|"补全工具名单缺省"| O3
    RUN["runAgent.sessionId"] --> O4
    RTM["Runtime 分配"] --> O4
```

| 来源 | 字段 | 规则 |
|---|---|---|
| `agentOptions` | `agent_id`、`parent_agent_id`、`agent_name`、`agent_type` | 原样写入，字符串去首尾空白；`parent_agent_id == agent_id` 拒绝 |
| `agentOptions` | `agent_kind` | 派发形态的标签，由调用方定义；未声明时为 `None`（主代理）。原样写进冻结快照与生命周期事件，Runtime 只透传、不解释取值（子代理派发层写同步 / 后台 / 继承型 fork） |
| `agentOptions` | `system_prompt` | 原样写入；允许为空，表示只用 Loop 的装配规则 |
| `agentOptions` | `tool_policy` | 规范化 allow / deny（去重、排序、剔除空名）；缺省 `allow = None`、`deny` 为空 |
| `agentOptions` | `extras` | 非空时原样写入，空对象保持 `None`；键必须带命名空间前缀（如 `module.key`） |
| `agentOptions` | `model` | 准入阶段按「非空即刷新」写入实例配置；`AgentContext` 在**每个 Run 开始时**按当前配置现拼，因此刷新从下一个 Run 起生效。未声明时保持 `None`，由模型服务在请求阶段解析会话选择或部署默认模型 |
| `runAgent` | `session_id` | 路由参数写入 `identity.session_id`，同时作为会话插件查找键 |
| Runtime | `agent_instance_id` | 每次实例创建分配 Runtime 内唯一字符串，写入 `identity.agent_instance_id`；同一 Session 的新实例代际不同 |
| Runtime | `runtime_id` | 插件激活时分配，写入 `identity.runtime_id` |
| Runtime | `generation` | 注册表 `next_generation` 递增，同一 Session 的新实例代际不同 |

V2 的规范化在 `registry::acquire_instance` 之前完成（`service.rs::normalize_request`）：规范化失败返回 `InvalidInput`，此时尚未注册占位，也尚未接触会话插件，清理量最小；`RuntimeConfig` 的非法值由 `AgentRuntimeService::with_delegates` / `AgentRuntimeController::new` 直接拒绝（`ConfigError`）。实例构造本身不做可失败校验，因此没有“构造失败”清理路径。

### 6.3 Context 刻意不包含什么

- **不含会话历史或上下文装配结果。** 会话数据在会话插件内存里，Loop 的 Context Assembly 阶段按 `sessionId` 现取；把历史放进来等于在 Runtime 里造第二份真相。
- **不含 `prompt`。** 输入是一次性的，Context 跨 Run 复用。
- **不含 LoopContext。** 它是 Loop 模块的私有运行数据，Runtime 既不构造也不读取。
- **不含工具并发上限。** 工具是否并发由 Loop 按工具运行时对每个调用给出的执行模式判定，不是 Agent 属性，也不按运行配置；判定规则见 [Agent Loop 设计 6.4 Tool Execution](../agent-loop-design.md#64-tool-execution)。
- **不含审批 / 用户反馈状态。** 审批记录与用户决定是交互与权限模块的事实，Runtime 不做聚合，也不读取审批存储；只监听权限通知事件，在实例状态机里维护“是否存在等待中的权限请求”（`pending` / `requires_action`）。
- **不含服务端口、回调或 Hook 注册表。** Context 是纯数据，不持有会话端口、`LoopFactory` / `LoopHandle` 或其他服务入口；这些依赖由组合根在构造 Loop Handler 时注入。这样即使外部仍持有 Context 的 `Arc`，也拿不到任何可产生副作用的入口，同时避免 `Arc` 环。

### 6.4 AgentInstance 结构

```rust
// 泛型参数 H: LoopHandle 从略。
pub struct AgentInstance {
    agent_context: AgentCtx,                        // 跨 Run 共享的不可变快照
    session_id: SessionId,                          // 实例所属会话，用于注册表查找与代次校验
    agent_options: AgentOptions,                    // 规范化后的配置，供复用一致性校验
    runtime_config: Arc<RuntimeConfig>,
    state: Mutex<InstanceState>,                    // std::sync::Mutex；短临界区，不跨 await
    snapshot_updates: watch::Sender<AgentSnapshot>,
    worker_wakeup: Arc<Notify>,                     // 唤醒常驻 worker
    worker_task: AsyncMutex<Option<JoinHandle<()>>>,// dispose 时 join
}

struct InstanceState {
    agent_state: AgentState,                        // status / loop_status / agent_status
    lifecycle: InstanceLifecycle,                   // Active / Closing / Closed
    fault: Option<AgentError>,                      // run() 报告不可信等
    active_run: Option<ActiveRun>,                  // 同一时刻至多一个
    followup: FollowupQueue,                        // 排队输入（FIFO）
    steer: SteerQueue,                              // 插队输入（下一轮上下文装配时注入）
    settled_reports: VecDeque<(Instant, SubmissionReport)>, // 有界终态记录
    report_waiters: HashMap<SubmissionId, watch::Sender<Option<SubmissionReport>>>,
    next_submission_seq: u64,
    next_run_seq: u64,
}

enum InstanceLifecycle { Active, Closing, Closed }

enum RunStage { Pending, Running, Finishing, Continuing }

enum QueueKind { Steer, Followup }                  // 输入的调度语义

struct FollowupQueue { queue: VecDeque<AcceptedInput> }   // 排队队列：push / pop / insert_ordered / take_all
struct SteerQueue { queue: VecDeque<AcceptedInput> }      // 插队队列：push / take_first / take_all

struct ActiveRun {
    run_id: RunId,
    submission_id: SubmissionId,
    stage: RunStage,
    cancellation_token: CancellationToken,          // 本次 Run 的协作取消令牌，与 run_id 绑定
    pending_prompt: Option<Prompt>,                 // 由唯一 worker 取走后置空
    loop_handle: Option<Arc<H>>,                    // H: LoopHandle；create 成功后写入；run() 返回后随 ActiveRun 回收
    abort_requested: bool,                          // 已受理针对本次 Run 的 Abort（调度事实，不改写 Loop 结果）
    consumed_steers: Vec<SubmissionId>,             // 本次 Run 上下文装配消费掉的插队输入，终态随本 Run 交付
}

struct AcceptedInput {
    submission_id: SubmissionId,
    kind: QueueKind,                                // 当前调度语义；转入排队队列时改为 Followup
    sequence: u64,                                  // 受理序号；两条队列合并时保持受理顺序
    prompt: Prompt,
    queued_at_ms: u64,                              // 受理时刻（Unix 毫秒）；排队事件的 queuedAt，跨队列转移不变
}
```

输入队列的插入、出队与转移规则拆在 `v2/queue/` 下：排队队列在 `v2/queue/followup/`（`FollowupQueue`），插队队列与收集监听器在 `v2/queue/steering/queue.rs`（`SteerQueue`）、`v2/queue/steering/listener.rs`，`Steer` 附件序列化在 `v2/queue/steering/serializer.rs`。实例只在受理、结算与 `wait` 查询时调用队列；Loop 只发布 `LoopStageEvent` 阶段通知，并从会话重新装配请求，不认识插队语义。

排队区的变化通过 `v2/queue/events.rs` 发布内部事件：可见输入入队时发全量快照（`agent-runtime/queue.snapshot`），插队输入被注入或排队输入成为下一轮时发消费事实（`agent-runtime/queue.consumed`），故障或关闭清空排队区时发空快照；`is_mute` 的任务通知不进入事件。宿主把它投影成 `session.queued_command_snapshot` / `session.queued_command_consumed`（见[事件文档](../agent-runtime-events.md) 4.1 与 7）。

`Mutex<InstanceState>` 只保护状态迁移，不跨越任何 `await`：会阻塞的事情（会话准备、`create` + `run()`、join worker）都在锁外完成。`ActiveRun` 在预留时创建取消令牌，令牌与 RunId 绑定；旧令牌永远影响不到新 Run。`loop_handle` 只在 `create` 成功后写入，`run()` 返回后随 `ActiveRun` 一起回收——句柄不跨 Run 复用。`settled_reports` 保存有限条数的终态，`report_waiters` 保存尚未结算输入的 watch 发送端，供 `wait` / `wait_run` 命中；保留期由配置决定，过期返回 `ReportExpired`。

`AcceptedInput` 只描述**已受理、未开始**的输入：受理标识、调度语义、来源标注、内容与受理时刻。`kind` 记录当前调度语义（插队 / 排队），`sequence` 是受理序号，两条队列合并时按它保持受理顺序；`is_mute` 标注这条输入由 Runtime 自己产生（任务通知），写入会话时放进 `Message.is_mute`（会话服务据此不广播消息事件），用户输入为假（见[任务通知注入](15-task-notification-injection.md)）。空闲时受理入口已经创建了 `ActiveRun(Pending)`（含 RunId 与取消令牌）并放进 `active_run`，队列元素不需要再存一份 RunId；worker 取队首时只沿用它：`accept_input` 在空闲受理时预留下一个 Run，`settle_run` 在结算后立即为队首先行预留 `ActiveRun(Pending)`，worker 不自行新建。回执里的队列位置 `position` 在入队时按对应队列的 `len()` 计算，只用于回执，不存进队列元素。

`RunStage` 是 Runtime 视角下**单次 Run 的进度**，与 Loop 的 `LoopStatus`、对外 `AgentStatus` 不是同一层：

| 阶段 | 含义 | 何时进入 |
|---|---|---|
| `Pending` | 已分配 RunId 与 `ActiveRun`，记录置于 `active_run`，worker 还没调用 `create` | `begin_run`：空闲受理时预留，或上一次结算后立即为队首先行预留 |
| `Running` | `create` 已成功、`run()` 执行中，执行权在 Loop | `execute_run` 中 `create` 成功后 |
| `Finishing` | `LoopReport` 已返回，Runtime 正在写终态、唤醒等待者、回收 `ActiveRun` | `settle_run` 在取出 `ActiveRun` 之前 |
| `Continuing` | 终态已交付，正在询问插件是否续推；`ActiveRun` 留在活动槽位里，槽位保持占用。它不是对外状态，这段时间对外状态是忙 | `settle_run` 第一段末尾，这次 Run 满足续推询问的条件时 |

完整的数据结构与属性定义见 §15。它只用于 Runtime 内部判断迁移是否合法：启动前 abort 看 `Pending`（可以完全不进 Loop），Abort 与完成竞争看 `Finishing`（结果已产生，不改写），下一条输入看是否已经离开 `Finishing`。LoopStatus 描述 Loop 自己的状态，AgentStatus 是对外派生值，三者不能互相替代。

`ActiveRun` 里的三个字段分工不同，不能互换：

- `cancellation_token` 是**机制**：一个与 RunId 绑定的协作令牌，随 `LoopInput` 交给 Loop，覆盖“未进 Loop”和“已进 Loop”两段；它只让等待变得可中断，不代表取消已被受理，实例关闭时也会被触发。
- `loop_handle` 是**执行句柄**：`create` 成功后写入的 `Arc<H>`，承载本次 Run 的 `LoopHandle`。取消只能作用于这个句柄；`run()` 返回后句柄失效，不参与后续任何 Run。
- `abort_requested` 是**事实**：记录“针对这次 Run 的 Abort 已被受理”。它用于回执幂等（重复 Abort → `AlreadyInterrupting`）、快照里的中断标记和 `SubmissionReport.abort_requested`；它不派生状态（`Running` 保持到结算），不参与 Loop 判定，也不改写 `LoopReport`。不能用令牌代替，因为令牌还会因 dispose/shutdown 被取消。

Runtime **不单独存储** `LoopStatus`：读取快照时，如果当前挂着 `loop_handle`，就只读采样一次，把结果写回状态机里的 `loop_status`，随本次返回的快照给出；采样不推进版本、不发布到 `watch`。

一种采样结果不写回：采到空闲，而这次 Run 仍占用活动槽位、尚未进入续推占位（`Continuing`）。真实的 Loop 句柄在交出报告之前就回到空闲，这个很短的窗口里查询会采到空闲；这时写回会让随后的结算以为没有运行中的 Loop 可以结束，回到空闲的对外状态变化因此丢失，续推询问也不再发布。写回规则见 [状态、配置与错误模型](08-state-config-and-errors.md) 第 9.2 节。

### 6.5 实例生命周期与释放

| 阶段 | 触发 | 允许的操作 | 拒绝的操作 |
|---|---|---|---|
| Active | 创建成功并发布 | `runAgent`、`abort`、`wait`、状态查询 | — |
| 故障（Active 的子态，不作为状态发布） | `run()` panic、`RunReport.safe_exit == false` | `abort`、`wait`、`dispose`、只读查询 | 新 `runAgent`（`InstanceFaulted`）；不销毁实例，等待显式收敛 |
| Closing | `dispose`、Runtime 关闭 | `abort`（幂等）、`dispose`（等待同一结果）、只读查询；Graceful 关闭时已排队输入仍可排空 | 新 `runAgent` |
| Closed | 活动 Run 退出、worker join、映射移除 | 只读历史终态（未过期） | 一切控制操作 |

释放顺序固定为：停止接收输入 → 取消排队输入 → 取消活动 Run → 等待 worker 退出 → 移除映射 → 发布 `Disposed` → 唤醒 dispose 等待者。任何一步无法确认完成（例如 worker 在超时内没有退出），保持 `Closing` 并返回 `CleanupTimeout`，不发布虚假的 `Closed`。执行侧（Loop 或 Handler）在运行期间可能仍持有该 `AgentContext` 的 `Arc`；其中只有只读身份与配置，实例关闭后这些数据仍可读，但任何控制都必须走 Runtime 服务或 `AgentHandle`，Context 本身不提供入口。
