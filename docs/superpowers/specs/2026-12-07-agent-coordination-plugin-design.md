# Agent 协同插件（agent_coordination）实现设计

> **日期**：2026-12-07
> **定位**：本文是两份子模块详细设计（`docs/execution-and-scheduling/agent_coordination/{subagent,team}.md`，下称"子文档"）与《总体设计》的**工程落地设计**。不重复子文档的流程图、时序图与数据结构清单，只回答：交付什么、代码放哪、契约长什么样、子文档冲突取哪条、上游缺失时表现如何、怎么验证。
> **关联事实**：`contracts/core-plugins.json` 中 `agent_coordination` 仍为 `delivery: "reserved"`、`package: null`；契约 crate 在任何 checkout 中都不存在。
> **装配范围（修订 2026-12-08）**：原约束是**不改 `crates/core/bootstrap`**（该装配层后续废弃）。为让真实 `prompt_async` 会话能派子代理，已按用户要求加一处临时挂载（见 §7.1）；bootstrap 废弃时整段搬迁到新装配层。插件仍通过 Cordis 注入并由装配测试验证。

---

## 1. 意图与原因

`agent_coordination` 是"执行单元的派生与协作"的唯一交付位：子代理（一次委托、独立上下文、结果回父级）与 Agent Team（有身份的长期成员）。它应以**服务槽 + 工具形态**接入，而不是被任何插件生产依赖。当前它只有预留端口（`codeagent.agent.coordination.v0`）与两份详细设计，没有 crate、没有契约、没有代码。

本轮把它从"预留"变成可运行交付物：契约 crate、插件 crate、同步子代理与团队基础能力端到端可跑（在 Cordis 装配与契约级假服务上验证），并把两份子文档改到与代码一致。

---

## 2. 目标

| # | 目标（本轮验收） |
|---|---|
| G1 | `crates/core/contracts/agent-coordination-contracts`：`subagent/{type,api}.rs`、`team/{type,api}.rs`、`services.rs`、`ports.rs`、`error.rs`；发布 `AgentCoordinationService`（`Service::NAME = "codeagent.agent.coordination"`）。 |
| G2 | `crates/core/plugins/execution-and-scheduling/agent-coordination`：Cordis 入口（`prepare/inject/apply`）、`context.provide`、`context.defer` 有序清理、`Factory`/`Activation`、`descriptor.rs`。 |
| G3 | 四个工具注册：`Agent`、`TeamCreate`、`TeamDelete`、`SendMessage`。执行体在 `ToolDefinition::executor` 内闭环；代次清理为 `unregister(&ToolRegistration)` → `drain_registration(&ToolRegistration)`。 |
| G4 | 同步子代理全链路：定义解析 → 门控 → 派生 `agent_id` → `create_session` → `run_agent` → `wait_submission` → `SyncResult`；`terminate`、`resume_stopped`（进程内）、`get_subagent_result`、`wait_subagents`、`list_subagents`、恢复候选（进程内台账）。 |
| G5 | 后台子代理与继承型：`TaskRuntimePort` + `DisabledTaskRuntime`；后台降级同步（`actual_form = Sync`），嵌套层拒绝；继承型在 `fork_session` 之前拒绝 `BackgroundUnavailable`。 |
| G6 | 团队基础能力：档案（FileStore 原子写 + revision CAS）、消息箱（append_jsonl + list_dir 扫描 + 收件人游标）、身份（session-meta 指针 + 档案反查）、成员派生与**后台轮次台账**、关闭/强杀（三处收敛）、列表、模式批量设置、孤儿回收、存活判定（运行时信号推导）、审批身份桥接。 |
| G7 | 门禁与清单：catalog 去 reserved、`check_ssot_layout.py` 补集合与计数、重新生成 catalog、`check_plugin_boundaries.py` 与 `check_test_layout.py` 通过。**不改 bootstrap。** |
| G8 | 测试：`tests/plugin.rs`、`tests/contract.rs`、`tests/unit/**`、`tests/support/` 契约级假服务；`cargo check --workspace --all-targets --locked` 与上述脚本全过。 |
| G9 | 子文档同步：按 §9 裁定表改完。 |
| G10 | **真实运行冒烟**：`cargo run -p codeagent-plugin-agent-coordination --bin coordination-smoke` 退出码 0，依次观察四个工具注册、建队（revision 0）、成员派生、消息落盘、成员结算为 `Idle` 且 leader 邮箱有一条 `idle_report`、**唤醒落在 leader 会话上**（成员轮次步骤打印 `leader_wakes=<n>`，要求 `≥ 1`，即一条 `run_agent(leader_session, steer = Some(true))`；leader 会话由团队档案给出，不依赖归属指针）、同步子代理回复（**排在成员轮次之后**，按它自己的子会话计数）、磁盘 `team.json`/`mailbox/*.jsonl` 内容、`dispose` 后服务与工具全部撤回。冒烟使用真进程 + 真磁盘 + 契约级假上游（上游插件之间禁止生产依赖，见 §5 "装配范围"）。 |

## 3. 非目标

