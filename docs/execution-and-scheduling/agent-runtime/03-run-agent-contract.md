# AgentRuntime 设计：runAgent 入口契约

> 本文是 [AgentRuntime 详细设计 V1.3](../agent-runtime-design.md) 的一部分，包含原设计文档的第 4 章。各章内容原样保留，章节编号沿用拆分前的设计文档。

## 4. `runAgent` 入口契约

### 4.1 请求类型

```rust
pub struct RunAgentRequest {
    pub session_id: SessionId,
    pub prompt: Prompt,
    pub agent_options: AgentOptions,
    /// 是否插队；`Some(false)` 表示排队，`None` 按插队处理。
    pub steer: Option<bool>,
    /// 是否静音；`Some(true)` 时消息照常落盘并交给模型，但不广播消息事件。
    pub is_mute: Option<bool>,
}

pub struct Prompt {
    pub text: String,
    /// v2 结构化片段；Runtime 与 Loop 只透传，不解释。
    pub parts: Vec<PromptPart>,
}
```

| 字段 | 必填 | 语义 |
|---|---|---|
| `session_id` | 是 | 路由键。Runtime 用它在映射中找实例，会话插件用它在自己内存中找会话 |
| `prompt` | 是 | 本次模型输入。`parts` 默认空，只做透传，不做解析与存储；非文本片段由 `parts` 承载，`text` 由 text part 合并 |
| `agent_options` | 是 | 构造 `AgentContext` 的实例属性。实例已存在时必须与既有配置一致 |
| `steer` | 否（`None` 按插队） | 调度语义：实例正在运行时，`Some(false)` 进入排队队列（等当前 Run 结束），其余进入插队队列（注入当前 Run）。实例空闲时两者都以新 Run 执行 |
| `is_mute` | 否（`None` 按不静音） | 写入会话的消息是否静音：`Some(true)` 时消息照常落盘并交给模型，但不广播消息事件；`None` 与 `Some(false)` 等价 |

`runAgent` 只有这四个参数，没有第二层运行级参数结构。调用方幂等键与链路追踪都不进 Runtime：重复调用按新输入处理，观测标识由适配层在 Runtime 之外处理。

### 4.2 `AgentOptions` 字段

```rust
pub struct AgentOptions {
    // 进入 AgentContext 的业务身份
    pub agent_id: AgentId,
    pub parent_agent_id: Option<AgentId>,
    pub agent_name: String,
    pub agent_type: String,                   // 契约当前为字符串标签
    // 进入 AgentContext 的扩展与配置快照
    pub system_prompt: String,
    pub extras: AgentExtras,                  // 默认 {}
    pub presenter: AgentPresenter,            // 工具策略、模型与定义里的展示字段
}

/// 实例配置快照：工具策略与模型参与运行期决策，其余字段只用于展示，全部可选。
pub struct AgentPresenter {
    pub tool_policy: Option<ToolPolicy>,      // 缺省为不额外限制
    pub model: Option<ModelRef>,              // 缺省为 None，由模型服务解析
    pub mcp_servers: Option<Vec<AgentPresenterMcpServer>>,
    pub skills: Option<Vec<String>>,
    pub hooks: Option<BTreeMap<String, Value>>,
    pub effort: Option<AgentPresenterEffort>,
    pub memory: Option<String>,
    pub permission_mode: Option<String>,
    pub max_turns: Option<u32>,
    pub initial_prompt: Option<String>,
}

/// 只表达工具名单：Runtime 规范化后透传，不做工具解析与权限判定。
pub struct ToolPolicy {
    /// None = 不额外限制（是否可用由工具与权限模块裁决）；
    /// Some([]) = 禁用全部工具；Some([..]) = 仅允许列表内的工具。
    pub allow: Option<Vec<String>>,           // 契约当前为 String
    /// 始终从允许集合中剔除；deny 优先于 allow。
    pub deny: Vec<String>,
}
```

| 字段 | 进入 Context | 缺省 | 说明 |
|---|---|---|---|
| `agent_id` | 是 | 无 | 业务身份。根 Agent 与子 Agent 由调用方各自分配 |
| `parent_agent_id` | 是 | `None` | 父 Agent 关联。同一插件内并发运行的父子 Agent 使用不同 `sessionId` |
| `agent_name` / `agent_type` | 是 | `agent_name = "main"`、`agent_type = ""`（未指定） | 展示名与类型；参与日志与指标的低基数标签 |
| `system_prompt` | 是 | 无 | 实例级 system prompt。Loop 阶段装配时读取 |
| `extras` | 是 | `{}` | 按命名空间划分的扩展 JSON，Runtime 不解释 |
| `presenter` | 是 | 空快照（各字段 `None`） | 实例配置快照：`tool_policy` 只含 allow / deny 名单，不含并发上限，也不做判定；`model` 是 provider / model / reasoning effort / max_tokens 的组合，调用方未指定时保持 `None`，不注入运行时默认值；其余为 agent.md 定义里的展示字段 |

