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
| 被调用方 | `SubagentCoordinator`（插件 `src/subagent/coordinator.rs`） |
| 方法签名 | 8 个方法，全部 `fn .. -> BoxFuture<'a, T>`（对象安全，不用 `#[async_trait]`）：`dispatch(input, caller)`、`terminate(caller, agent_id)`、`resume_stopped(parent_session, agent_id, message)`、`query_recovery_candidates(parent_session)`、`batch_recover(parent_session, agent_ids)`、`get_subagent_result(parent_session, agent_id)`、`wait_subagents(parent_session, agent_ids, timeout)`、`list_subagents(parent_session)` |
| 入参 | `DispatchInput { description, task_prompt, agent_type?, run_mode?, silent?, extra?, isolation? }` + `CallerContext { session_id, agent_id, agent_type? }`；`run_mode` 三态：`Sync` / `Background` / `Fork`；`silent: Option<bool>` 只对异步形态有效（`None` 按 `false`；显式 `Sync` 或落成同步的请求按 `silent_requires_async` 拒绝），`extra: Option<AgentExtras>` 原样透传给 `agent_runtime` 的 `AgentOptions::extras`（`None` 按空映射） |
| 出参 | `Result<DispatchResult, AgentCoordinationError>`（`Sync(SyncResult)` / `Background(BackgroundResult)` / `Inherited(InheritedResult)`，按实际形态；静默派发落在同一组变体里，`task_id`/`output_path` 为 `None`） |
| 异常约定 | `AgentCoordinationError`：NestedDepthExceeded / ConcurrencyExceeded / MissingField / AgentTypeNotFound / AgentModeNotSubagent / CatalogueUnavailable / UnsupportedModelAlias / InheritForkNotInteractive / NestedAsyncSubagentNotAllowed / BackgroundUnavailable / NotOwner / AgentNotFound / SessionRecordMissing / SessionNotFound / Runtime / Task / Internal / Cancelled；上游 AgentError/SessionError/ForkError 按 §3.1.6.9 映射 |
| 备注 | 以 `ToolDefinition(name="Agent")` 注册到 Tool Runtime，执行体在插件内；`dispatch()` 内部：定义解析 → 门控（`DispatchGate`）→ 派生 agent_id(UUID) → `create_session`/`fork_session` → `run_agent`；同步再 `wait_submission` |

**派发类方法清单**（经 Tool Runtime 的 invoke 调用）：

| 方法 | 入参 | 出参 | 说明 |
|------|------|------|------|
| dispatch | DispatchInput + CallerContext | DispatchResult（Sync/Background/Inherited） | 唯一派发入口；三态由 `plan.form` 在内部选执行实现 |
| terminate | caller, agent_id | TerminateResult | `abort(子会话)` + `dispose(子会话)`；排队输入一并结算；会话保留可恢复 |
| resume_stopped | parent_session, agent_id, message | ResumeResult | open_session → run_agent（复用首次派发的 AgentOptions 快照）；`parent_session` 决定台账文件在哪个会话目录 |
| batch_recover | parent_session, agent_ids | RecoveryPipelineResult | 逐个续跑；不受理的进 `rejected_agent_ids` |
| query_recovery_candidates | parent_session | Vec\<RecoveryCandidate\> | 该父会话 `subagents/` 下的派发台账里的失败/被终止记录 |

**查询类方法清单**（不经 Tool Runtime，经 trait 直接调用）：

| 方法 | 入参 | 出参 | 说明 |
|------|------|------|------|
| get_subagent_result | parent_session, agent_id | SubagentResult | 台账 + Runtime 报告 + 子会话转录；摘要按 `RESULT_MAX_CHARS` 截断 |
| wait_subagents | parent_session, agent_ids, timeout? | Vec\<SubagentResult\> | 批量等待多个子代理终态，超时返回当前态 |
| list_subagents | parent_session | Vec\<SubagentTask\> | 按父会话查询派发台账 |

> 台账文件落在父会话自己的会话目录里（`{session_data_dir(parent_session)}/subagents/agent-<id>.ledger.json`），所以只拿 agent id 的入口都带 `parent_session`：同一子代理标识在不同父会话下是两份互不相干的记录。