| # | 内容 | 原因 |
|---|---|---|
| N1 | 5 个团队 REST + 2 个恢复 REST 路由 | 属 http-server/SDK 交付单元 |
| N2 | 13 类 `team.*`、4 类 `task.*` 事件与 SSE 映射 | `EventMapping`、SSE 白名单（29→38）与 bootstrap 接线不在本轮 |
| N3 | 真实 `TaskService` 集成 | Task 插件仍 `reserved`、契约不存在 |
| N4 | 继承型 fork 真实执行 | `fork_session` 为桩（`ForkError::Persistence`） |
| N5 | `context/attachments` 瀑布 Mapper（邮箱排空、`TeammateMailbox`/`TeammateHeartbeatStatus` 注入） | 依赖附件序列化注册与事件订阅，下轮 |
| N6 | tmux / iTerm2 分屏成员、`session-worktree` 隔离工作副本 | 上游不存在 |
| N7 | 计划审批事件与沙箱权限事件 | 上游不存在 |
| N8 | 每 Run 预算（`LoopLimits`）注入 | `RunAgentRequest` 无该字段 |
| N9 | 模型角色别名（`smallModel`/`mainModel`/`deepModel`）解析 | 需要 `ModelSelector` 与 `SessionModelChoice`→`ModelRef` 转换；本轮显式返回 `UnsupportedModelAlias`，不静默丢配置 |
| N10 | 进程重启后的恢复快照 | `DispatchRecord` 只在内存；重启后 `resume_stopped` 返回 `SessionRecordMissing`（子文档口径） |
| N11 | 宿主装配（bootstrap 挂载） | 原定不在本轮；**修订 2026-12-08 已临时挂载**（`runtime_plugins::mount_agent_coordination`），随 bootstrap 废弃搬迁到新装配层。 |

## 4. 反目标（做了就算失败）

- **第二事实源**：不复制运行状态（归 `AgentRuntimeService`）、不复制任务状态（归 Task 服务）、不落心跳文件。
- **静默降级**：不可用一律显式错误或在结果里标注（`actual_form`），不改语义、不吞配置。
- **绕过工具运行时**：不自建执行管线、不注册任何权限判定（guard/ask 归 `permission`/`permission-approval`）。
- **跨插件生产依赖**：只依赖契约 crate 与 `cordis-plugin-sdk`。
- **日志泄密**：固定一句话 + 属性，不写提示词、模型响应、工具参数/输出、绝对路径。
- **错误文案边界**：上游 `detail` 原样保留（便于诊断，可能含本机路径），只进结构化错误与日志；工具/SSE 载荷只放 `AgentCoordinationError::code()` + 固定文案。

## 5. 已定方案

| 决策 | 选择 | 放弃项与理由 |
|---|---|---|
| 包结构 | **单 crate** `codeagent-plugin-agent-coordination`，内含 `src/subagent/` 与 `src/team/` | 两个 crate 同时违反：catalog 一 plugin 一 directory；边界门禁要求 plugin crate 直接在 `<domain>/<L2>`；SSOT 门禁要求 member 目录与 catalog 一一对应且 reserved 恰为 7 |
| 契约位置 | **本仓** `crates/core/contracts/agent-coordination-contracts` | CodeAgentContracts 仓：只能经默认分支 git 依赖引用，本 worktree 无法编译验证。记为有意偏离并同步子文档 |
| 命名 | 目录 `agent-coordination`、包 `codeagent-plugin-agent-coordination`、契约包 `agent-coordination-contracts`、`plugin_id = "agent_coordination"` | 任务文本里的下划线形式与 catalog/仓库既有命名不符 |
| 缺失上游 | **端口 + Disabled**：`TaskRuntimePort` + `DisabledTaskRuntime`；fork 复用既有 `SessionForkService` | feature gate（改装配与测试矩阵）；直接返错（后续接线要重构派发分支） |
| 内部分层 | **五层（subagent）/六层（team）全 trait**，聚合结构持 `Arc<dyn …>` | 具体结构体分层、只在接缝用 trait（均偏离文档） |
| 异步 trait | `fn … -> BoxFuture<'_, T>`（对象安全） | `#[async_trait]`（多一个宏依赖）、`async fn` in trait（不对象安全） |
| 标识类型 | 对外统一 **`core_contracts::AgentId`/`SessionId`**；仅在 `RunAgentRequest` 边界转 `agent_runtime_contracts::AgentId` | 「用两个 newtype 混着传」会让每个签名都要猜 |
| 恢复 DTO | **契约 crate 自定义领域类型**；`core-wire` 的 `RecoveryCandidate`/`RecoveryPipelineResult` 是 camelCase + `deny_unknown_fields` 的传输类型，REST 轮次再做映射 | 直接重导出会把传输 schema 绑进领域（与 §9 #1「返回领域类型」冲突） |
| 持久化 | 档案 `FileSystemService`（原子替换 + version CAS）；消息箱 `StorageService::append_jsonl` + `FileSystemService::list_dir` 扫描；游标 `SessionMetaService` | 目录创建：**`std::fs` 只允许在 `TeamPaths` 的三个函数里**（`ensure_root`、`ensure_mailbox_dir`、`ensure_team_dir`；T25 的 `remove_team_dir` 是第四处）。理由：`FileStore`/`StorageService` 都没有建目录能力，`StorageService` 还要求父目录已存在；边界门禁的 `std::fs` 禁令只覆盖 contracts 与 tools-and-extensions，本插件不受限 |
| 依赖强度 | `FileSystemService`、`StorageService` **必需**（团队持久化是核心能力） | 可选则团队特性在缺服务时无退化语义，只能默默失败 |
| 成员执行 | **后台轮次 + 成员台账**：`run_agent` 受理成功后由插件持有的监控任务 `wait_submission`，settle 后写档案 `idle` + 邮箱 + 唤醒 leader | 阻塞式派生会让 leader 卡在成员第一轮、且 `liveness`/`shutdown` 无观测对象；Task 服务只负责登记/通知/计数，不负责推进，因此无 Task 也能后台推进 |
| 清理 | **一个 `defer` 内的固定顺序**：注销四个工具 → `drain_registration` → 成员台账 drain → 注销静态段。`apply` 失败不手写回滚（框架已回滚并跑 defer） | 多个 defer 依赖 LIFO 推导顺序、难测；手动回滚会二次注销 |
| 模型解析 | 只支持 `inherit`、`provider/model`、裸模型名；`effort` 映射到 `reasoning_effort` | 角色别名（N9） |

