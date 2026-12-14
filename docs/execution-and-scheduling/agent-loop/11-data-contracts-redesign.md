# Agent Loop 数据结构重设计 V1.0（本仓适配版）

> 状态：设计稿，供查阅评审。依据《Agent Loop 数据结构与外部交换契约优化设计 V2.2》（下称"V2.2 文档"）
> 与本仓 `agent-runtime/src/v2/loop_runtime/` 及 CodeAgentContracts（rev `72ba818`）的实际代码。
> 本文只做设计，不修改源码。文中 Rust 定义为概要，非可直接编译的补丁。

## 0. 结论先行

V2.2 文档的诊断方向是对的：**Loop 核心不应直接 import 四个外部服务（LLM Runtime / Tool Runtime /
Context Service / Session Service）的类型，应通过 Loop 自有的交换契约 + 生产 Adapter 隔离**。本仓当前
实现是"服务类型直穿核心"，这正是 V2.2 要解决的问题。

但 V2.2 是**通用化改造的完整蓝图**，直接照搬会付出过高代价。本仓有三个特殊事实使方案需要裁剪：

1. **外部契约仓已经统一**。本仓所有外部类型（`AdapterCall`、`Chunk`、`ToolPreparedCall`、`Message`）
   都来自同一个外部仓 CodeAgentContracts 的多个契约 crate，不是四家独立 SDK。V2.2 设想的
   "每类服务一套 Loop 前缀契约 + 适配" 的完整规模（约 40 个新类型）对本仓是过度设计。
2. **Loop 交换类型分两类归属，都不动外部契约仓**。模型请求（`LoopModelRequest`、
   `LoopExchangeContext`）要交给其他插件通过 waterfall 修改（§3.7），所以它是跨 crate 契约，
   放**本仓契约层** `core-runtime-services`。其余只被引擎消费的类型（`LoopModelOutcome` 等）
   留在插件内部 `loop_runtime/exchange.rs`。本仓契约层已有大量事件定义先例，
   `core-runtime-services` 已被 24 个插件依赖，新监听方不需要新增依赖。**外部契约仓零修改**。
3. **Waterfall 消费方真实存在且依赖 `LoopPayload` 的 Clone 语义**。goal 插件写 `payload.extras`、
   session-management 读 `payload.agent_context`、续推覆盖 `payload.prompt`——V2.2 §12.3 说
   "不要传递第二份长期 LoopPayload"，但本仓的 Waterfall 载荷是"当前阶段事实快照 + 受控回写通道"，
   不是镜像账本，`payload.turn` 的镜像是失真根源（见 §3.1），需删，而 extras/stop_signal/prompt
   覆盖机制是现有行为契约（测试矩阵依赖），需保留。

因此本设计的核心判断是：**分层采纳 V2.2，按"值多少"排序，而不是全盘实现**。下表是总览：

| V2.2 提案 | 本仓判定 | 理由 |
|---|---|---|
| LoopExchangeContext / LoopCallControl / LoopExchangeError 统一交换头 | **采纳（请求侧进本仓契约层，其余留插件内部）** | 值得：`llm_request_invoke.rs` 里 RunId 冒充 RequestId、CallContext 手工拼装是真实痛点；请求侧要交给 waterfall 监听方，必须是跨 crate 契约 |
| LoopModelRequest 聚合请求 + ModelRequestState（Prepared/Submitted） | **采纳** | 值得：CurrentTurn.request 是裸 Option，提交后被 take 走，无提交摘要，语义悬空 |
| §12.3 模型请求前的修改 waterfall（`LoopBeforeModelRequestContext`） | **采纳，改为 Clone 快照载荷** | 现有 `loop.phase` 只能改 `LoopPayload`，改不到真实请求；Cordis 要求载荷 `Clone + Send + Sync`，所以传草稿快照而不是借用（见 §3.7） |
| LoopModelOutcome（Completed/Failed/Cancelled + dispatch + partial） | **采纳（精简）** | 值得：当前 Chunk::Finish(Err) 的失败路径没有保留部分响应与 dispatch 事实 |
| LoopModelStreamEvent 流事件信封（request_id/attempt_id/sequence） | **部分采纳：保留 Chunk，注入 attempt_id 关联** | Chunk 已是成熟流协议（Start/BlockStart/delta/BlockCompleted/Usage/Finish/Extension），Loop 侧补 attempt 归属即可；再造一套 LoopModelStreamEvent 是平行协议，双倍维护 |
| ToolBatch/ToolCallState 结构化工具批次 | **采纳（融合现有 tool_batch.rs）** | 值得：tool_calls + tool_blocks + PreparedSlot 三处状态，ToolBatch 单一化 |
| LoopToolPreparation/LoopPreparedTool/LoopToolOutcome 交换契约 | **不采纳** | ToolPreparedCall 已是类型安全不透明凭据（Arc<dyn Any> 绑定，伪造无效），V2.2 §10.1 承认"生产 Adapter 封装原 ToolPreparedCall"——即换名不换实 |
| LoopSessionAppendRequest/Receipt 幂等写入 | **部分采纳** | AppendReceipt 已有 revision/uuid；operation_id 幂等需 Session 服务支持，列入待协商，不先行定义 |
| LoopContext 内部重构（RunState/LoopUsage/LoopInternal） | **采纳（结构微调）** | 值得：report 作为"进行中账本"与 latest_assistant_message 等 6 个散落字段的归位问题 |
| 续推候选 LoopContinuationIntent 化 | **采纳（兼容现有 Continuation）** | 现有 Continuation 单值决策，扩展为候选集合是 goal/compact 真实需求方向 |
| 独立 LoopContextDelegate 等四个 Delegate trait | **不采纳（改为"内部薄接口 + 生产实现"）** | 本仓不是四家 SDK 场景；服务查找天然在 Cordis PluginRunContext 里，抽 Delegate 会把一次服务调用变成两层跳 |

一句话：**跨 crate 的模型请求契约放本仓契约层 `core-runtime-services`，引擎自用的交换类型放插件内部
`loop_runtime/exchange.rs`，核心数据结构在 loop_runtime 内重构，调用点保留现有"直接调用 Cordis 服务"
的形态但收敛；外部契约仓（CodeAgentContracts）零修改。**

## 1. 现状事实（代码级核对）

以下均相对 `crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/`，外部类型来自 CodeAgentContracts rev `72ba818`。

### 1.1 核心数据结构现状

- `LoopContext`（context.rs:26）：19 个字段平铺。其中 `report: LoopReport` 是**进行中持续可变的账本**
  （V2.2 §6.2 明确反对：报告应由运行事实在结束时生成，不应是第二份账本）；`latest_assistant_message`、
  `first_message_id`、`interruption_notice_written`、`pending_notice`、`usage_unknown`、`settle_deadline`
  六个字段语义各异（报告投影源、会话写入状态、结算控制），混在同一层。
- `CurrentTurn`（context.rs:16）：`request: Option<AdapterCall>` + `model_content: Vec<ContentBlock>` +
  `tool_calls: Vec<ContentBlock>` + `tool_blocks: BTreeMap<String, BlockLocation>` + `summary: TurnSummary`。
  请求提交后 `request.take()`（llm_request_invoke.rs:147），之后**没有任何提交事实残留**——谁也不知道
  这轮请求发给了哪个模型、带什么参数；summary.model_submitted 只有一个 bool。