#### 1.2 SubagentDefinition（内部 trait）

| 属性 | 值 |
|---|---|
| 接口名 | SubagentDefinition |
| 接口职责 | 定义层——从 `SubagentCatalogService` 按 `agent_type` 取定义，校验 mode 并把定义映射成 `ResolvedDefinition`（发现/解析/同名裁决由 subagent-management 负责） |
| 调用方 | `DispatchLayer`（派发前取定义） |
| 被调用方 | `DefinitionLayer`（服务 `codeagent.subagent.catalog`） |
| 方法签名 | `fn resolve_definition<'a>(&'a self, agent_type: Option<&'a str>, caller: &'a CallerContext) -> BoxFuture<'a, Result<ResolvedDefinition, AgentCoordinationError>>` |
| 入参 | `agent_type: Option<&str>`（`None` 走内置 `general-purpose`）；`caller` 目前不参与解析，保留为调用方一路带下去的形状 |
| 出参 | `Result<ResolvedDefinition, AgentCoordinationError>`（定义名/系统提示词/配置快照 `presenter`/隔离/后台标志） |
| 异常约定 | AgentTypeNotFound / AgentModeNotSubagent / CatalogueUnavailable / UnsupportedModelAlias |
| 备注 | mode 只接受 subagent/all；`Primary` 拒绝且不回退通用代理；每次派发都按当前目录重新解析，不缓存 |

#### 1.3 SubagentDispatch（内部 trait）

| 属性 | 值 |
|---|---|
| 接口名 | SubagentDispatch |
| 接口职责 | 派发层——形态判定、深度计算与门控的唯一入口，产出执行计划与已占用的门控槽位 |
| 调用方 | `SubagentCoordinator::dispatch` |
| 被调用方 | `DispatchLayer`（`subagent/dispatch/mod.rs`） |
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
| 被调用方 | 各形态实现各自注入：`execute_sync::SyncExecution` / `execute_background::BackgroundExecution` / `execute_fork::ForkExecution`（同一个 `ForkExecution` 按计划里的静默开关决定是否落盘与登记任务） |
| 方法签名 | `fn execute<'a>(&'a self, plan: DispatchPlan) -> BoxFuture<'a, Result<DispatchResult, AgentCoordinationError>>` |
| 入参 | plan: DispatchPlan（含父会话 ID、父 agent ID、子代理 ID、深度、形态、配置快照 `presenter`、隔离方式） |
| 出参 | `Result<DispatchResult, AgentCoordinationError>` |
| 异常约定 | 上游失败按 `crate::error` 映射；执行侧取消 → `Cancelled`，失败 → `Runtime`；继承型缺后台能力 → `BackgroundUnavailable`，分叉持久化失败 → `Internal` |
| 备注 | 普通子代理 `create_session(session_id=agent_id)`，继承型 `fork_session`；后台/继承型 `TaskRuntimePort::register`，同步不登记，静默派发（仅异步形态）不登记任务、不写元数据与派发台账、不发通知；同步请求静默按 `silent_requires_async` 拒绝；三种形态都按 `plan.isolation` 决定是否建立隔离副本：能力检查先于建会话/分叉，子会话建好后建立，运行收场后收尾。继承型结果里的 `workspace_path`/`workspace_branch` 只在请求隔离时有值，且同时有值或同时为 `None` |

#### 1.5 SubagentResults（内部 trait）