## 6. 交付物

### 6.1 契约 crate

```text
crates/core/contracts/agent-coordination-contracts/
├── Cargo.toml            # name = agent-coordination-contracts
└── src/
    ├── lib.rs            # 模块声明与根级重导出
    ├── services.rs       # AgentCoordinationService（唯一服务槽，持有 subagent + team 两个端口）
    ├── error.rs          # AgentCoordinationError
    ├── ports.rs          # TaskRuntimePort + 任务值类型（TaskHandle/TaskRegistration/
    │                     # TaskProgress/TaskTerminalResult/TaskSnapshot/TaskError/
    │                     # QuotaReservation/CancelOrigin/OutputRef）
    ├── subagent/
    │   ├── mod.rs
    │   ├── type.rs       # DispatchInput/DispatchResult/SyncResult/BackgroundResult/
    │   │                 # InheritedResult/SubagentStatus/SubagentForm/SubagentTask/
    │   │                 # SubagentResult/TerminateResult/ResumeResult/RunMode/IsolationMode/
    │   │                 # ResultOwner/RecoveryCandidate/RecoveryAttempt/RecoveryPipelineResult
    │   └── api.rs        # Subagent trait（8 方法，全部 BoxFuture）
    └── team/
        ├── mod.rs
        ├── type.rs       # TeamInfo/TeamManifest/Member/MemberInfo/MemberDetail/TeamSummary/
        │                 # Identity/MemberStatus/MemberOperationStatus/MemberOperationResult/
        │                 # CreateTeamRequest/CreateMemberRequest/SendMessageRequest/
        │                 # MailboxEntry/StructuredMessage/LivenessReport/HeartbeatThresholds/
        │                 # MembershipPointer/MailboxCursor
        └── api.rs        # AgentTeam trait（13 方法，全部 BoxFuture）
```

依赖：`cordis-rs`、`core-contracts`、`agent-runtime-contracts`（`UsageSummary`/`ModelRef`/`RunReport`）、`serde`、`serde_json`、`thiserror`、`chrono`。**不依赖 `core-wire`**（N1 才需要）、不依赖任何插件 crate、不使用 `std::fs`（公共契约禁令）。

**错误表（`AgentCoordinationError`，`#[non_exhaustive]`，`code()` 为稳定错误码，`Display` 文案可改、码不可改）**：

| 变体 | `code()` | `Display` |
|---|---|---|
| `MissingField { field }` | `missing_field` | `the required field {field} is missing` |
| `AgentTypeNotFound { agent_type }` | `agent_type_not_found` | `agent type {agent_type} was not found` |
| `AgentModeNotSubagent { agent_type }` | `agent_mode_not_subagent` | `agent type {agent_type} is not usable as a subagent` |
| `CatalogueUnavailable { detail }` | `catalogue_unavailable` | `subagent catalogue is unavailable: {detail}` |
| `NestedDepthExceeded { depth, limit }` | `nested_depth_exceeded` | `nested agent depth {depth} exceeds the limit {limit}` |
| `ConcurrencyExceeded { running, limit }` | `concurrency_exceeded` | `{running} running subagents exceed the limit {limit}` |
| `NestedAsyncSubagentNotAllowed` | `nested_async_subagent_not_allowed` | `nested agents may only dispatch synchronously` |
| `BackgroundUnavailable` | `background_unavailable` | `background execution is unavailable in this host` |
| `InheritForkNotInteractive` | `inherit_fork_not_interactive` | `inherited subagents require an interactive session` |
| `SessionNotFound { session_id }` | `session_not_found` | `session {session_id} was not found` |
| `AgentNotFound { agent_id }` | `agent_not_found` | `agent {agent_id} was not found` |
| `SessionRecordMissing { agent_id }` | `session_record_missing` | `the dispatch record of {agent_id} is gone` |
| `NotOwner { agent_id }` | `not_owner` | `agent {agent_id} does not belong to this caller` |
| `TeamNotFound { team_name }` | `team_not_found` | `team {team_name} was not found` |
| `TeamExists { team_name }` | `team_exists` | `team {team_name} already exists` |
| `MembersStillActive { team_name, active_members }` | `members_still_active` | `team {team_name} still has active members: {active_members:?}` |
| `MemberNotFound { team_name, member_name }` | `member_not_found` | `member {member_name} of team {team_name} was not found` |
| `MemberExists { member_name }` | `member_exists` | `member {member_name} already exists` |
| `FeatureDisabled` | `feature_disabled` | `the team feature is disabled` |
| `Archive { detail }` | `archive` | `the team archive failed: {detail}` |
| `ArchiveCorrupt { team_name }` | `archive_corrupt` | `the archive of team {team_name} is corrupt` |
| `MailboxWriteFailed { detail }` | `mailbox_write_failed` | `the mailbox write failed: {detail}` |
| `MailboxRead { detail }` | `mailbox_read` | `the mailbox read failed: {detail}` |
| `InvalidMode { mode }` | `invalid_mode` | `the mode {mode} is not supported` |
| `UnsupportedRuntime { location }` | `unsupported_runtime` | `runtime location {location} is not supported` |
| `Meta { detail }` | `meta` | `the session metadata operation failed: {detail}` |
| `Runtime { detail }` | `runtime` | `the agent runtime call failed: {detail}` |
| `Task { detail }` | `task` | `the task operation failed: {detail}` |
| `UnsupportedModelAlias { alias }` | `unsupported_model_alias` | `model alias {alias} is not supported yet` |
| `ApprovalUnavailable` | `approval_unavailable` | `the approval service is unavailable` |
| `Cancelled` | `cancelled` | `the operation was cancelled` |
| `Internal { detail }` | `internal` | `the coordination layer failed: {detail}` |