- `LoopPayload`/`LoopTurn`（外部契约 loop.rs:296/316）：Waterfall 载荷。**`LoopTurn.messages`
  从未被引擎填充**（全仓 grep 无写入点）——它正是 V2.2 §1 原则 4 说的"长期维护的镜像"失真案例。
  `model_response: String`（拼接文本）、`tool_calls: Vec<String>`（工具名列表）是弱类型镜像，
  真实数据在 CurrentTurn 里。
- `StopState` + `usage_unknown: bool` + `check_model_budget()`：预算检查逻辑分散在 context.rs 的
  四个方法里。

### 1.2 与外部服务的耦合点（P0 验收项对应）

| 文件 | import 的外部类型 | 用途 |
|---|---|---|
| context.rs | `AdapterCall`、`ContentBlock`（model-access） | CurrentTurn.request / model_content / tool_calls |
| context_assembly_invoke.rs | `RequestContext`、`AdapterMessage`、`SystemBlock`、`ToolSchema`、`QuerySource`（context-mgmt + model-access） | 装配请求 |
| llm_request_invoke.rs | `LlmRuntimeService`、`PrepareCallOptions`、`CallControls`、`Chunk`、`ModelReply`、`CallFailure`、`CallContext` | 模型调用 |
| tool_runtime.rs | `ToolRuntimeService`、`ToolPreparedCall`、`ToolPreparation`、`ToolCall`、`ToolCallContext`、`ToolAuthority` | 工具调用 |
| session_append_invoke.rs | `SessionService`、`Message`、`MessageBlock`、`ConversationMessage`、`AppendReceipt` | 会话写入 |

核心模块 6 个文件全部 import model_access_contracts / context_management_contracts /
tool_execution_contracts / context_management_contracts（session）。这就是 V2.2 P0 验收
"Loop core 不 import 服务类型"要消灭的现状。

### 1.3 V2.2 文档没看到、但本仓存在的关键事实

1. **模型调用不是 Loop 直接发起**。`llm_request` 里是 `SessionModelRoutes::resolve` → `service.bind` →
   `prepared.stream(request)`，会话级模型路由解析在 Loop 内做（llm_request_invoke.rs:60-64）。模型
   target/controls 从 `AgentContext.model`（`ModelRef{provider, model, reasoning_effort, max_tokens}`）
   提取——即 V2.2 §9.1 说的 "model target/controls 另从 AgentContext 读取" 在本仓是确凿现状。
2. **流式回复的会话写入是逐块流式**（llm_request_invoke.rs:179-231）：pending 缓冲一个块 + attempt
   切换时收尾 + Finish 时带 usage 写最后一个块。usage 锚点语义（缓存命中从 input 扣出、单列
   cache_read，session_append_invoke.rs:271-283）是本仓与 Session 服务的既有约定，V2.2 的
   `LoopSessionEntry::ModelBlock` 设计与此吻合但需按此实现。
3. **工具结果消息构造在 Loop 内**（tool_result_message，session_append_invoke.rs:345）：
   失败/拒绝/取消/未知 → is_error 标记 + result_text 投影。V2.2 §10.2 "Loop 对所有调用生成关联正确的
   模型结果消息" 本仓已做到，迁 Adapter 时这段逻辑属于"投影规则"，必须原样带走。
4. **`first_message_id` 报告字段有真实消费方**（RunReport / AgentCompleted / RunContinuationInput 三处
   透传，监听器用 uuid 定位 Run 的消息）。
5. **`goal` 插件在 AfterTurnEnd 时写 `payload.extras["loop.notice"]`**（goal/src/continuation.rs:376-379），
   Loop 在 run_turn 尾部取走并写入会话（engine.rs:337）。键名在两个插件仓各写一份字面常量
   （插件不能互相依赖），这是现有协作约定。
6. **`session-management` 的 context_attachments 监听器读 `hook.payload.agent_context`**（171 行）
   判断子代理。Waterfall 载荷携带 agent_context 是被消费的事实，不能按 V2.2 §12.3 草图直接砍掉。

## 2. 目标架构

```mermaid
flowchart LR
    subgraph CORE[Loop 核心 loop_runtime/]
        LC[LoopContext：内部根工作区]
        TC[TurnContext：单轮工作区]
        TB[ToolBatch]
    end
    subgraph LOCALCONTRACTS[本仓契约层 core-runtime-services]
        REQ[LoopModelRequest / LoopExchangeContext / LoopModelRequestHook]
    end
    subgraph PLUGINEXC[插件内交换类型 exchange.rs：新]
        OUT[LoopModelOutcome / LoopModelDispatch / LoopExchangeError 等]
    end
    subgraph EXTERNAL[外部契约仓 CodeAgentContracts：零修改]
        PAY[LoopPayload / LoopInput / LoopReport 等：既有]
    end
    subgraph ADPT[调用点 adapter（本仓内薄层）]
        MA[模型调用点]
        TA[工具调用点]
        SA[会话写入点]
        CA[上下文装配点]
    end
    subgraph EXT[外部服务（CodeAgentContracts 定义）]
        LLM[LlmRuntimeService]
        TR[ToolRuntimeService]
        SS[SessionService]
        CS[ContextService]
    end
    CORE -->|请求草稿| LOCALCONTRACTS
    CORE -->|执行结局| PLUGINEXC
    CORE -->|载荷与报告| EXTERNAL
    CORE -->|"借用薄接口"| ADPT
    ADPT -->|Cordis ServiceRef| EXT
```

要点：

- **交换契约定义在插件内部 `loop_runtime/exchange.rs`**（`pub(super)` 可见性）。判据：全部消费方
  在 agent-runtime crate 内（核心构造、调用点消费），客户端与外部插件消费的是事件与 LoopReport。
  无跨 crate 消费方 → 不建契约 crate，契约仓零修改。
- **Loop 核心不 import 四个服务 crate**：交换类型只引用 `core_contracts::structured_model` 的类型
  （`AdapterMessage`/`ContentBlock`/`SystemBlock`/`ToolSchema`/`ModelUsage` 实际定义在 core-contracts，
  model-access-contracts 只是 re-export），核心连 model-access 都不需要 import，P0 门禁直接达成。
- **晋升路径预留**：未来若其他 crate 需要这些类型，按 AGENTS.md 规则（Agent 核心插件契约进
  CodeAgentContracts）做一次机械搬移——类型只依赖 core-contracts，两个仓都可见，是晋升不是返工。
- **薄接口替代 V2.2 的四 Delegate**：本仓的服务调用天然是 `PluginRunContext::get::<Service>` +
  `call_async`，抽独立 Delegate trait 意味着每次调用两层跳且测试替身仍要造。改为：核心定义
  `LoopPorts` 形态的内部 trait（与 agent-kernel 的 KernelPorts 同构思路——本仓已有先例），
  生产实现就是现在 invoke 文件里的调用逻辑，位置不变，只是类型依赖翻转。
  测试用 Mock 实现 `LoopPorts`，与生产等价（agent-kernel 的 kernel.rs 就是这么做的）。

## 3. 数据结构设计

### 3.1 内部：LoopContext 重构