| 属性 | 值 |
|---|---|
| 接口名 | SubagentResults |
| 接口职责 | 结果与生命周期层——台账的唯一写入口，也是查询、列表与批量等待的来源 |
| 调用方 | 协调器（成功/失败结算）与三个执行实现（登记终态、记录任务编号） |
| 被调用方 | `ResultLayer`（`subagent/result/mod.rs`） |
| 方法签名 | `register(plan) -> SubagentTask`、`notify_terminal(agent_id, status, summary)`、`get_result(parent_session, agent_id) -> SubagentResult`、`wait_many(parent_session, agent_ids, timeout)`、`list(parent_session)`、`record(parent_session, agent_id) -> DispatchRecord`、`is_owned_by_another_session(parent_session, agent_id) -> bool`、`classify_failure(agent_id, error_type)`、`attach_task(agent_id, task_id)`、`claim_termination(parent_session, agent_id)`、`release_termination(parent_session, agent_id)`、`settle_background(_classified)(parent_session, agent_id, status, summary[, error_type])`，全部返回 `BoxFuture<Result<_, AgentCoordinationError>>` |
| 异常约定 | 没有记录 → AgentNotFound；`notify_terminal` 的 `status` 不是终态（`Completed`/`Failed`/`Terminated`）→ Internal |
| 备注 | 首个终态生效；摘要在 `notify_terminal` 内按 `RESULT_MAX_CHARS` 截断；去重/预算规则仍随 Task 落地（§3.1.6.12）。**哪些方法读盘**：`get_result`/`wait_many`/`record`/`claim_termination`/`release_termination`/`settle_background` 在内存未命中时回读 `{session_data_dir(parent_session)}/subagents/agent-<id>.ledger.json`；`notify_terminal`/`classify_failure`/`attach_task`/`attach_submission` 只接受本进程内存里的活记录（调用方是这次运行的收场方），记录已离开内存时按 AgentNotFound 报出、不跨重启。**父会话是查询范围**：内存命中同样按 `(parent_session, agent_id)` 过滤，挂在别的父会话下的记录按“没有这条记录”报出；`is_owned_by_another_session` 是唯一例外，只回答布尔归属（终止链路据此回答 `NotOwner`），不返回记录内容 |

#### 1.6 SubagentRecovery（内部 trait）

| 属性 | 值 |
|---|---|
| 接口名 | SubagentRecovery |
| 接口职责 | 续命与恢复——续跑已停止的子代理、算恢复候选、批量恢复 |
| 调用方 | `SubagentCoordinator` |
| 被调用方 | `RecoveryLayer`（`subagent/recovery/mod.rs`） |
| 方法签名 | `resume_stopped(parent_session, agent_id, message) -> ResumeResult`、`candidates(parent_session) -> Vec<RecoveryCandidate>`、`batch_recover(parent_session, agent_ids) -> RecoveryPipelineResult`，全部返回 `BoxFuture<Result<_, AgentCoordinationError>>` |
| 入参 | `agent_id`/`message`/`parent_session`/`agent_ids`（标识一律 `core_contracts::AgentId`/`SessionId`） |
| 出参 | `ResumeResult`（终态与新的 submission 标识）、`Vec<RecoveryCandidate>`、`RecoveryPipelineResult` |
| 异常约定 | `SessionRecordMissing`（台账没有记录，含进程重启）+ `Internal`（记录不是已停止状态，例如并发续命已占位）——**不存在** `AlreadyAbandoned`/`Expired`；`AgentError::NotFound/Disposed` 按"拒绝恢复"映射 |
| 备注 | 路由：运行中>已停止>有记录；实现为 `open_session(子会话)` + `run_agent`（同步分支加 `wait_submission`），不复用任何后台恢复接口；候选只来自进程内台账，续命自己写入的分类不构成候选 |

#### 1.7 SubagentMetadataStore（内部 trait，落盘端口）