`presenter.tool_policy` 是唯一的工具能力表达。Runtime 只负责规范化（去重、排序、剔除空名）并把结果写进 `AgentContext.presenter`；工具集解析、权限判定与执行并发全部由工具与权限模块负责，`allow = None` 也不是"一定可执行"的承诺，只是"Runtime 不额外收窄"。工作区、运行预算与实例队列容量都不是 Agent 属性：工作区属于会话配置，预算属于 Loop 模块，队列容量是 Runtime 的全局配置项，三者都不进入 `AgentOptions`。

V2 的 `/prompt_async` 适配层把请求体的 `model.providerID` / `model.modelID` 映射为 `AgentOptions.presenter.model`；请求未携带模型时保持 `None`，由模型服务解析会话选择或部署默认模型。

请求体的 `agent` 是实例的代理类型：非空时适配层按名称到子代理目录取定义，把定义里运行期能表达的字段一并写进 `AgentOptions.presenter`。系统提示只在请求没有声明时补入；工具名单与请求合并，白名单取交集、黑名单取并集（任一侧禁止即禁止，两侧都限制时谁也不能放宽）；模型仅在请求未指定时采用定义里的值，`inherit` 与未声明等价，角色别名（`mainModel` / `smallModel` / `deepModel` / `vlModel`）交给选模服务按本会话解析，`provider/model` 直接拆分。定义里的 `mode`、`permissionMode`、`maxTurns`、`background`、`isolation` 等字段没有运行期通道，其中能展示的部分原样收进 `presenter`，适配层不解释、也不假装生效。目录里没有该名称时请求以 `validation` 拒绝，目录或选模服务缺席时以 `unavailable` 拒绝；`agent` 为空或纯空白时保持标签语义，不查目录。

### 4.3 补充参数的取舍

调用方最关心的是"这次让谁、用什么输入、跑一轮"。因此 V1.3 把参数分为两类，边界只有一条：**跨 Run 稳定的事实进 `AgentContext`，单次运行才需要的事实留在 `runAgent` 调用上**。

| 是否需要 | 参数 | 位置 | 理由 |
|---|---|---|---|
| 必须 | `sessionId` | 请求 | 唯一路由键；同时是会话插件的查找键 |
| 必须 | `prompt` | 请求 | 一次性输入。放进 Context 会让共享 `Arc` 随每次输入重建，破坏跨 Run 稳定性 |
| 必须 | `agentOptions` | 请求 | 实例构造参数，实例存在时用于一致性校验 |
| 补充 | `steer` | 请求 | 单次输入的调度语义，`None` 按插队处理。不进入 `AgentOptions`，否则会破坏实例复用的一致性比较 |
| 补充 | `model` | Options → Context | 不同 Agent 可能用不同模型；属于实例配置，必须能被 Loop 的请求阶段读到 |
| 补充 | `toolPolicy` | Options → Context | 同一插件内不同 Agent（尤其子 Agent）需要不同工具子集；只保留 allow / deny，不承载并发 |
| 刻意不加 | 工作区 / 运行预算 / 实例队列容量 | — | 工作区属于会话配置，预算属于 Loop 模块，队列容量是 Runtime 全局配置；都不是 Agent 属性 |
| 刻意不加 | 会话历史、LoopContext、审批状态、Hook 注册表 | — | 分别属于会话插件、Loop 模块、交互模块；放进 Context 会形成第二所有权 |
| 刻意不加 | 回调函数 / 事件处理器 | — | Context 是纯数据，不持有回调；依赖由组合根在构造 Handler 时注入，避免 `Arc` 环与跨 Run 泄漏 |
| 刻意不加 | 幂等键 / 链路追踪标识 | — | 本版不做请求去重与链路透传；重复调用即两条独立输入，追踪由适配层在 Runtime 之外完成 |
| 刻意不加 | 调度优先级 | — | 插队由 `steer` 布尔开关表达，不设数值优先级；同一队列内严格按受理顺序串行 |
| 刻意不加 | 重试次数、熔断策略 | 请求之外 | 由调用方或编排层决定；Runtime 只保证"每次受理有确定终态" |

### 4.4 受理回执与实例句柄

```rust
pub struct RunAgentReceipt {
    pub submission_id: SubmissionId,
    pub instance_id: AgentInstanceId,
    pub disposition: RunDisposition,
}

pub enum RunDisposition {
    Started { run_id: RunId },
    Queued { position: usize },
}

#[derive(Clone)]
pub struct AgentHandle {
    agent_instance: Arc<AgentInstance>,             // 固定代次
    registry_handle: Weak<Mutex<AgentRegistry>>,    // 代次校验；不延长注册表寿命
}

impl AgentHandle {
    pub fn status(&self) -> AgentSnapshot;
    pub async fn wait(&self, submission_id: SubmissionId) -> Result<SubmissionReport, AgentError>;
    pub async fn wait_run(&self, run_id: RunId) -> Result<RunReport, AgentError>;
    pub async fn wait_idle(&self) -> Result<(), AgentError>;
    pub async fn abort(&self) -> Result<AbortReceipt, AgentError>;
    pub async fn abort_run(&self, run_id: RunId) -> Result<AbortReceipt, AgentError>;
    pub async fn dispose(&self) -> Result<(), AgentError>;
    pub fn subscribe_status(&self) -> StatusReceiver;
}
```