```rust
/// Loop 运行上下文：一次 Run 的根工作区。字段按"输入 / 累计事实 / 当前轮 / 控制 / 扩展 / 内部"分组。
struct LoopContext {
    // —— Run 输入（只读）——
    input: LoopInput,
    /// 待提交的有效输入；Waterfall 覆盖写入，被消费（写入会话）后置空。
    /// 替换现有 input.prompt 直接被覆盖的做法：原始输入不被改写（V2.2 §6.1 effective_prompt）。
    effective_prompt: Prompt,
    limits: LoopLimits,

    // —— 累计事实（Run 级，Engine 独占写）——
    state: RunState,

    // —— 当前轮 ——
    /// 开启一轮时创建，本轮结算并做完续推决策后置回 None。
    /// 现有 run_turns 在结算后 `ctx.current_turn = Default::default()` 的做法改为置回 None。
    current_turn: Option<TurnContext>,
    /// 监听器在上一轮结束时请求写入、尚未写入会话的轮间通知正文。
    /// 下一个 Turn 开启前取出并写入会话；没有下一个 Turn 时随运行结束丢弃。
    pending_notice: Option<String>,

    // —— 控制与内部 ——
    control: LoopControl,
    internal: LoopInternal,
}

/// 运行累计记录：只记已发生的事实，不是状态机，也不是进行中的报告账本。
struct RunState {
    usage: LoopUsage,                    // 见下
    completed_turns: Vec<TurnSummary>,   // 对应现 report.turns；V2.2 命名 completed_turns
    errors: Vec<LoopError>,
    continuation_history: Vec<ContinuationRecord>,
}

/// Loop 累计用量：吸收现有 usage_unknown: bool + report.usage 双散落。
struct LoopUsage {
    known: UsageSummary,
    /// 有已提交但未报告用量的模型请求时为真（预算无法判断时拒绝后续请求）。
    has_unknown: bool,
}

/// Loop 运行控制：终态仲裁。取消令牌不在这里重复保存，统一从 `input.cancellation` 读取。
struct LoopControl {
    /// 停止状态，与句柄共享：句柄在运行任务之外登记中断，引擎登记停止和失败。
    stop: Arc<Mutex<StopState>>,
}

/// Loop 内部管理数据：不向扩展暴露。
struct LoopInternal {
    events: EventContext,                // 现 3 个散落的事件作用域字段
    settlement: SettlementState,         // 现 settle_deadline + interruption_notice_written
    /// 报告投影源：运行结束生成 LoopReport 时取走。
    first_message_id: Option<String>,
    /// 上一轮已结算的助手文字（报告 reply 的来源）。
    latest_assistant_message: Option<String>,
}

/// 事件作用域集合（字段同现状三个作用域字段，集中封装）。
struct EventContext {
    session_scope: Option<EventScopeBinding>,
    public_scope: Option<EventScopeBinding>,
    turn_scope: Option<ScopeLease>,
}

/// 收尾结算状态。
struct SettlementState {
    deadline: Option<Instant>,
    interruption_notice_written: bool,
}
```

**与现状的差异明细**：

| 现状 | 目标 | 为什么 |
|---|---|---|
| `report: LoopReport` 持续可变（outcome/usage/errors/turns/continuation_history 边跑边写） | `state: RunState` 只存事实；`LoopReport` 在 `finish_report` 时由 RunState + LoopInternal 投影生成 | 消除"第二份账本"；报告字段（outcome/stop_reason/reply/first_message_id/cleanup）是结算概念，不该在执行期间可变 |
| `usage_unknown: bool` + `report.usage` 分离 | `LoopUsage{known, has_unknown}` | 未知用量是用量完整性的一部分，不是独立布尔 |
| `input.prompt` 被 `adopt_payload` 直接覆盖 | `effective_prompt` 独立字段 | 原始输入不被改写；覆盖消费后置空语义保留（现 adopt_payload 的 prompt.take() 逻辑等价迁移） |
| `current_turn: CurrentTurn`（永不 None，结算后 Default） | `current_turn: Option<TurnContext>` | None 有明确语义：未开轮 / 已释放；V2.2 §6.1 |
| 6 个杂项字段平铺 | 归入 LoopInternal / pending_notice | 职责分离（CLAUDE.md 编码原则 1） |
| `payload: LoopPayload` 常驻 | 删除常驻；Waterfall 时按阶段构造快照载荷 | 见 §3.4 |

**扩展的读取入口保持不变**。`LoopContext` 现在对扩展公开的读取方法和停止请求，重构后全部保留，
实现改为从新的字段读取：

| 方法 | 现在读取 | 重构后读取 |
|---|---|---|
| `prompt()` | `input.prompt` | `effective_prompt` |
| `run_id()`、`agent_context()`、`inheritance_tree()` | `input` | `input`（不变） |
| `is_cancelled()`、`cancelled()` | `input.cancellation` | `input.cancellation`（不变） |
| `usage()` | `report.usage` | `state.usage.known` |
| `limits()` | `limits` | `limits`（不变） |
| `continuation_history()` | `report.continuation_history` | `state.continuation_history` |
| `turns()` | `report.turns` | `state.completed_turns` |
| `current_turn()` | `current_turn.summary` | `current_turn.summary`（不变） |
| `stop_reason()` | `stop` | `control.stop` |
| `request_stop()` | `stop` | `control.stop` |

### 3.1.1 从上下文组装到模型请求入参的数据结构

这一段覆盖"向上下文服务要快照"到"把请求交给模型服务"之间的全部数据。现状是一条直线：
装配得到 `RequestContext`，Loop 加工后拼成 `AdapterCall` 存进 `CurrentTurn.request`，提交时再从
`AgentContext` 现取模型和输出上限。模型信息在这一段里有四种表示，见下表。

#### 现状：四种模型表示

| 表示 | 类型 | 来源 | 谁在用 |
|---|---|---|---|
| 实例模型配置 | `agent_runtime_contracts::ModelRef`（`provider`、`model`、`reasoning_effort`、`max_tokens`） | `AgentContext.model` | Loop 读它，自己换算 |
| 装配用模型 | `core_contracts::ModelRef`（`provider_id`、`model_id`） | Loop 由实例配置换算；实例未配置时 `model_id` 为空串 | 上下文服务 |
| 提交用目标 | `model_access` 的 `ModelTargetOptions`（`route`、`model_id`，都可省略） | Loop 由实例配置换算 | 模型服务 `prepare_call` |
| 实际使用的模型 | `core_contracts::ModelRef` | 模型服务 `prepare_call` 返回的 `PreparedCall.model_info.model` | 目前无人读取 |

现状的三个问题：

1. **实例没有配置模型时，装配用的是空模型**（`model_id` 为空串，`context_assembly_invoke.rs:84`）。
   上下文服务按"模型未知"处理模型相关的段落，而模型服务实际会选出一个具体模型。两者不一致。
2. **请求在装配之后、提交之前没有稳定的模型字段**。`AdapterCall` 里没有模型，提交时才从
   `AgentContext` 再读一次。waterfall 如果要换模型，没有字段可改。
3. **实际使用的模型没人读**。`PreparedCall.model_info` 里有模型服务解析出的模型，Loop 没有
   读取它，回复事件里的 `model_id` 取的是实例配置。

#### 目标数据结构

这一段只保留三个结构，都定义在 `core-runtime-services`：