| 属性 | 值 |
|---|---|
| 接口名 | `SubagentMetadataStore`（契约 crate `subagent/api.rs`） |
| 接口职责 | 元数据存储层——把一次派发的元数据写到父会话的 `subagents/agent-<id>.meta.json`，按标识读回，并在收场时补终态 |
| 调用方 | 写元数据的执行实现（`SyncExecution` / `BackgroundExecution` / `ForkExecution::tracked`）：**建出子会话之后、`run_agent` 受理之前**各写一次身份元数据（静默 fork 不写）；结果层（`ResultLayer`）在首次写入台账终态时读回并补 `status`/`endTime`；`session.children` 端点只读 |
| 被调用方 | `MetadataStoreLayer`（`subagent/result/metadata.rs`），上游是 `FileSystemService` 与 `SessionService`（`SessionApi::get_session_data_dir`） |
| 方法签名 | `write_metadata(location, metadata) -> Result<(), AgentCoordinationError>`、`read_metadata(location) -> Result<Option<SubagentMetadata>, AgentCoordinationError>`，两者都返回 `BoxFuture`（对象安全） |
| 入参 | `SubagentMetadataLocation { parent_session_id, agent_id }` + `SubagentMetadata { agent_type?, worktree_path?, nested_agent_depth?, description?, parent_session_id?, status?, start_time?, end_time? }` |
| 出参 | 写入 `Result<(), _>`；读取 `Result<Option<SubagentMetadata>, _>`（没有记录是 `Ok(None)`，不是错误） |
| 异常约定 | 目录取不到、目录建不出来、写入未确认、读取失败或正文解析失败一律 `AgentCoordinationError::Meta`（`detail` 只保留稳定错误码，不带本机路径）；标识不是单段路径名时同样 `Meta`（**发布构建同样拒绝**，见下） |
| 备注 | 写入是**整体替换**：派发时写身份与 `startTime`，收场时读回后补 `status`/`endTime`；目录 `{session_data_dir(父会话)}/subagents` 不存在时先 `create_dir_all`；读取路径不建目录、不创建空文件。两次写入失败都只记 WARN，不改写派发结果或台账终态（元数据是旁路事实，见 §3.1.6.12） |

**只读消费方与独立服务槽**：元数据存储在 `apply` 里同时以 `SubagentMetadataService`
（`codeagent.agent.subagent-metadata`）发布，`session-controller` 的 `session.children` 端点只经它读，
不依赖整个 `AgentCoordinationService`。该插件挂载晚于 `session-controller`，所以端点把服务声明为
可选依赖、在每次请求时从上下文解析，不缓存早先的缺席结果。端点按 `SessionApi::list_children`
枚举下级会话，用元数据判定子代理并取 `parentID`；没有元数据或元数据损坏的会话被跳过。响应保持
契约的 `SessionArray`，只填 `Session` 已声明的字段（`id`/`parentID`/`firstPrompt`/`messageCount`/
`time.created`/`time.updated` 等），元数据里的 `agentType`/`description`/终态/起止时间不进入响应。

**会话数据目录来自 `SessionApi::get_session_data_dir`**：父会话的数据目录由会话服务回答
（`{data-dir}/projects/{sanitize(工作目录)}/{session_id}/`），`MetadataStoreLayer` 直接持有
`Arc<SessionService>` 并在它给出的目录上拼出 `subagents/`。接口只做路径运算：建出 `subagents/` 与
写入文件都由存储层负责，读取路径不建目录；`cd` 迁移转录后数据目录跟着搬到新项目目录，worktree 的
临时切换不改变它。

会话服务失败（会话未登记、工作区只有 id 等）压成 [`AgentCoordinationError::Meta`]：`detail` 只保留
变体名，不转发可能带本机路径的上游原文。此前顶替它的 `SessionDataDirectory` 端口、
`MockSessionDataDirectory` 与插件配置里的 `session_data_root` 已随真实接口落地删除；存储层与三种执行
形态的调用点保持不变。

### 2. 对外 API 接口设计（SDK HTTP API，2 个恢复接口）

> **实现状态：✅ 已落地（收口轮）。** 两条恢复路由都由 `agent-coordination` 插件在 `apply` 阶段注册
> （`src/http/recovery.rs`，路径常量 `RECOVERY_CANDIDATES_PATH` / `RECOVERY_RESUME_PATH`），与 5 条团队路由
> 同属一个插件（共 7 条，路由表见 `src/http/mod.rs`）。语义是**子代理语义**：候选来自持久化派发台账
> （`{session_data_dir(父会话)}/subagents/agent-<id>.ledger.json`，`Subagent::query_recovery_candidates`），恢复是
> `Subagent::batch_recover`——对每个被受理的标识**逐个续跑**（`open_session` + `run_agent`），不是"从任务归档
> 重建可读记录"。重启后上一进程遗留的 `Pending`/`Running` 投影为 `Terminated` + `process_crashed`，会出现在候选里。字段按 `core-wire`
> 的 `RecoveryCandidate` / `RecoveryPipelineResult`；失败一律 `ApiError` 信封
> （`{"error":{"code","error_code","message","details"}}`，见下方"错误码定义"）。
> 运行期路径前缀为 `/api/v2`（由宿主统一挂载）。文档不再自造 `candidateIds`、`results`、`taskId`、
> `failureReason` 等字段。