`Started` 表示实例空闲，已创建 `ActiveRun(Pending)`（含 RunId 与取消令牌）；`Queued` 表示实例正在运行，输入已受理并给出队列位置，RunId 在出队时分配。两者都返回 `SubmissionId`。回执不等待执行完成，避免把长任务塞进请求/响应路径；需要结果时用句柄等待。

V2 的 `AgentHandle` 直接持有 `Arc<AgentInstance>` 与注册表的弱引用，`identity()` 取自 `AgentContext.identity`；`InstanceControl` / `StatusReceiver` 只是 V1.3 的概念名，V2 把控制与订阅方法直接实现为 `AgentHandle` 的方法。`InstanceControl` 概念上的方法集为 `abort / abort_run / dispose / wait* / status / subscribe_status`，不暴露 Loop 内部对象。文中出现的 `ModelRef`、`ToolPolicy`、`UsageSummary`、`LoopError` 等类型来自 Loop、会话与交互模块的既有契约；本文只规定 Runtime 侧的取值、补全与透传方式。

业务接口由 `AgentRuntimeController` 暴露，实例控制面仍由 `AgentHandle` 承担。Controller 是唯一注册的 Cordis 服务：

| 接口 | 入参与返回 | 说明 |
|---|---|---|
| `run_agent` | `RunAgentRequest → Result<RunAgentReceipt, AgentError>` | 唯一运行入口，四步流程 |
| `get` | `&SessionId → Option<AgentHandle>` | 只返回已发布实例；不提供 `get_context` |
| `status` / `list` | `&SessionId / () → Result<AgentSnapshot / Vec<AgentSnapshot>, AgentError>` | 只读快照 |
| `abort` | `&SessionId → Result<AbortReceipt, AgentError>` | 只中断当前 Run；排队输入继续；只知会话、不知 Run 时使用 |
| `dispose` | `&SessionId → Result<()>` | 关闭实例并移出映射，不动会话 |
| `shutdown` | `ShutdownMode → Result<()>` | 关闭 Runtime 门禁并收敛所有实例 |

Runtime 不提供 `get_context`，也不提供按会话的匿名 `wait`。`get` 是 Controller 的固有方法，返回插件内部的具体 `AgentHandle`；句柄类型不进入 `AgentRuntimeApi` 契约。`AgentContext` 是实例内部配置，只以 `runLoop` 参数的形式交给 Loop；结果领取属于实例能力，必须经 `AgentHandle::wait` 完成——句柄既携带实例代际，也能在实例 `Closed` 后继续读取未过期的终态，而按 `sessionId` 查询在映射移除后就只能得到 `NotFound`。

### 4.5 校验与配置一致性

- `session_id` 非空、`prompt.text` 非空、`agent_id` / `agent_name` 非空、模型若提供则 `provider` / `model` 非空；`parent_agent_id == agent_id` 直接拒绝（`InvalidInput`）。`agent_type` 是可选标签，未指定时保留空串，不合成默认类型。
- `session_id` 去首尾空白后再校验与写入。V2 的校验落在 `normalize_request`，并且发生在获取创建占位之前。
- `agent_options` 先规范化再进入准入阶段：字符串去首尾空白、名单去空去重。**Runtime 不做整份相等比较**——
  已有实例时派发 `agent-runtime/input-admission` waterfall，链尾按「运行期旋钮非空即刷新、实例身份必须一致」合并：
  `model`、`tool_policy`、`agent_name`、`agent_type`、`agent_kind`、`system_prompt`、`source`、`extras` 非空即采用（空值表示未声明、沿用当前值），
  `agent_id` 必须相等、`parent_agent_id` 一旦声明也必须相等，否则在**查询会话之前**返回 `AgentOptionsConflict`。
  刷新只影响**下一个 Run**（`LoopInput.agent_context` 在 Run 开始时现拼），正在运行的 Run 不受影响。
  订阅方（如团队/子代理）可以在准入阶段拒绝输入或返回自己的生效配置；钩子故障按失败关闭处理（`InstanceFaulted`）。
- 本版不做请求去重：没有幂等键，重复提交同一 `prompt` 会产生两条独立输入，各自分配 `SubmissionId`，按 FIFO 各执行一次。去重与重试判定由调用方或编排层负责。
- Runtime 门禁为 `Closing/Closed` 时 → `RuntimeClosed`；实例处于 `Closing` 时 → `Closing`。