```rust
/// 向上下文服务请求装配时给出的条件。
#[derive(Clone)]
pub struct LoopContextAssemblyQuery {
    /// 本次请求打算使用的模型。调用方已知道模型时给出具体值；
    /// 由模型服务按会话选模时给出 None。
    pub model: Option<ModelRef>,
    /// 请求来源："main"、"subagent" 或其他来源标签。
    pub query_source: String,
}

/// 上下文装配的产出：模型这次能看到和调用的全部内容。
#[derive(Clone)]
pub struct LoopContextAssembly {
    /// 系统提示块。
    pub system_prompt: Vec<SystemBlock>,
    /// 按顺序排列的历史消息。
    pub messages: Vec<AdapterMessage>,
    /// 按宿主工具策略过滤后的工具声明。
    pub tools: Vec<ToolSchema>,
}

/// 交给模型服务的请求入参。
#[derive(Clone)]
pub struct LoopModelRequest {
    /// 本次请求的标识，每个逻辑请求唯一；模型服务内部的传输重试沿用同一个标识。
    pub request_id: RequestId,
    /// 本次请求使用的模型，类型是 `core_contracts::ModelRef`。
    /// 模型请求前的 waterfall 可以修改它（§3.7）。
    /// 实例没有配置模型时如何取值尚未决定，见下方"装配用哪个模型"。
    pub model: ModelRef,
    pub system_prompt: Vec<SystemBlock>,
    /// 按顺序排列的历史消息。
    pub messages: Vec<AdapterMessage>,
    /// 最终暴露给模型的工具声明。
    pub tools: Vec<ToolSchema>,
    /// 单次请求的参数。
    pub options: LoopModelOptions,
}

/// 单次模型请求的参数。未设置的项使用模型默认值。
#[derive(Clone)]
pub struct LoopModelOptions {
    /// 输出 token 上限。
    pub max_output_tokens: Option<u64>,
    /// 推理强度。
    pub reasoning_effort: Option<String>,
}
```

与上一版相比的变化：

- `LoopModelOptions` 去掉了 `temperature`。实例配置里没有这个值，没有任何来源会填它。
- `reasoning_effort` 的类型从 `String` 沿用实例配置的写法，保持不变。

#### 现有类型如何对应到新结构

| 现有类型 | 去向 |
|---|---|
| `RequestContext` | 只在调用点内使用。它的 `system`、`messages`、`tools` 三个字段搬进 `LoopContextAssembly`；`session_id`、`revision`、`model`、`query_source` 留在调用点 |
| `AdapterCall` | 只在调用点内由 `LoopModelRequest` 构造。`purpose` 固定为 `Primary`，`signal` 取运行的取消令牌，`budget`、`task_budget`、`metadata` 由调用点填写 |
| `ModelTargetOptions` | 只在调用点内由 `LoopModelRequest.model` 构造 |
| `CallControls` | 只在调用点内由 `LoopModelRequest.options` 构造；`max_output_tokens` 换算为 `max_output_tokens_override` |
| `PreparedCall.model_info.model` | 调用点读取它，作为实际使用的模型交给引擎，见下面的"实际使用的模型" |

#### 装配用哪个模型

`LoopContextAssemblyQuery.model` 是可省略的，两种情况：

| 情况 | 装配用模型 | 说明 |
|---|---|---|
| 实例配置了模型 | 实例配置的模型 | 与现状一致 |
| 实例没有配置模型 | `None` | 由上下文服务决定如何处理模型相关段落 |

实例没有配置模型时，模型服务会在提交时按会话选模或部署默认模型选出一个具体模型。现状在这个
情况下传空模型给上下文服务，与模型服务实际选出的模型不一致。要让两者一致，需要在装配之前
就知道模型服务会选哪个模型；模型服务的 `prepare_call` 能返回它，但它同时会占用一次分发机会，
不能在装配前单独调用。这一点尚未决定。

#### 数据流

```text
LoopContextAssemblyQuery { model, query_source }
        │
        ▼
上下文服务 get_request_context ──► RequestContext
        │  （调用点内）
        ▼
工具策略过滤、补全未闭合的工具调用
        │
        ▼
LoopContextAssembly { system_prompt, messages, tools }
        │  加上 request_id、model、options
        ▼
LoopModelRequest  ──存入 TurnContext.request──►  Prepared(LoopModelRequest)
        │
        ▼
loop.model_request waterfall（§3.7，可修改）
        │
        ▼
Prepared(LoopModelRequest) ──提交──► Submitted(LoopModelRequestSummary)
        │  （调用点内）
        ▼
AdapterCall + PrepareCallOptions ──► 模型服务 prepare_call ──► PreparedCall
```

#### 实际使用的模型

模型服务在 `prepare_call` 返回的 `PreparedCall.model_info.model` 里给出实际使用的模型。调用点
读取它并交给引擎，引擎用它做两件事：

- 写进 `LoopModelRequestSummary.model`。摘要记录的是实际提交并被模型服务接受的模型。
- 作为模型回复事件里的 `model_id`。现状取的是实例配置里的模型，实例没有配置时为空。

`LoopModelRequest.model` 在实例没有配置模型时如何取值尚未决定。`core_contracts::ModelRef` 的
`model_id` 是必有字段，没有"未指定"的表示，所以按方案 A 实施时需要把这个字段改为
`Option<ModelRef>`。三个候选方案：

| 方案 | 做法 | 代价 |
|---|---|---|
| A | 装配时 `model` 为 `None`，请求里也留空，由模型服务在提交时选模；实际模型提交后从 `PreparedCall` 读取 | 装配与实际模型可能不一致，但摘要和事件不再报错模型 |
| B | 装配前调用模型服务的 `model_context_window(None)`，如果它返回选中的模型就用它装配 | 尚未确认该接口对空目标返回什么 |
| C | 调用点直接查询会话的选模记录 | 要多依赖一个选模接口，并与模型服务的选模逻辑重复 |

#### 提交前对模型的校验

waterfall 可以修改 `LoopModelRequest.model`。调用点在构造 `PrepareCallOptions` 时把它转成
`ModelTargetOptions`，模型服务在 `prepare_call` 里校验它是否存在、调用方是否有权使用。校验不通过
时 `prepare_call` 返回 `CoreError`，请求不会发出，本轮记为模型请求阶段的 `InvalidRequest` 错误。
这一步不需要 Loop 自己再查一次模型目录。

### 3.2 内部：TurnContext

```rust
/// 单轮执行上下文：一次逻辑模型请求及其工具执行、阶段事实与续推候选。
struct TurnContext {
    turn_id: TurnId,
    index: u32,
    /// 请求工作状态：草稿可改，提交后只留摘要（V2.2 ModelRequestState）。
    request: ModelRequestState,
    /// 模型请求执行结局；只在 Finish（成功/失败/取消）后存在。
    outcome: Option<LoopModelOutcome>,
    tools: ToolBatch,
    /// 本轮摘要，随阶段更新，含阶段记录和本轮错误；扩展经 `LoopContext::current_turn()` 读取，
    /// 结算时归档到运行记录。
    summary: TurnSummary,
    /// 本轮续推候选，结算后由引擎裁决。
    continuation: ContinuationState,
}
```

```rust
/// 模型请求工作状态：区分未装配、已准备、已提交。
enum ModelRequestState {
    /// 尚未装配（Turn 刚开启）。
    Unprepared,
    /// 已装配、Waterfall 可修改的请求草稿。
    Prepared(Box<LoopModelRequest>),
    /// 已提交：请求本体已 move 给调用点，只保留身份与参数摘要。
    Submitted(LoopModelRequestSummary),
}

/// 提交后保留的请求摘要（V2.2 §6.3）。
struct LoopModelRequestSummary {
    request_id: RequestId,
    /// 实际提交的模型，即 `core_contracts::ModelRef`。
    model: ModelRef,
    options: LoopModelOptions,
}
```

**关键收益**：现状 `request.take()` 后什么都没有，`reply_model()` 只能回头读 `input.agent_context`
猜模型。摘要让"这轮实际请求了什么"成为可审计事实（V2.2 P1 验收项：事实不可篡改）。

`PhaseRecord`、`TurnSummary`、`ErrorPhase`、`LoopError` 等沿用现有契约——V2.2 附录 A 也注明这些
"完整字段待核对"，本仓现状即权威定义，不动。

### 3.3 内部：ToolBatch

