# Agent协同 · 子代理设计：接口设计（内部 trait 与对外 API）

> 本文是 [Agent协同 · 子代理（Subagent）设计](../subagent.md) 的一部分，包含原设计文档的第 3.1.6.6 节的「1. interface 设计」与「2. 对外 API 接口设计」。各章内容原样保留，章节编号沿用拆分前的设计文档。

## 3.1.6.6 接口设计

### 1. interface 设计（内部 trait 契约）

#### 1.1 Subagent

| 属性 | 值 |
|---|---|
| 接口名 | Subagent（契约 crate `subagent/api.rs`） |
| 接口职责 | 子代理派发、终止、续命、恢复与查询——定义层/派发层/执行层(同步/后台/继承型)/结果与生命周期/恢复续命；三态是实现细节，不在端口上 |
| 调用方 | 派发/终止/续命：Tool Runtime 的 `invoke` → `Agent` 工具执行体；查询类：agent-loop 等经 trait 直接调用 |
| 被调用方 | `SubagentCoordinator`（插件 `src/subagent/mod.rs`） |
| 方法签名 | 8 个方法，全部 `fn .. -> BoxFuture<'a, T>`（对象安全，不用 `#[async_trait]`）：`dispatch(input, caller)`、`terminate(caller, agent_id)`、`resume_stopped(agent_id, message)`、`query_recovery_candidates(parent_session)`、`batch_recover(parent_session, agent_ids)`、`get_subagent_result(agent_id)`、`wait_subagents(agent_ids, timeout)`、`list_subagents(parent_session)` |
| 入参 | `DispatchInput { description, task_prompt, agent_type?, run_mode?, inherit_context, register_name?, isolation? }` + `CallerContext { session_id, agent_id, agent_type? }` |
| 出参 | `Result<DispatchResult, AgentCoordinationError>`（`Sync(SyncResult)` / `Background(BackgroundResult)` / `Inherited(InheritedResult)`，按实际形态） |
| 异常约定 | `AgentCoordinationError`：NestedDepthExceeded / ConcurrencyExceeded / MissingField / AgentTypeNotFound / AgentModeNotSubagent / CatalogueUnavailable / UnsupportedModelAlias / InheritForkNotInteractive / NestedAsyncSubagentNotAllowed / BackgroundUnavailable / NotOwner / AgentNotFound / SessionRecordMissing / SessionNotFound / Runtime / Task / Internal / Cancelled；上游 AgentError/SessionError/ForkError 按 §3.1.6.9 映射 |
| 备注 | 以 `ToolDefinition(name="Agent")` 注册到 Tool Runtime，执行体在插件内；`dispatch()` 内部：定义解析 → 门控（`DispatchGate`）→ 派生 agent_id(UUID) → `create_session`/`fork_session` → `run_agent`；同步再 `wait_submission` |

**派发类方法清单**（经 Tool Runtime 的 invoke 调用）：

| 方法 | 入参 | 出参 | 说明 |
|------|------|------|------|
| dispatch | DispatchInput + CallerContext | DispatchResult（Sync/Background/Inherited） | 唯一派发入口；三态由 `plan.form` 在内部选执行实现 |
| terminate | caller, agent_id | TerminateResult | `abort(子会话)` + `dispose(子会话)`；排队输入一并结算；会话保留可恢复 |
| resume_stopped | agent_id, message | ResumeResult | open_session → run_agent（复用首次派发的 AgentOptions 快照） |
| batch_recover | parent_session, agent_ids | RecoveryPipelineResult | 逐个续跑；不受理的进 `rejected_agent_ids` |
| query_recovery_candidates | parent_session | Vec\<RecoveryCandidate\> | 进程内派发台账里的失败/被终止记录 |

**查询类方法清单**（不经 Tool Runtime，经 trait 直接调用）：

| 方法 | 入参 | 出参 | 说明 |
|------|------|------|------|
| get_subagent_result | agent_id | SubagentResult | 台账 + Runtime 报告 + 子会话转录；摘要按 `RESULT_MAX_CHARS` 截断 |
| wait_subagents | agent_ids, timeout? | Vec\<SubagentResult\> | 批量等待多个子代理终态，超时返回当前态 |
| list_subagents | parent_session | Vec\<SubagentTask\> | 按父会话查询派发台账 |

#### 1.2 SubagentDefinition（内部 trait）