### 6.2 插件 crate

```text
crates/core/plugins/execution-and-scheduling/agent-coordination/
├── Cargo.toml            # package.metadata.codeagent：domain / plugin_id / logical_plugins
└── src/
    ├── lib.rs
    ├── descriptor.rs     # core_plugin_catalog::find("agent_coordination")
    ├── plugin.rs         # prepare/inject/apply、provide、单个有序 defer（装配内联在这里，没有独立 service.rs）
    ├── plugin/factory.rs # Factory/Activation（拒绝跨 L2 装配）
    ├── config.rs         # AgentCoordinationConfig{tool_authority, teams_root, gates}
    ├── error.rs          # 上游错误 → AgentCoordinationError 映射
    ├── context.rs        # 会话/工作区只读视图
    ├── service.rs        # AgentCoordinationService 的装配实现
    ├── tools/
    │   ├── mod.rs        # 四个定义 + 注册/注销
    │   ├── agent_tool.rs
    │   ├── team_tools.rs
    │   └── message_tool.rs
    ├── subagent/
    │   ├── mod.rs        # SubagentCoordinator（五层 trait + 父会话状态）
    │   ├── types.rs      # DispatchPlan/DispatchRecord/ParentSessionState/DispatchTerminal
    │   ├── definition.rs
    │   ├── dispatch.rs
    │   ├── gating.rs     # DispatchGate（深度/并发；AtomicU32 + 释放时机）
    │   ├── execute_sync.rs
    │   ├── execute_background.rs
    │   ├── execute_inherited.rs
    │   ├── result.rs
    │   └── recovery.rs
    └── team/
        ├── mod.rs        # TeamCoordinator（六层 trait + 会话级状态）
        ├── types.rs      # TeamSessionState/ClosureState/TeamPaths
        ├── archive.rs
        ├── mailbox.rs
        ├── identity.rs
        ├── location.rs
        ├── lifecycle.rs
        ├── members.rs    # MemberLedger：后台轮次监控、drain、终止
        ├── liveness.rs
        ├── shutdown.rs
        ├── approval.rs
        ├── recovery.rs
        └── attachments.rs
```

```text
tests/
├── plugin.rs                     # 生命周期、服务发布与撤回、工具注册与有序清理
├── contract.rs                   # Factory/Activation 与所有权
├── subagent_dispatch.rs          # 三态、门控、降级、二次运行一致性
├── subagent_lifecycle.rs         # 终止、续命、查询、恢复候选
├── team_archive.rs               # 档案 CAS、损坏与不存在分离、目录创建
├── team_mailbox.rs               # 投递、扫描、游标、损坏
├── team_members.rs               # 派生（后台轮次）、idle→唤醒、关闭、强杀、模式、列表
├── unit/subagent/{definition,dispatch,gating,result,recovery}/tests.rs
├── unit/team/{archive,mailbox,identity,members,liveness,shutdown,recovery}/tests.rs
└── support/{fake_services.rs,harness.rs,fixtures.rs}
```

## 7. 装配与生命周期

### 7.1 装配边界（本轮）