```rust
/// 工具调用批次：按原模型调用顺序维护每个调用的状态；执行计划在准备完成后确定。
struct ToolBatch {
    calls: Vec<ToolCallState>,
    plan: Option<ToolExecutionPlan>,
}

/// 单工具调用状态。
struct ToolCallState {
    /// 关联模型响应里的块索引（V2.2 source_block_index）。
    source_block_index: u32,
    /// 现有公开事件所需的 BlockLocation（message_id/part_id/started_at_ms）。
    location: Option<ev::BlockLocation>,
    /// 模型原始 ToolUse 块（现 tool_calls: Vec<ContentBlock> 的归位）。
    call: ContentBlock,          // ToolUse
    /// 只有实际执行参数被 hooks 改写时才保留（V2.2 effective_call）。
    effective_call: Option<ContentBlock>,
    state: ToolState,
}

enum ToolState {
    Pending,
    /// 准备凭据只存在于局部执行编排中，不放入公开数据（V2.2 §10.3，与现状 PreparedSlot 一致）。
    Prepared { effect: LoopToolEffect },
    Running,
    Settled(ToolResult),
}

/// 并发约束：融合现有 CallEffect（tool_batch.rs:12）与 V2.2 LoopToolEffect，同一语义。
enum LoopToolEffect { Parallel, Exclusive, Unknown }

struct ToolExecutionPlan {
    mode: BatchMode,                     // 沿用现有 tool_batch.rs 的 BatchMode
    max_parallelism: NonZeroUsize,       // 新增：宿主并发上限（现为隐式无限）
}
```

现有 `tool_batch.rs` 的 `PreparedSlot`/`batch_mode`/`ResultSlots` 纯函数逻辑（判定规则：一个
Exclusive/Unknown → 整批串行；结果按调用顺序归并）**全部保留**，V2.2 §10.3 也只是重述了同样的
规则。变化只是数据归位：`CurrentTurn.tool_calls`（Vec<ContentBlock>）+ `tool_blocks`
（BTreeMap<String, BlockLocation>）+ `payload.turn.tool_results` 三处 → `ToolBatch` 一处。

### 3.4 LoopPayload 的处置（与 V2.2 的最大分歧点）

V2.2 §1 原则 4 说"Waterfall 修改实际工作数据，而不是长期维护的镜像 Payload"。本仓处置：

**停写（字段保留，不删契约）**（镜像失真，但删除需契约仓 PR——本仓零契约修改约束下改为"引擎停写、字段永远 default"）：
- `LoopTurn.messages` —— 从未填充，维持。
- `LoopTurn.model_response: String` —— 停写；`close_turn()` 的 `latest_assistant_message` 改从
  TurnContext.outcome 投影。字段留在契约里永远为空（serde 兼容、Clone 惰性，零破坏）。
- `LoopTurn.tool_calls: Vec<String>` —— 停写；消费方（测试）改读 ToolBatch 投影。
- `LoopTurn.tool_results` —— 停写；真实结果在 `ToolBatch.calls[i].state`。

死字段清理成为可无限期推迟的惰性任务：`LoopPayload.turn` 的写入点只在本仓引擎、读取点只在本仓
测试（已逐仓 grep 验证：goal 只写 `payload.extras`，session-management 只读 `payload.agent_context`，
无外部消费者）。未来做契约仓清理 PR 时一并处理 `delegates.rs` 的死类型
（`ContextAssemblyInput`/`ModelRequestInput` 等——两仓均无实现方、无调用方）。

**保留并显式定位为"受控回写通道"**（现有行为契约，有真实消费方）：
- `LoopPayload.prompt` —— 覆盖输入的回写（`adopt_payload` 现有语义，测试矩阵依赖）。
- `LoopPayload.stop_signal` —— 监听器停止请求回写（engine.rs:317 take）。
- `LoopPayload.extras` —— 命名空间化插件数据（goal 的 loop.notice 走这里）。
- `LoopPayload.agent_context` —— 只读快照字段，session-management 消费（保留 Clone 语义）。

`LoopPayload` 不再是 LoopContext 的常驻字段；每次 Waterfall 边界**按阶段构造**：
生命周期/阶段瀑布的载荷 = `{ 身份字段, 阶段事实快照, 回写通道(extras/stop_signal/prompt) }`。
回写采纳仍在 `adopt` 点（现 adopt_payload 逻辑），失败不提交。这符合 V2.2 §12.3 "若 Cordis 仅
支持 Clone Payload，则只传当前阶段工作数据并在成功后原子采纳" 的降级路径——本仓正是这个情况。

`LoopTurn` 整体不再被引擎使用（字段保留见上）；Waterfall 载荷中需要的轮事实由 `TurnSummary`
（已结算）/ 阶段快照（进行中）承担。

### 3.5 交换契约

交换类型按是否有跨 crate 消费方分两处存放（V2.2 §15 common.rs 的本仓落地；不进外部契约仓的
理由见 §2 要点）：

- **`core-runtime-services`（本仓契约层，`pub`）**：`LoopExchangeContext`、`LoopCallControl`、
  `LoopContextAssemblyQuery`、`LoopContextAssembly`、`LoopModelRequest`、`LoopModelOptions`。它们是 §3.7 waterfall 载荷的一部分，
  发布方与监听方必须引用同一个类型。
- **插件内部 `loop_runtime/exchange.rs`（`pub(super)`）**：`LoopExchangeError`、`LoopErrorKind`、
  `LoopRetryHint`、`LoopModelOutcome`、`LoopModelResponse`、`LoopModelFinishReason`、
  `LoopPartialModelResponse`、`LoopModelDispatch`。只有引擎消费。

```rust
/// 外部交换身份上下文：关联五级身份与当前 Turn；不是授权凭据。
pub struct LoopExchangeContext {
    pub runtime_id: RuntimeId,
    pub session_id: SessionId,
    pub agent_instance_id: AgentInstanceId,
    pub submission_id: SubmissionId,
    pub run_id: RunId,
    pub turn_id: Option<TurnId>,
}

/// 外部调用控制：取消信号 + 进程内截止时间。
pub struct LoopCallControl {
    pub cancellation: CancellationToken,
    pub deadline: Option<Instant>,
}

/// 交换错误：稳定分类 + 细分码 + 诊断 + 重试提示。
pub(super) struct LoopExchangeError {
    pub kind: LoopErrorKind,
    pub code: String,
    pub message: String,
    pub retry_hint: Option<LoopRetryHint>,
}

/// 交换错误分类：从现有错误类型归一（映射表见 §3.6）。
pub(super) enum LoopErrorKind {
    Unavailable, InvalidRequest, Unauthorized, Timeout, Cancelled,
    ContextLimit, RateLimited, Transport, Unsupported, Protocol, Internal, Other,
}

/// 重试提示：外部服务的等待建议，不是自动重试授权。
pub(super) struct LoopRetryHint { pub retry_after: Option<Duration> }
```

请求侧的结构（`LoopContextAssemblyQuery`、`LoopContextAssembly`、`LoopModelRequest`、
`LoopModelOptions`）定义见 §3.1.1，这里不重复。下面是引擎自用的结局类型（插件内部 `exchange.rs`）：