#### 2.1 子代理恢复候选查询

| 属性 | 值 |
|---|---|
| API名称 | 子代理恢复候选查询 |
| Method | GET |
| URL | /api/v2/session/{sessionID}/subagent-recovery/candidates |
| 入参 | 路径 `sessionID`；查询 `directory`/`workspace`（契约声明的可选参数，本实现不消费） |
| 出参 | `RecoveryCandidate[]`（**裸数组**，不是 `{ candidates: [...] }`） |
| 鉴权方式 | 统一鉴权（宿主/server 承担，scope `sessions:read`）；缺宿主身份返回 401。`Device` 身份返回 403 `forbidden`（`error.error_code = session.subagent_recovery.permission_denied`）：本路由只拿到路径里的父会话标识，插件无法证明它属于设备所属用户（`src/http/mod.rs::scoped_principal`），不能替它收窄作用域 |
| 调用方 | SDK 客户端 / TUI |
| 备注 | 候选来自持久化派发台账（不是转录扫描），**重启后仍能列出**；每个父会话最多保留 20 条终态记录，被淘汰的不会出现。handler 只按路径里的 `sessionID` 定位父会话，`directory`/`workspace` 不参与求值 |

**入参定义**：

| 字段 | 类型 | 必填 | 取值范围 | 含义 |
|------|------|:---:|---------|------|
| sessionID | string（path） | 是 | 会话 ID（UUID） | 查询哪个父会话的恢复候选 |
| directory | string（query） | 否 | 工作目录路径 | 契约声明的可选参数；本实现不消费它，作用域只由路径里的 `sessionID` 决定 |
| workspace | string（query） | 否 | 工作区标识 | 同上 |

**出参定义**（元素 `RecoveryCandidate`；域类型字段见 §3.1.6.4 §2.3，REST 已映射为 camelCase）：

| 字段 | 类型 | 必填 | 取值范围 | 含义 |
|------|------|:---:|---------|------|
| agentId | string | 是 | 子代理 ID（= 子会话 ID） | 子代理标识 |
| errorType | string | 是 | `rate_limit` / `api_error` / `no_response_requested` / `process_crashed` | 失败类型；`process_crashed` 表示宿主进程在运行中退出 |
| status | string | 是 | `recommended_retry` / `manual_retry` | 当前实现统一返回 `recommended_retry`：恢复永远由调用方选择，不再比较后续成功终态 |
| summary | string | 是 | 自由文本 | 失败摘要 |

#### 2.2 子代理恢复执行

| 属性 | 值 |
|---|---|
| API名称 | 子代理恢复执行 |
| Method | POST |
| URL | /api/v2/session/{sessionID}/subagent-recovery |
| 入参 | `{ "agentIds": string[] }`（非空数组，元素非空字符串）；查询 `directory`/`workspace`（契约声明的可选参数，本实现不消费） |
| 出参 | `RecoveryPipelineResult { attempts, rejectedAgentIds }`（无 `statusPayload`：契约类型里已经没有该字段） |
| 鉴权方式 | 统一鉴权（宿主/server 承担，scope `sessions:write`）；缺宿主身份返回 401。`Device` 身份返回 403 `forbidden`（`error.error_code = session.subagent_recovery.permission_denied`）：路径里的父会话无法被插件证明属于设备所属用户（`src/http/mod.rs::scoped_principal`） |
| 调用方 | SDK 客户端 / TUI |
| 备注 | 逐个对子会话调用 `run_agent` 续跑；单个失败不影响其余；需运行时上下文 |

**入参定义**：

| 字段 | 类型 | 必填 | 取值范围 | 含义 |
|------|------|:---:|---------|------|
| sessionID | string（path） | 是 | 会话 ID（UUID） | 恢复哪个父会话下的子代理 |
| directory | string（query） | 否 | 工作目录路径 | 与候选查询一致：契约声明、本实现不消费 |
| workspace | string（query） | 否 | 工作区标识 | 与候选查询一致 |
| agentIds | string[]（body） | 是 | 非空、元素非空 | 要恢复的子代理 ID 列表 |