| 属性 | 值 |
|---|---|
| 接口名 | SubagentDefinition |
| 接口职责 | 定义层——从 `SubagentCatalogService` 按 `agent_type` 取定义，校验 mode 并把定义映射成 `ResolvedDefinition`（发现/解析/同名裁决由 subagent-management 负责） |
| 调用方 | `DispatchLayer`（派发前取定义） |
| 被调用方 | `DefinitionLayer`（服务 `codeagent.subagent.catalog`） |
| 方法签名 | `fn resolve_definition<'a>(&'a self, agent_type: Option<&'a str>, caller: &'a CallerContext) -> BoxFuture<'a, Result<ResolvedDefinition, AgentCoordinationError>>` |
| 入参 | `agent_type: Option<&str>`（`None` 走内置 `general-purpose`）；`caller` 目前不参与解析，保留为调用方一路带下去的形状 |
| 出参 | `Result<ResolvedDefinition, AgentCoordinationError>`（定义名/系统提示/工具策略/模型/权限模式/后台标志/最大轮次） |
| 异常约定 | AgentTypeNotFound / AgentModeNotSubagent / CatalogueUnavailable / UnsupportedModelAlias |
| 备注 | mode 只接受 subagent/all；`Primary` 拒绝且不回退通用代理；每次派发都按当前目录重新解析，不缓存 |

#### 1.3 SubagentDispatch（内部 trait）

| 属性 | 值 |
|---|---|
| 接口名 | SubagentDispatch |
| 接口职责 | 派发层——形态判定、深度计算与门控的唯一入口，产出执行计划与已占用的门控槽位 |
| 调用方 | `SubagentCoordinator::dispatch` |
| 被调用方 | `DispatchLayer`（`subagent/dispatch.rs`） |
| 方法签名 | `fn route_and_gate<'a>(&'a self, resolved: ResolvedDefinition, input: &'a DispatchInput, caller: &'a CallerContext) -> BoxFuture<'a, Result<PlannedDispatch, AgentCoordinationError>>` |
| 入参 | 已解析定义、派发输入、调用方上下文；本方法不回查定义目录 |
| 出参 | `PlannedDispatch { plan: DispatchPlan, slot: GateSlot }`（槽位在 `execute` 返回后立即归还） |
| 异常约定 | NestedAsyncSubagentNotAllowed（嵌套层请求后台或继承）/ BackgroundUnavailable（继承型要后台而宿主给不出）/ NestedDepthExceeded / ConcurrencyExceeded / MissingField |
| 备注 | 任何失败都不产生计划、不占用槽位、不创建会话；「并行工具」由 Tool Runtime 的 `execution_mode` 决定，不在此层限制 |

#### 1.4 SubagentExecution（内部 trait，三个实现）

| 属性 | 值 |
|---|---|
| 接口名 | SubagentExecution |
| 接口职责 | 执行层——把一份 `DispatchPlan` 落实成一次运行（先建子会话，再委托 `run_agent`） |
| 调用方 | `SubagentCoordinator::execution(form)` |
| 被调用方 | 三个实现各自注入：`execute_sync::SyncExecution` / `execute_background::BackgroundExecution` / `execute_inherited::InheritedExecution` |
| 方法签名 | `fn execute<'a>(&'a self, plan: DispatchPlan) -> BoxFuture<'a, Result<DispatchResult, AgentCoordinationError>>` |
| 入参 | plan: DispatchPlan（含父会话 ID、父 agent ID、子代理 ID、深度、形态、模型、工具策略、权限模式、隔离方式、`max_turns`） |
| 出参 | `Result<DispatchResult, AgentCoordinationError>` |
| 异常约定 | 上游失败按 `crate::error` 映射；执行侧取消 → `Cancelled`，失败 → `Runtime`；继承型缺后台能力 → `BackgroundUnavailable`，分叉持久化失败 → `Internal` |
| 备注 | 普通子代理 `create_session(session_id=agent_id)`，继承型 `fork_session`；后台/继承型 `TaskRuntimePort::register`，同步不登记；**继承型本轮不建临时 worktree**，`workspace_path`/`workspace_branch` 恒为 `None`（隔离未落地） |

#### 1.5 SubagentResults（内部 trait）