```rust
/// 模型请求执行结局：统一成功 / 失败 / 取消，保留部分响应与提交事实。
pub(super) enum LoopModelOutcome {
    Completed(LoopModelResponse),
    Failed { error: LoopExchangeError, partial: Option<LoopPartialModelResponse>, dispatch: LoopModelDispatch },
    Cancelled { partial: Option<LoopPartialModelResponse>, dispatch: LoopModelDispatch },
}

pub(super) struct LoopModelResponse {
    pub content: Vec<ContentBlock>,
    pub usage: Option<ModelUsage>,
    pub finish_reason: LoopModelFinishReason,
}

pub(super) enum LoopModelFinishReason { Stop, ToolCalls, MaxTokens, ContentFilter, Other(String), Unknown }

/// 失败/取消前已完成的内容块与已知用量。
pub(super) struct LoopPartialModelResponse {
    pub completed_blocks: Vec<ContentBlock>,
    pub usage: Option<ModelUsage>,
}

/// 提交事实：确定未提交 / 已提交 / 状态未知（现状只有 summary.model_submitted 一个 bool）。
pub(super) enum LoopModelDispatch { NotSubmitted, Submitted, Unknown }
```

**类型引用核对（支撑 P0 门禁）**：`AdapterMessage`/`ContentBlock`/`SystemBlock`/`ToolSchema`/
`ModelUsage` 全部实际定义在 `core-contracts/src/structured_model.rs`（model-access-contracts 的
`inference.rs` 只是 `pub use core_contracts::structured_model::*` 转发）。因此两处存放的交换类型都只需
`use core_contracts::structured_model::{...}`；`ModelRef` 取自同一 crate 的 `core_contracts::ModelRef`。
`core-runtime-services` 已依赖 `core-contracts`，不需要新增依赖。Loop 核心与交换层不 import `model-access-contracts`。

**与 V2.2 的裁剪**：

- **消息与内容块沿用 `AdapterMessage`/`ContentBlock`/`SystemBlock`/`ToolSchema`**，不造 `Message`/
  `ContentBlock` 平行类型（V2.2 §5 说"先核查公共协议是否已可复用，满足就直接复用"——本仓核对结论
  是可用：AdapterMessage/ContentBlock 已 `[non_exhaustive]`，未知块 Extension 可无损往返，
  Thinking 带 signature，ToolUse 带 caller，满足 V2.2 §5 的全部语义要求表）。
- **metadata 字段删除**（V2.2 自己注明"当前传 None，不先引入无消费者字段"；CallMetadata 的
  query_source 等由调用点从 ExchangeContext 派生）。
- **流事件不重造**：Loop 侧消费 `Chunk`（已有协议），`ReplyEventEmitter` 的转换职责不变。
  补强点：outcome 构造时从流消费侧携带 `dispatch` 与 `partial`，这是纯 Loop 内部增强，
  不触碰 Chunk 协议。`Chunk::Start(BlockHeader)` 已含 attempt_id/message_id/resolved_model_id，
  满足 V2.2 流事件信封的"request/attempt 关联"要求；sequence 是 SDK 聚合层概念，Loop 不需要。

工具与上下文交换：**不引入新类型**。`LoopToolPrepareRequest` 等与 tool-execution-contracts 的
`ToolCall`/`ToolCallContext`/`ToolPreparation`/`ToolInvocationResult` 一一对应且后者已是类型安全设计
（不透明凭据、effective_arguments、execution state 三态），再包一层是纯改名。上下文装配的
`RequestContext` 同理。这两条边界**直接复用公共协议**（V2.2 §1 原则 7：不为隔离丢掉成熟类型）。

会话写入：**保留 `Message`/`MessageBlock` 直接构造**（投影规则在本仓 Loop 内，见 §1.3 第 3 点），
但把写入调用收敛到会话写入点（§3.6），operation_id 幂等列 §5 待协商。

### 3.6 调用点（Adapter 的本仓形态）

不建 Delegate trait 层。四个 invoke 文件保留，但：

1. **输入输出类型换成交换契约**：`context_assembly_invoke.rs` 产出 `LoopModelRequest` 草稿（不再
   产出 AdapterCall）；`llm_request_invoke.rs` 消费 `LoopModelRequest`、产出 `LoopModelOutcome`；
   会话写入点消费统一的写入意图。
2. **`CallContext` 构造收敛**：现在模型调用（llm_request_invoke.rs:98）与工具调用
   （tool_runtime.rs:209）各拼一份 CallContext，RunId 冒充 RequestId/TraceId。收敛为一个
   `LoopExchangeContext::to_call_context()` 转换（RequestId 用真实请求 ID 生成规则，见 §5）。
3. **`BatchRuntime` trait（tool_execution_invoke.rs:416）保留**——它已经是"核心编排不碰服务"的
   正确形态（测试替身先例），LoopPorts 思路与它同源，不重复发明。

### 3.7 模型请求前的修改 waterfall（`agent-runtime/loop.model_request`）

模型请求提交前发一个 waterfall，允许其他插件修改这次请求。它取代现有 `loop.phase` 在
`Before(ModelRequest)` 处只能改 `LoopPayload`、改不到真实请求的局面。

**放置位置：本仓契约层 `core-runtime-services`**（不是插件内部，也不进外部契约仓）。原因：
waterfall 的载荷类型必须被发布方和所有监听方共同引用，Cordis 按类型身份路由事件，所以它必须
是跨 crate 可见的契约。本仓契约层已有大量事件定义先例，其中 `core-runtime-services` 正是为
"依赖 Core 自身 crate 或传输运行时的 Service 槽"设的归属（AGENTS.md），已有 24 个插件依赖它，
新监听方不需要新增任何依赖。外部契约仓保持零修改。

```rust
/// `agent-runtime/loop.model_request` 的载荷：本次模型请求的可修改草稿与只读背景。
#[derive(Clone)]
pub struct LoopModelRequestHook {
    /// 本次 Run 的身份与当前轮次，供监听方关联自己的状态。
    pub exchange: LoopExchangeContext,
    /// 只读背景：本次 Run 的 Agent 实例快照。监听方据此判断子代理、来源等。
    pub agent_context: Arc<AgentContext>,
    /// 待提交的模型请求草稿；监听方直接修改它，修改结果就是实际提交的请求。
    pub request: LoopModelRequest,
    /// 本轮到此刻的阶段结果，供监听方判断装配是否正常。
    pub context_assembly: PhaseResult,
}

/// 模型请求前的修改 waterfall；Output 与 Args 相同，监听方把修改后的载荷交给下游。
pub struct LoopModelRequestWaterfall;

impl cordis_rs::Event for LoopModelRequestWaterfall {
    const NAME: &'static str = "agent-runtime/loop.model_request";
    type Args = LoopModelRequestHook;
    type Output = LoopModelRequestHook;
}
```

**Cordis 约束决定了载荷形态**。`Event::Args` 必须满足 `Clone + Send + Sync + 'static`
（cordis-rs `event.rs:43`），所以载荷不能借用 `&mut LoopModelRequest`，只能是拥有所有权的
Clone 快照，并在每个监听方之间按值传递。这与 V2.2 §12.3 的降级路径一致（"只传当前阶段工作
数据并在成功后原子采纳"）。

**执行时序**（装配阶段之后、模型请求阶段之内，预算检查之后）：

```text
上下文装配完成
  → Before(ModelRequest) 扩展钩子（现有 LoopExtension::before）
  → loop.phase 前置 waterfall（现有，保持不动）
  → 预算检查 check_model_budget
  → loop.model_request waterfall        ← 新增
  → 采纳：成功则用返回的 request 替换草稿；失败则记录 BeforeHook 错误并跳过本次请求
  → 提交模型请求
```

**采纳规则**：

| 情况 | 处理 |
|---|---|
| waterfall 正常返回 | 用返回的 `request` 整体替换草稿，然后提交。这是唯一写入点，监听方的修改要么全部生效，要么不生效 |
| waterfall 返回错误 | 记为 `ModelRequest` 阶段的 `BeforeHook` 错误，本次模型请求不提交，本轮按现有出错流程结算 |
| 监听方未修改 | 原样传给下游，无额外开销 |
| 运行在此期间被取消 | 不提交，走现有取消结算 |