- **不修改** `crates/core/bootstrap`，不改任何宿主装配顺序。（**修订 2026-12-08**：为让真实 `prompt_async` 会话能派子代理，按用户要求加了一处临时挂载 `runtime_plugins::mount_agent_coordination`：在 `mount_v2` 与 `mount_session_controller` 之后，依赖工具运行时、对话运行时、会话/元数据、定义目录、文件与存储服务都已发布；`FileSystemService` 或工具运行时缺席时记 WARN 跳过，已在册时直接返回。bootstrap 废弃时整段搬迁。）
- 插件提供 `AgentCoordinationPlugin`：`type Config = AgentCoordinationConfig`，由装配方构造后 `context.plugin(...)` 或 `Factory::activate(...)` 注入。
- `AgentCoordinationConfig { tool_authority: Arc<ToolAuthority>, teams_root: PathBuf, gates: GateSettings }`：`ToolAuthority` 由宿主铸造（插件自造会破坏信任链）；`teams_root` 由装配方给出（生产为 `{config_home}/teams`），插件不读环境变量、不猜路径。
- 「agent runtime v2 链路」由装配测试保证：在同一个 Cordis `Runtime` 里注入契约级假 `AgentRuntimeService`/`SessionService`/`SessionMetaService`/`ToolRuntimeService`/`FileSystemService`/`StorageService`/`SubagentCatalogService`，再挂本插件，验证 `run_agent → wait_submission` 全链路与代次清理。真实 v2 插件联调（含模型链路）留待宿主装配轮次。

### 7.2 生命周期

| 阶段 | 做什么 | 约束 |
|---|---|---|
| `prepare` | 校验配置（门控值、`teams_root` 绝对路径），构造 `Factory` 与两套设置 | 不 `get` 服务、不建目录、不写盘 |
| `inject` | `require`：`ToolRuntimeService`、`AgentRuntimeService`、`SessionService`、`SessionMetaService`、`SubagentCatalogService`、`FileSystemService`、`StorageService`；`optional`：`SessionForkService`、`ContextAttachmentsService`、`SessionPermissionModeSwitchService`、`SessionPermissionModeQueryService`、`PermissionApprovalService`、`FeatureFlagSdk` | 只声明关系；必需槽缺失则 `apply` 失败、不发布服务 |
| `apply` | 取服务引用 → 构造 coordinator → `provide(AgentCoordinationService)` → 注册四个工具 → 注册静态段（若附件服务在位）→ 登记**一个**有序 `defer` | 任一步失败即失败；框架回滚已登记的 effect 并执行 defer；`teams_root` 的目录由档案层首写时创建，孤儿回收由宿主显式触发（`apply` 不做这两件事） |
| 代次清理（单个 defer） | ① 注销四个工具 → ② `drain_registration` 等在途工具调用 → ③ 成员台账 cancel+drain（取消并 join 全部监控任务）→ ④ 注销静态段 → ⑤ 清空团队上下文缓存 | 逐项隔离：某项失败记日志并继续；顺序固定、可单测 |

### 7.3 与工具运行时/存储的确切用法（已核对契约）

| 需要 | 用法 |
|---|---|
| 注册 | `ToolRuntimeService::register(&scope, ToolDefinition, ToolRegistrationOptions)`；`scope = config.tool_authority.root_scope()`；每工具一个 `ToolSourceId::new(crate::PLUGIN_ID)` + 独立 `ToolRegistrationOwner` |
| 执行体 | `ToolDefinition::new(.., executor: Arc<dyn Fn(ToolExecution) -> ToolRuntimeFuture<'static, ToolBodyOutput>>, ..)`；入参 `execution.prepared().effective_arguments()`；调用方 `execution.prepared().context().access().caller()`（`TrustedCaller` 提供 `agent_id`/`session_id`） |
| 返回 | `ToolBodyOutput::Produced(ToolRawOutput::new(json))` / `ToolBodyOutput::Denied { reason, code }` |
| 注销/drain | **`unregister(&ToolRegistration)` + `drain_registration(&ToolRegistration)`**；`drain_execution` 只配 `ToolExecutionRegistration`（around/delegate 绑定），本轮不注册此类绑定，因此不用 |
| 取消桥 | `PluginRunContext::cancellation()` 是 `GenerationCancellation`，**不能**直接传给 `fs-contracts`/`storage-contracts`（要 `&core_contracts::CancellationToken`）；插件私有 `CancellationToken` 在 defer 中先 `cancel()` 再 drain |
| 目录 | `std::fs::create_dir_all(teams_root)` 与每团队 `mailbox/<recipient>` 目录；集中在 `TeamPaths` 的两个函数里，其他位置禁用 `std::fs` |
| 档案 | `FileSystemService::resolve(path, None, signal)` → `write_text(&target, content, FsWriteIntent::ReplaceIfVersion(..), signal)`；`read_text`/`stat` 读；不存在、损坏、读失败三分 |
| 消息箱 | `StorageService::append_jsonl(path, value)`、`read_jsonl(path, 0, limit)`、`file_exists`；收件人扫描用 `FileSystemService::list_dir` |
| 元数据 | `SessionMetaService.api.set_session_meta(...)`，`plugin_name = "codeagent.team"`，`name ∈ {"membership","mailbox_cursor"}`；写要求会话 Active，读不要求 |
| 成员轮次 | `AgentRuntimeService::run_agent` 受理 → 监控任务 `wait_submission` → settle 后写档案 `idle`、追加 `idle_report`、判 leader 是否 `Idle` 并 `run_agent(steer = Some(true))` |

### 7.4 测试基座（已核对先例）

`Runtime::new(tokio::runtime::Handle::current())` → `context.spawn(PreparedPlugin::prepare(plugin, config)?)` → `context.reflect().get::<S>(ServiceVisibility::Published)` 断言服务在册 → `fiber.dispose().await` → 断言撤回。`tests/contract.rs` 用 `Factory.activate(&context, Foreign, ())` 断言跨 L2 组件在 `prepare` 之前被拒（`io::ErrorKind::InvalidInput`）。