**出参定义**：

| 字段 | 类型 | 必填 | 含义 |
|------|------|:---:|------|
| attempts | `RecoveryAttempt[]` | 是 | 每个 agentId 一条：`{ agentId, success, outputFile?, error? }`；续跑不产出新的输出文件位置，`outputFile` 恒缺省 |
| rejectedAgentIds | string[] | 是 | 未受理的 ID（不在候选中、不属于这个父会话等），**不返回 404** |

**错误码定义**（统一 `ApiError` 信封：`{"error":{"code","error_code","message","details"}}`；`code` 是 SDK 错误类别，`error_code` 是稳定原因，`details.cause` 带协调层的领域错误码）：

| HTTP 状态码 | `error.code` | `error.error_code` | 触发条件 |
|:---:|---|---|---|
| 400 | `invalid_request` | `session.subagent_recovery.invalid_request` | `agentIds` 为空或元素为空串；请求体不是合法 JSON |
| 401 | `unauthorized` | `session.subagent_recovery.unauthorized` | 宿主访问中间件没有注入 `RequestPrincipal` |
| 403 | `forbidden` | `session.subagent_recovery.permission_denied` | `RequestPrincipal::Device`：两条恢复路由的父会话无法被插件证明属于该设备用户，读取派发台账之前拒绝 |
| 404 | `not_found` | `session.subagent_recovery.not_found` | 父会话或子代理不存在（如父会话未登记） |
| 413 | `invalid_request` | `session.subagent_recovery.invalid_request` | 请求体超过 64 KiB |
| 503 | `service_unavailable` | `session.subagent_recovery.unavailable` | 代次已退役，或宿主暂时提供不了后台/目录能力 |
| 500 | `server_error` | `session.subagent_recovery.server_error` | 其余内部失败（台账、运行时、任务等） |

> `details.cause` 继续携带 `SubagentError::code()` 的稳定值（例如 `session_not_found`、`meta`），用于排障；客户端按 `error.code`/`error.error_code` 分流。早期文档里的五档 `code` 与 `core_wire::ErrorResponse` 顶层字段已不再使用。

**实现归属与前置条件**：

1. 路由与 handler 在 `agent-coordination` 插件内（`src/http/recovery.rs` + `src/http/mod.rs` 的注册表），
   按代次挂到 `HttpServerService` 上：代次退役后返回 503 `service_unavailable`；`bootstrap/task_http.rs` 只保留
   task 列表/查询/取消三条，不再注册恢复路由（避免同 path 双重注册）。
2. 候选来源：持久化派发台账（`RecoveryLayer::candidates` 列举父会话的 `subagents/` 目录，内存未命中时回读），**不**扫父会话
   转录、**不**查任务运行归档；上一进程遗留的 `Pending`/`Running` 投影为 `Terminated` + `process_crashed`。
3. **errorType 映射（C8）**：设计目标是 `ErrorCategory::RateLimited → rate_limit`、其余模型侧错误 → `api_error`、
   未发生模型请求 → `no_response_requested`；但当前上游 `LoopError`/`AgentError` 没有结构化类别，且模型层把限流
   折叠成 `Transient`，因此 **C8 尚未落地**，上游失败通常不会进入候选（见 `14-status-and-todo.md`）。
   `apiError` 布尔由失败类型推导：只有 `no_response_requested` 不算 API 错误；`process_crashed` 视为 API 错误。
4. **status 分类**：统一 `recommended_retry`。续命自己写入的分类
   （`closing`/`run_failed`/`start_failed`/`faulted`/`cancelled`）不构成候选。
5. 恢复执行：`batch_recover` 对每个被受理的标识走续命链路（`open_session` + `run_agent`），
   不重新登记任务、不复用编号。
6. 已废弃的旧字段：`candidateIds`、`taskId`、`results[].failureReason`、`summary`（恢复结果侧）、
   `apiError`（布尔字段已删除，改由 `errorType` 推导）、`statusPayload`（契约类型已移除）。