**监听方可改与不可改**：

| 字段 | 可否修改 | 说明 |
|---|---|---|
| `request.messages` | 可 | 增删改消息，例如注入提示、裁剪历史 |
| `request.system_prompt` | 可 | 改写系统提示块 |
| `request.tools` | 可 | 增删工具声明 |
| `request.options` | 可 | 调整输出上限、推理强度等 |
| `request.model` | 可 | 换模型。调用点在提交前校验它有效，见下方"换模型规则" |
| `request.request_id` | 不可 | 由引擎分配，采纳时无论监听方返回什么都恢复为引擎的值 |
| `exchange`、`agent_context` | 不可 | 只读背景；采纳时只取 `request`，这两个字段即使被改也不写回 |

**与 §3.5 的关系**：`LoopModelRequest` 与 `LoopExchangeContext` 原先设计为插件内部
`pub(super)` 类型。引入这个 waterfall 后它们成为跨 crate 契约，**需要从插件内部移到
`core-runtime-services`**，并在那里补 `Clone` 与字段注释。`LoopModelOutcome`、
`LoopModelDispatch`、`LoopExchangeError` 等只被引擎消费的类型仍留在插件内部。

**换模型规则**（允许监听方修改 `request.model`）：

| 规则 | 处理 |
|---|---|
| 取值 | `core_contracts::ModelRef.model_id` 不能为空；`provider_id` 可省略，表示由模型服务按模型标识解析接入 |
| 校验时机 | 调用点在提交前校验模型存在且调用方有权使用；不通过时记为模型请求阶段的 `InvalidRequest` 错误，请求不发出 |
| 路由 | 调用点按新模型准备调用，不再沿用装配时解析的会话路由 |
| 一致性 | 引擎不重新装配上下文，也不校验消息是否适配新模型；需要适配的监听方应在同一个 waterfall 里一并修改 `messages`、`system_prompt`、`tools` |
| 推理强度 | 实例模型配置（`AgentContext.model`）里的 `reasoning_effort`、`max_tokens` 不随 `model` 字段传递，它们在请求的 `options` 里；换模型时监听方按需一并修改 `options` |
| 选项冲突 | `request.options` 里的输出上限等由监听方自行确认对新模型仍然有效，调用点按新模型声明的上限校验 |
| 事件 | 模型回复事件里的 `model_id` 取实际提交的模型，不取实例配置里的模型 |

**工具声明的最终校验**：监听方可能新增工具声明。提交前由调用点按宿主工具策略
（`AgentContext.tool_policy` 的 allow/deny）再过滤一次，保证 waterfall 不能绕过工具策略，
与现有"最终工具声明仍需宿主策略校验"的要求一致。

**已知风险**：

- **换模型后请求与装配可能不一致**。上下文是按原模型装配的，提示词和工具格式可能与模型相关。
  允许修改（用户决定），按上方"换模型规则"处理。
- **`messages` 被改坏无法在引擎侧完全校验**。引擎只校验结构性约束（例如工具调用与工具结果
  配对），不校验语义。
- **修改的是完整请求**，包含全部历史消息，载荷克隆成本与上下文长度成正比；长会话下每个监听方
  传递一次全量克隆。若实测成为热点，可改为只传差异，但那需要重新设计载荷形态。

## 4. 迁移映射

| 现状代码 | 迁移目标 |
|---|---|
| `CurrentTurn.request: Option<AdapterCall>` | `ModelRequestState::Prepared(LoopModelRequest)`；提交时 move，留 `Submitted(summary)` |
| `CurrentTurn.model_content` | `TurnContext.outcome: Some(Completed(resp))` 的 `content` |
| `CurrentTurn.tool_calls` + `tool_blocks` | `ToolBatch.calls`（call + location + source_block_index） |
| `payload.turn.model_response` / `tool_calls` / `tool_results` | 停写（契约字段保留为空）；`latest_assistant_message` 由 outcome 投影；工具结果在 `ToolBatch.calls[i].state` |
| `payload.turn.messages` | 维持不填充（从未填充） |
| `report` 进行中账本 | `RunState`；`LoopReport` 结束时投影 |
| `usage_unknown` + `report.usage` | `RunState.usage: LoopUsage` |
| `latest_assistant_message` / `first_message_id` / `interruption_notice_written` / `settle_deadline` | `LoopInternal`（projection / settlement） |
| `input.prompt` 覆盖 | `effective_prompt` |
| `CurrentTurn.summary`（进行中） | `TurnContext.summary`（随阶段更新，结算时归档）；`turn_id` 移到 `TurnContext` 的独立字段 |
| `CurrentTurn.tool_calls` + engine.rs `complete_model_reply` 的块重排 | `ToolBatch` 构造（块顺序保持：`tools.insert(index, block)` 的 min 截断逻辑保留） |
| llm_request_invoke 的 `request.take()` | `ModelRequestState::take_request()`（Prepared→Submitted 转换） |
| `assemble_context` 里把实例模型配置换算成 `core_contracts::ModelRef`（实例未配置时给空串） | 调用点构造 `LoopContextAssemblyQuery { model, query_source }`；未配置时 `model` 为 `None` |
| `RequestContext { messages, system, tools, .. }` 解构 | 调用点加工后构造 `LoopContextAssembly`，`RequestContext` 不离开调用点 |
| 提交时从 `AgentContext.model` 现取模型和 `max_tokens` | 装配后即写入 `LoopModelRequest.model` 与 `options`；提交时只读请求 |
| 回复事件的 `model_id` 取实例配置 | 取 `PreparedCall.model_info.model`（§3.1.1 实际使用的模型） |
| stop_state.rs 全部 | 保留不动（LoopControl 内嵌） |

## 5. 待协商清单（本仓版本）

> 本设计在**契约仓零修改**约束下成立（用户决策 2026-12-12）。需要契约仓或外部服务配合的事项
> 全部隔离在下表，不阻塞四个实施步骤。

| 事项 | 现状 | 需要 |
|---|---|--- |
| Session 幂等 operation_id | `AppendReceipt{entry_seq, revision, receipt_id, uuid}`，无幂等键 | Session 服务确认是否支持；不支持则维持"读 revision → 条件写入"的现状（未知写入不盲目重试已满足 V2.2 §11 要求） |
| 模型失败 attempt 的用量 | `CallFailure.usage: Option<ModelUsage>` 已支持失败携带用量 | 无阻塞，Loop 侧照 `Option` 语义处理（None=未知，不假造零） |
| 模型 RequestId 生成 | RunId 字符串直接充当 RequestId（llm_request_invoke.rs:99-105、tool_runtime.rs:215-216） | request_id 生成规则：`{run_id}:{turn_index}:{attempt}` 或服务端分配；避免 RunId 冒充每次请求身份（本仓内部规则，不涉契约） |
| LoopPayload.extras 类型 | `BTreeMap<String, String>`（纯字符串值） | goal 已在用（loop.notice）；若 compact 等要传结构化数据需契约仓升级为 Value——本文按保持现状设计 |
| 契约仓死字段/死类型清理 | `LoopTurn` 字段停写后为死字段；delegates.rs 三个 Delegate trait 及阶段数据类型两仓无实现方无调用方 | 惰性任务，无限期推迟；未来做契约仓清理 PR 时一并处理 |
| 模型请求契约的归属 | `LoopModelRequest` 等放本仓契约层 `core-runtime-services` | 它属于 Agent 核心插件的跨插件契约，按 AGENTS.md 长期应在 CodeAgentContracts；本仓契约层是当前不改外部契约仓约束下的落点。未来迁入时是机械搬移，类型只依赖 core-contracts |
| 阶段瀑布 payload | 现带 `payload: LoopPayload` Clone | 保留 Clone 通道；载荷构造点改为按阶段快照（§3.4） |