## 8. 内部结构（全 trait 分层）

### 8.1 subagent 五层

| trait | 方法 |
|---|---|
| `SubagentDefinition` | `resolve_definition(agent_type, caller) -> ResolvedDefinition` |
| `SubagentDispatch` | `route_and_gate(resolved, input, caller) -> PlannedDispatch`（`PlannedDispatch = { plan: DispatchPlan, slot: GateSlot }`） |
| `SubagentExecution` | `execute(plan) -> DispatchResult`（同步/后台/继承型三种实现由 `plan.form` 选择；三态各一个实现类型） |
| `SubagentResults` | `register(plan)`、`notify_terminal(record, status, summary)`、`get_result(agent_id)`、`wait_many(ids, timeout)`、`list(parent)`，另有协调器专用的 `record`/`classify_failure`/`attach_task`/`attach_submission` |
| `SubagentRecovery` | `resume_stopped(agent_id, message)`、`candidates(parent)`、`batch_recover(parent, ids)` |

门控与终止在 `SubagentCoordinator` 上（具体方法）：门控要原子计数（`DispatchGate` 由 `SubagentDispatch` 持有），终止要同时触达 runtime 与任务端口。

### 8.2 team 六层

| trait | 方法 | 上游 |
|---|---|---|
| `TeamArchive` | `load(name)` / `list()` / `save(manifest, expected_revision)` / `delete(name)` | `FileSystemService` |
| `Mailbox` | `append(team, recipient, sender, entry)` / `pending(team, recipient, limit)` / `mark_read(team, recipient, sender, seq)` | `StorageService` + `FileSystemService` + `SessionMetaService` |
| `IdentityResolver` | `resolve(session_id)` / `bind(pointer)` / `unbind(session_id)` | `SessionMetaService` + 档案 |
| `LocationAdapter` | `resolve_location(requested) -> RuntimeBackend` | 无（本期只 `InProcess`） |
| `MemberLifecycle` | `spawn(request)` / `mark_idle(member, round)` / `mark_status(member, status)` / `wake_leader(session_id)` | `AgentRuntimeService` + `SessionService` + 台账 |
| `ApprovalBridge` | `resolve_ask_identity(session_id, agent_id)` / `reply_ask(request_id, choice)` | `PermissionApprovalService`（`codeagent.approval.ask`，`ReplyAsk`/`ReplyChoice`）+ 身份层；**不做判定** |

`members.rs`（`MemberLedger`）、`shutdown.rs`、`recovery.rs` 是 `TeamCoordinator` 直接持有的具体协作对象（固定编排、无替换需求），不额外增加 trait；六层口径以此为准。

## 9. 子文档口径裁定