| 属性 | 值 |
|---|---|
| 接口名 | SubagentResults |
| 接口职责 | 结果与生命周期层——台账的唯一写入口，也是查询、列表与批量等待的来源 |
| 调用方 | 协调器（成功/失败结算）与三个执行实现（登记终态、记录任务编号） |
| 被调用方 | `ResultLayer`（`subagent/result.rs`） |
| 方法签名 | `register(plan) -> SubagentTask`、`notify_terminal(agent_id, status, summary)`、`get_result(agent_id) -> SubagentResult`、`wait_many(agent_ids, timeout)`、`list(parent_session)`、`record(agent_id) -> DispatchRecord`、`classify_failure(agent_id, error_type)`、`attach_task(agent_id, task_id)`，全部返回 `BoxFuture<Result<_, AgentCoordinationError>>` |
| 异常约定 | 没有记录 → AgentNotFound；`notify_terminal` 的 `status` 不是终态（`Completed`/`Failed`/`Terminated`）→ Internal |
| 备注 | 首个终态生效、重复通知 no-op；摘要在 `notify_terminal` 内按 `RESULT_MAX_CHARS` 截断；去重/预算规则仍随 Task 落地（§3.1.6.12） |

#### 1.6 SubagentRecovery（内部 trait）

| 属性 | 值 |
|---|---|
| 接口名 | SubagentRecovery |
| 接口职责 | 续命与恢复——续跑已停止的子代理、算恢复候选、批量恢复 |
| 调用方 | `SubagentCoordinator` |
| 被调用方 | `RecoveryLayer`（`subagent/recovery.rs`） |
| 方法签名 | `resume_stopped(agent_id, message) -> ResumeResult`、`candidates(parent_session) -> Vec<RecoveryCandidate>`、`batch_recover(parent_session, agent_ids) -> RecoveryPipelineResult`，全部返回 `BoxFuture<Result<_, AgentCoordinationError>>` |
| 入参 | `agent_id`/`message`/`parent_session`/`agent_ids`（标识一律 `core_contracts::AgentId`/`SessionId`） |
| 出参 | `ResumeResult`（终态与新的 submission 标识）、`Vec<RecoveryCandidate>`、`RecoveryPipelineResult` |
| 异常约定 | `SessionRecordMissing`（台账没有记录，含进程重启）+ `Internal`（记录不是已停止状态，例如并发续命已占位）——**不存在** `AlreadyAbandoned`/`Expired`；`AgentError::NotFound/Disposed` 按"拒绝恢复"映射 |
| 备注 | 路由：运行中>已停止>有记录；实现为 `open_session(子会话)` + `run_agent`（同步分支加 `wait_submission`），不复用任何后台恢复接口；候选只来自进程内台账，续命自己写入的分类不构成候选 |

### 2. 对外 API 接口设计（SDK HTTP API，2 个恢复接口）

> **实现状态：⛔ 未落地（实现设计 N1）。** 两个路由与 handler 都不在本轮交付范围内；域侧能力
> （`query_recovery_candidates` / `batch_recover`）已经在契约端口里可用，因此 REST 落地时只需加适配层。
> 本节保留设计原文，字段名与信封按 `core-openapi` 的 `session.subagent_recovery_list` /
> `session.resumeSubagent` 与 `core-wire` 的 `RecoveryCandidate` / `RecoveryPipelineResult` 为准；
> 文档不再自造 `candidateIds`、`results`、`taskId`、`failureReason` 等字段。运行期路径前缀为 `/api/v2`（由宿主统一挂载）。

#### 2.1 子代理恢复候选查询

| 属性 | 值 |
|---|---|
| API名称 | 子代理恢复候选查询 |
| Method | GET |
| URL | /api/v2/session/{sessionID}/subagent-recovery/candidates |
| 入参 | ?directory=&workspace=（全部可选） |
| 出参 | `RecoveryCandidate[]`（**裸数组**，不是 `{ candidates: [...] }`） |
| 鉴权方式 | 统一鉴权（宿主/server 承担，scope `sessions:read`） |
| 调用方 | SDK 客户端 / TUI |
| 备注 | 候选来自进程内派发台账（不是转录扫描），因此**实例已驱逐仍在台账里时可以调用**；进程重启后台账消失，返回空列表 |

**入参定义**：

| 字段 | 类型 | 必填 | 取值范围 | 含义 |
|------|------|:---:|---------|------|
| sessionID | string（path） | 是 | 会话 ID（UUID） | 查询哪个父会话的恢复候选 |
| directory | string（query） | 否 | 工作目录路径 | 省略则查当前工作目录 |
| workspace | string（query） | 否 | 工作区标识 | 省略则查当前工作区 |