## 6. 验收测试（对齐 V2.2 §16，按本仓裁剪）

| 优先级 | 验收点 | 本仓现状 |
|---|---|---|
| P0 | loop_runtime 核心与 exchange 模块不 import `model-access-contracts` / `context-management-contracts` / `tool-execution-contracts`（只依赖 core-contracts 交换类型 + 薄接口；调用点文件除外） | 现状不满足 → 目标（交换类型定义在 core-contracts 的 structured_model，已核实） |
| P0 | Mock LoopPorts / BatchRuntime 可独立运行全部轮次 | BatchRuntime 已有；LoopPorts 新增 |
| P0 | Waterfall 修改请求（prompt 覆盖、extras）后，实际提交的请求与修改一致 | 现有测试 loop_session_append.rs:1062 覆盖 prompt 覆盖，保留并扩展 |
| P0 | `loop.model_request` 监听方修改 messages / system_prompt / tools / options / model 后，实际发给模型的请求与修改一致；`request_id` 与只读背景不被改写；waterfall 出错时请求不提交 | 新增（§3.7） |
| P0 | 监听方换模型时：无效的模型被拒绝且请求不发出；回复事件报告的是实际提交的模型 | 新增（§3.7 换模型规则） |
| P0 | `loop.model_request` 监听方新增的工具声明不能绕过宿主工具策略 | 新增（§3.7 提交前二次过滤） |
| P0 | 模型流无终态 / 转换失败不误判成功 | 现有 "model stream ended without a result" 路径保留 |
| P0 | 失败/取消保留部分响应与已知/未知用量；不重复累计 | 新增（现状 partial 无处安放） |
| P0 | 工具：prepare 提前结算、独占/未知整批串行、凭据不可复用 | 已有（tool_batch 测试），随 ToolBatch 归位迁移 |
| P0 | 会话：完成块、usage 锚点（缓存拆分）、工具结果顺序 | 已有（session_messages 测试），行为不变 |
| P1 | 扩展修改仅在允许阶段生效；执行事实不可篡改 | TurnContext.outcome 只读化 + Prepared 草稿才可改 |
| P1 | 续推候选互相独立；硬预算与取消优先 | ContinuationState 候选化后补测 |
| P1 | LoopReport 由 RunState 投影生成，无第二账本 | 新增结算单测 |

## 7. 实施顺序建议（全部步骤只动本仓，契约仓零修改）

1. **第一步（纯内部，无外部影响）**：LoopContext/CurrentTurn → LoopContext/TurnContext/ToolBatch
   重构。外部行为零变化，现有测试矩阵（loop.rs / loop_multi_turn.rs / loop_tool_batch.rs 等）必须
   全绿。这一步消化掉大部分风险。
2. **第二步（交换契约）**：`core-runtime-services` 新增模型请求契约与 `LoopModelRequestWaterfall`，
   插件内新建 `loop_runtime/exchange.rs` 存放引擎自用的类型（均只依赖 core-contracts）；
   引擎停写 `payload.turn` 镜像字段（契约字段保留为空）；本仓测试改读 ToolBatch 投影。
3. **第三步（调用点收敛）**：invoke 文件换交换类型；CallContext 构造统一；LoopReport 改投影生成。
4. **第四步（可选增强）**：续推候选化（ContinuationState，走内部 LoopExtension hook，引擎裁决后
   仍以单值 `Continuation` 出外部 waterfall，外部 Output 类型不变）；部分响应/用量完整性补测。

每步完成后 `cargo check -p codeagent-plugin-agent-runtime`（局部编译验证，遵循 CLAUDE.md
"减少全量构建"），收尾时统一 `cargo check --workspace --all-targets --locked`。

## 8. 与 V2.2 的差异对照（供评审快速定位）

| V2.2 条目 | 本仓处置 | 一句话理由 |
|---|---|---|
| §7 全套交换头 | 采纳；请求侧放本仓契约层 core-runtime-services，结局侧放插件内部 | RunId 冒充 RequestId 是真实缺陷；请求侧要给 waterfall 监听方用 |
| §8 ContextAssembly 交换 | 复用 RequestContext | 契约已独立于 SDK，包一层是改名 |
| §9.1 LoopModelRequest | 采纳（字段裁剪：无 metadata/temperature 消费者） | 核心收益是"草稿可改、提交冻结" |
| §9.2 LoopModelOutcome | 采纳 | partial + dispatch 是现状真实缺口 |
| §9.3 流事件信封 | 不重造，Chunk + outcome 增强 | 平行协议双倍维护 |
| §10 工具交换契约 | 复用 tool-execution-contracts | 不透明凭据已类型安全 |
| §11 Session 交换 | 保留直接构造 + operation_id 待协商 | 幂等能力未确认前不定义接口 |
| §12.3 请求前 Hook | 采纳为本仓契约层的 `loop.model_request` waterfall，载荷为 Clone 快照 | Cordis 要求 Args 可 Clone，不能借用；V2.2 自己也给了这条降级路径 |
| §12.2 续推候选 | 采纳为方向，第四步实施；候选收集走内部 LoopExtension hook，外部 waterfall Output 不变 | 现有 Continuation 单值决策够用；本仓无 loop.continuation 监听器 |
| §13 四 Delegate | 内部 LoopPorts + 现有 BatchRuntime | 本仓不是四家 SDK 场景 |
| §15 目录建议 loop_contracts/ | 插件内部 loop_runtime/exchange.rs | 无跨 crate 消费方则不建契约 crate；出现时按 AGENTS.md 晋升进 CodeAgentContracts |
| 附录 RecoveryGuard | 未纳入 | 是否重试完全由续推扩展决定，限次只靠续推次数预算（原“同错误最多重试一次”的 StopState 记录已删除）；按 source+code 计数的新机制无对应消费者，按 CLAUDE.md 不为假设需求设计 |

## 9. 本设计的自审风险

- `LoopPayload` 改为按阶段构造快照后，**Waterfall 载荷的字段集合变了**，goal / session-management /
  compact 等监听器若读取 `LoopTurn` 字段的监听器不会在编译期暴露，因为契约类型保留；这是运行时行为变更，需要通过传入含工具调用的轮次验证。
- `LoopTurn` 停写后契约里留下死字段：功能无影响，但契约语义有"字段永远为空"的隐含约定，
  需在契约类型注释或本仓开发文档中写明（本仓侧可做，不改契约仓代码文件本身——若连注释都要改
  则该项回到待协商清单）。
- 契约仓死类型（delegates.rs 的三个 Delegate trait）继续存在：无调用方，不构成运行时风险，
  只是契约面噪音；留待未来清理。
- `ModelRequestState::Submitted` 引入后，续推决策处（ask_for_continuation）读取的是摘要而非完整
  请求，需确认所有现读点改读摘要或 outcome。
- `loop.model_request` 的载荷克隆成本与上下文长度成正比，每个监听方传递一次全量克隆；长会话下
  需要实测。换模型后引擎不重新装配上下文，请求与新模型是否适配由监听方负责（§3.7 换模型规则）。
- 交换类型留在插件内部意味着 `check_plugin_boundaries.py` 不约束它的演进（没有跨仓消费者，
  无需约束）；晋升进契约仓时应补 serde 与文档。