| # | 冲突 | 裁定 | 同步动作 |
|---|---|---|---|
| 1 | `AgentTeam` 两套签名（有/无 `ctx`，返回类型不同） | 取《总体设计》§3.1.1 的 13 个方法名；入参统一为请求结构体；返回领域类型；不引入 `AuthorizedContext` | team.md §3.1.6.4-2、§3.1.6.6-1 |
| 2 | 收敛"三处"vs"四处" | **三处**：名册、session-meta 指针、任务终态；界面投影归 TUI | team.md 586/2861/2947 |
| 3 | membership 指针 4 键 vs 6 键 | **六键** `{team_id, team_name, member_id, member_name, color, role}`，`role ∈ {"leader","member"}` | team.md 54/1982/2198/3390、1257 |
| 4 | `task.notification` 的 `terminated` vs `stopped` | **`completed/failed/stopped`**（与 core-wire 一致） | subagent.md §3.1.6.6-3 |
| 5 | 计数器归属（`reserve_slot` vs 本地 `AtomicU32` vs 团队自算） | 本轮 **`DispatchGate` 自持**；Task 落地后改 `QuotaReservation`，本模块只做深度校验 | subagent.md 77-78/762-765/1564 |
| 6 | 并行工具调用上限 10 归本模块还是工具运行时 | 归 `ToolRuntimeService::execution_mode` 与宿主调度；本插件不设该上限 | subagent.md 69/706/1161/1780/2347 |
| 7 | 身份"来源优先级链" | **无优先级链**：身份 = session-meta `membership` + 档案；extras 仅快照与交叉校验，冲突按身份不明处理 | team.md 1586-1589 |
| 8 | `terminate_member` 出参 status 是否含 `terminated` | 档案状态 3 值不变；操作结果用 `MemberOperationStatus`（4 值，含 `Terminated`） | team.md 1799-1808/2442/2451 |
| 9 | team 内部 trait"六层"vs"4 个" | **六层**，`TeamArchive`/`IdentityResolver`/`MemberLifecycle` 补签名；`ApprovalBridge` 对 `PermissionApprovalService` 实现 | team.md 2160-2246 |
| 10 | `SubagentService.spawn` vs `Subagent::dispatch` | 对外只有 `Subagent::dispatch(DispatchInput)`；团队派生复用同入口 | team.md 28/303/1957/3230/3478/3483 |
| 11 | 工具名 `Agent` vs `subagent` | **`Agent`** | subagent.md 1071/1854、team.md 2180 |
| 12 | 常量双名 | `SYNC_BACKGROUND_HINT_MS`、`NOTIFICATION_MAX_CHARS`；`AUTO_BACKGROUND_MS` 保留但不启用 | subagent.md 1790/1792 |
| 13 | 恢复候选来源 | 本轮 **`DispatchGate`/派发记录的进程内终态台账**；不使用 `list_children`（桩）、不读父会话转录（通知未实现） | subagent.md 1291/1312/1476 |
| 14 | `TaskId` 与 `AgentId` 是否等同 | 不等同：`AgentId` = 子会话 ID；`TaskId` = 任务编号，未登记为 `None` | team.md 51/3130 |
| 15 | 契约在外部仓 vs 本仓 | **本仓**（§5），服务名去 `.v0` | subagent.md 25/690、team.md 1410、总体设计 §2.1 |
| 16 | 工具清理用 `drain_execution` 还是 `drain_registration` | **`drain_registration`**；`drain_execution` 只配 around/delegate 绑定，本轮不用 | subagent.md §3.1.6.1/§3.1.6.4 措辞 |
| 17 | `AgentId` 两个 newtype | 对外统一 `core_contracts::AgentId`；`RunAgentRequest` 边界转换 | 两份子文档签名表 |
| 18 | 恢复 DTO 是否即 `core-wire` | **领域类型**，REST 轮次再做 wire 映射 | subagent.md §3.1.6.5、§3.1.6.6 |
| 19 | 成员是否阻塞 leader | **不阻塞**：后台轮次 + `MemberLedger`；无 Task 时按 team.md §3.1.6.11 降级口径执行 | team.md 232/315/511-547 |
| 20 | 目录怎么建 | `std::fs` 只允许在 `TeamPaths` 的四个函数里：`ensure_root`、`ensure_mailbox_dir`、`ensure_team_dir`（首写建立团队目录）、`remove_team_dir`（孤儿回收删目录，带单段名校验） | team.md §3.1.6.11（原"目录删除承载待落地"） |
| 21 | `FileSystemService`/`StorageService` 必需还是可选 | **必需** | team.md §3.1.6.11 降级表 |
| 22 | 模型 `model:`/`effort:` 是否生效 | 显式值生效（`inherit`/`provider/model`/裸名 + `reasoning_effort`）；角色别名返回 `UnsupportedModelAlias` | subagent.md §2.7（C6） |

## 10. 上游降级矩阵（本轮实际行为）

| 场景 | 行为 |
|---|---|
| 同步子代理 | 正常：`create_session → run_agent → wait_submission` |
| 后台子代理（`TaskRuntimePort::is_available() == false`） | 降级同步：不登记任务、不发 `task.*`，`actual_form = Sync` |
| 嵌套层请求后台或继承型 | 拒绝 `NestedAsyncSubagentNotAllowed`，不静默降级 |
| 继承型（端口不可用 / `SessionForkService` 缺失或桩） | 在 `fork_session` **之前**拒绝 `BackgroundUnavailable` |
| 成员派生 | `run_agent` 受理后立即返回；轮次由 `MemberLedger` 监控；不登记任务、不发 `task.*` |
| `SessionMetaService::NotActive` | 记 WARN，成员身份仅内存可查；收敛② 失败时**不发** `team.member.terminated` |
| `FileSystemService`/`StorageService` 缺失 | `apply` 失败、不发布服务（必需依赖） |
| 档案写失败 | 整体失败并回报（不允许"只改内存不落盘"） |
| 消息箱写失败 | `MailboxWriteFailed`，消息不落盘，由调用方决定重发 |
| `ContextAttachmentsService` 缺失 | 不注册静态段、记 WARN |
| `FeatureFlagSdk` 缺失或 `team.enabled` 关闭 | 不注册团队工具；建队/派生返回 `FeatureDisabled` |
| `PermissionApprovalService` 缺失 | `reply_ask` 返回 `ApprovalUnavailable`；身份填充仍可返回 |
| 进程重启后 `resume_stopped` | `SessionRecordMissing`（N10） |

## 11. 门禁与清单改动

| 项 | 改动 |
|---|---|
| `contracts/core-plugins.json` | `agent_coordination`：`package = codeagent-plugin-agent-coordination`、`delivery = "mvp"` |
| `scripts/check_ssot_layout.py` | 新增 `AGENT_COORDINATION_DESIGN_ADDITIONS = {"agent_coordination"}` 并入 `ALL_DESIGN_ADDITIONS`；`expected_count` +1；reserved 7 → 6 |
| `crates/core/contracts/core-plugin-catalog` | 由 `python -B scripts/generate_core_plugin_catalog.py` 重新生成 |
| 根 `Cargo.toml` | `members` 增两行；`[workspace.dependencies]` 增 `agent-coordination-contracts` |
| `crates/core/bootstrap` | **不改**（§7.1） |
| `scripts/check_plugin_boundaries.py` | 无需改（单 crate + 契约层依赖合法） |

## 12. 测试策略