**出参定义**（元素 `RecoveryCandidate`；域类型字段见 §3.1.6.4 §2.3，REST 落地时映射为 camelCase）：

| 字段 | 类型 | 必填 | 取值范围 | 含义 |
|------|------|:---:|---------|------|
| agentId | string | 是 | 子代理 ID（= 子会话 ID） | 子代理标识 |
| errorType | string | 是 | `rate_limit` / `api_error` / `no_response_requested` | 失败类型，用于推荐等级判定 |
| status | string | 是 | `recommended_retry` / `manual_retry` | 推荐重试 / 手动重试（对应旧文档的推荐/手动恢复） |
| summary | string | 是 | 自由文本 | 失败摘要 |

#### 2.2 子代理恢复执行

| 属性 | 值 |
|---|---|
| API名称 | 子代理恢复执行 |
| Method | POST |
| URL | /api/v2/session/{sessionID}/subagent-recovery |
| 入参 | `{ "agentIds": string[] }`（非空数组，元素非空字符串） |
| 出参 | `RecoveryPipelineResult { attempts, rejectedAgentIds }`（领域类型，无 `statusPayload`） |
| 鉴权方式 | 统一鉴权（宿主/server 承担，scope `sessions:write`） |
| 调用方 | SDK 客户端 / TUI |
| 备注 | 逐个对子会话调用 `run_agent` 续跑；单个失败不影响其余；需运行时上下文 |

**入参定义**：

| 字段 | 类型 | 必填 | 取值范围 | 含义 |
|------|------|:---:|---------|------|
| sessionID | string（path） | 是 | 会话 ID（UUID） | 恢复哪个父会话下的子代理 |
| directory | string（query） | 否 | 工作目录路径 | 与候选查询一致 |
| workspace | string（query） | 否 | 工作区标识 | 与候选查询一致 |
| agentIds | string[]（body） | 是 | 非空、元素非空 | 要恢复的子代理 ID 列表 |

**出参定义**：

| 字段 | 类型 | 必填 | 含义 |
|------|------|:---:|------|
| attempts | `RecoveryAttempt[]` | 是 | 每个 agentId 一条：`{ agentId, success, error? }` |
| rejectedAgentIds | string[] | 是 | 未受理的 ID（不在候选中、会话已失效等），**不返回 404** |

**错误码定义**（沿用 `plugin-http` 统一错误信封）：

| HTTP 状态码 | 错误码 | 含义 | 触发条件 |
|:---:|------|------|---------|
| 400 | INVALID_INPUT | 入参非法 | agentIds 为空或元素为空串 |
| 404 | SESSION_NOT_FOUND | 父会话不存在 | sessionID 不存在或已销毁 |
| 500 | RECOVERY_PIPELINE_ERROR | 恢复管线失败 | 恢复过程出现不可归因的内部错误（Rust panic/IO 等） |

**实现归属与前置条件**：

1. 路由与 handler 属 http-server/SDK 交付单元（**本轮未落地**）；域能力（`query_recovery_candidates`/
   `batch_recover`）与领域类型已在本仓契约 crate 与插件里可用。
2. 候选来源：进程内派发台账（`RecoveryLayer::candidates`），**不**扫父会话转录、**不**查任务运行归档。
3. **errorType 映射（C8）**：`ErrorCategory::RateLimited → rate_limit`；其余模型侧错误
   （`Timeout/Unavailable/Validation/...`）→ `api_error`；**未发生模型请求**（`CancelledBeforeStart`、
   LoopStart 失败）→ `no_response_requested`。原稿的 `apiError` 布尔字段已删除，需要时由
   `errorType != no_response_requested` 推导。
4. **status 分类**：同一 agentId 之后已有成功终态 → `manual_retry`；否则 `recommended_retry`。
   续命自己写入的分类（`closing`/`run_failed`/`start_failed`/`faulted`/`cancelled`）不构成候选。
5. 恢复执行：`batch_recover` 对每个被受理的标识走续命链路（`open_session` + `run_agent`），
   不重新登记任务、不复用编号。
6. 已废弃的旧字段：`candidateIds`、`taskId`、`results[].failureReason`、`summary`（恢复结果侧）、
   `apiError`（布尔）、`statusPayload`（套在结果外面的一层包装）。