- **生命周期**（`tests/plugin.rs`）：挂载 → 服务可 `get` → 四工具在 `ToolCatalog` → `dispose` 后服务撤回、工具注销、在途调用排空、台账 join 完成。
- **契约**（`tests/contract.rs`）：`Service::NAME`、跨 L2 组件在 `prepare` 前被拒、`Activation::deactivate` 后纤维关闭。
- **子代理**：定义解析错误矩阵、深度/并发门控与释放时机、三态分支与降级、二次运行 `AgentOptions` 逐字段一致、提交失败与取消映射、恢复候选来自台账。
- **团队**：档案 CAS 冲突重试一次、损坏档案保留原件、目录缺失自建、消息箱单写者与游标推进、身份六键反查、模式批量原子性、后台轮次 settle→idle→唤醒、关闭/强杀三处收敛（含单项失败 order）。
- **假服务**：`tests/support/fake_services.rs` 以契约 trait 实现 `AgentRuntimeApi`/`SessionApi`/`SessionMetaApi`/`ToolRuntimeBackend`/`FileStore`/`StorageService` 等内存版本。

## 13. 子文档同步清单

- `subagent.md`：§3.1.6.1（计数器归属、并行工具、契约位置）、§3.1.6.4（结构树去 REST/SSE 职责、`AgentId` 统一、清理用 `drain_registration`）、§3.1.6.5（恢复 DTO 领域化）、§3.1.6.6（错误映射、候选来源）、§3.1.6.12（实现状态）。
- `team.md`：§3.1.6.1/§3.1.6.4（包与契约位置、六层补签名、`ApprovalBridge`）、§3.1.6.5（membership 六键）、§3.1.6.6（单套 `AgentTeam` 签名）、§3.1.6.8（三处收敛）、§3.1.6.11（成员非阻塞、目录创建、必需依赖）。
- `总体设计`（CodeAgentDesign 仓，不在本 worktree）：§2.1 契约位置、§2.2 生命周期、§6.2 持久化；本轮只产出改动清单。

## 14. 风险

| 风险 | 处置 |
|---|---|
| 契约放本仓与"Agent 契约在 CodeAgentContracts 仓"冲突 | 记为有意偏离；迁移时只需把 path 依赖换 git 依赖，`use` 路径不变 |
| Task 服务/`fork_session` 落地后要换实现 | 二者都是接缝（`TaskRuntimePort`、`SessionForkService`），换 provider 不改派发分支 |
| 后台轮次台账与宿主代次生命周期耦合 | 台账在 `apply` 的 defer 内 drain，取消 → join → 上报；单测覆盖"任务未结束时代次退出" |
| 全 trait 分层样板量 | 每层一文件一实现类型，样板集中不扩散 |
| 不支持角色别名 | 显式错误而非静默；子文档标注待落地 |

### 14.1 交付后新增的偏离（已实施，须与代码保持一致）

| 项 | 事实 |
|---|---|
| `SendMessageRequest` 增加必填 `caller: CallerContext` | 归属校验（只有团队 leader 或在册成员能发消息）需要可信调用方；REST 轮次须从可信上下文填充。 |
| `Agent` 工具的团队分支并入 `TeamCreate` 的开关判定 | 团队特性关闭时该分支返回固定 `Denied { code: "feature_disabled" }`；`team.enabled` 未配置视为开启。 |
| `src/bin/**` 的 Cordis 生命周期豁免 | 冒烟可执行体必须 `impl Plugin` 才能发布假上游，而插件间生产依赖被门禁禁止；`scripts/check_plugin_boundaries.py` 只对插件 crate 的 bin 目标豁免生命周期位置规则，其余规则照旧。 |
| 冒烟聚合的是契约级假上游 | 真进程、真磁盘、真 Cordis 装配、真工具注册/执行/清理；`ToolRuntimeService` 的 policy/guard/rewrite 中间件被简化（插件不安装这些策略）。 |
| `MemberDetail.running_rounds` = 当前在飞轮次 | 统计"还有几轮在后台推进"，不是历史累计。 |
| 成员结算 → 唤醒 leader 需要 leader 的冻结 `AgentOptions` | 由协调器在 `create_team`/`restore_team_context` 时按团队登记（`MemberLifecycle::set_leader_options`，裁决 95：登记是端口方法，生产装配里有调用方），缺失时跳过唤醒并记 WARN。唤醒的团队与 leader 会话都由**团队档案**回答（裁决 96）：`wake_leader` 拿团队名读 `TeamArchive → leader_session`，档案没记录 leader 会话时跳过并记 WARN；`codeagent.team`/`membership` 指针**只服务成员身份**，唤醒路径不读它——"宿主必须先写 leader 指针"不是前置条件。宿主若用不同形状装配 leader 实例，`run_agent` 会返回 `AgentOptionsConflict`：同样降级为"本轮不唤醒"并记 WARN，汇报留在邮箱（不把装配口径不匹配报成本轮结算失败）。 |

## 15. 留给实现者决定的部分

- 每个内部 trait 的错误传递形态（统一 `AgentCoordinationError` vs 层内薄错误 + 聚合层映射）。
- `DispatchGate` 计数键（父会话 vs 根会话）在嵌套场景的精确落点。
- 档案/消息箱路径拼装放 `config.rs` 还是 `team/types.rs`（要求单一函数、可测）。
- `tests/support/` 内部模块拆分。
