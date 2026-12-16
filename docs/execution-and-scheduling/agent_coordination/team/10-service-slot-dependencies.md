# Agent协同 · Agent Team 设计：上游依赖服务槽与跨模块调用

> 本文是 [Agent协同 · Agent Team（团队）设计](../team.md) 的一部分，包含原设计文档的第 3.1.6.4 节的「3. 上游依赖：服务槽清单」与「4. 跨模块调用关系」。各章内容原样保留，章节编号沿用拆分前的设计文档。

### 3. 上游依赖：服务槽清单（唯一合法的依赖形态）

调用约定：`context.get::<S>()` 得到 `ServiceRef<S>`，业务调用一律走 `service.call(|s, _| …)` / `service.call_async(|s, _| async { … })`；**禁止** `lookup_service` / `try_service` / `peek_service`。插件之间不得出现生产依赖：本插件只依赖 contracts crate 与 `cordis-plugin-sdk`。

| 服务 | `Service::NAME` | 契约 crate | 本模块用到的方法 | 注入方（提供该槽的插件） |
|---|---|---|---|---|
| `ToolRuntimeService` | `codeagent.tool.runtime` | `tool-execution-contracts` | `register` / `unregister` / `drain_registration` / `schemas` / `lookup`（`ToolCatalog`）；`prepare` / `execution_mode` / `invoke` / `reject`（`ToolGateway`）；`register_guard` / `register_before` / `register_after` / `register_ask` / `register_rewrite` | `tool-execution` 插件 |
| `AgentRuntimeService` | `agent_runtime` | `agent-runtime-contracts` | `run_agent(RunAgentRequest)`、`wait_submission(session_id, submission_id)`、`status(&SessionId)`、`list()`、`abort(&SessionId)`、`dispose(&SessionId)`、`lifecycle()` | `agent-runtime` 插件 |
| 任务注册表 `TaskJobsService`（**必需依赖**） | `codeagent.execution.task-jobs` | `task-jobs-contracts::services`（契约仓） | 协同层经 `TaskRuntimePort` 消费：`is_available` / `register`（返回 `TaskRegistrationReceipt`）/ `progress` / `finish` / `stop`；宿主侧适配器是插件内 `ports/task_jobs.rs::TaskJobsRuntime`，`registry()` 拿 `Arc<dyn TaskJobs>` | `task-jobs` 插件（`codeagent-plugin-task-jobs`） |
| `SessionService` | `codeagent.context.session` | `context-management-contracts` | `create_session(CreateSessionParams)`、`open_session`、`close_session`、`delete_session`、`get_session_messages`、`append_message`、`list_sessions`、`get_session` | `session` 插件 |
| `SessionMetaService` | `codeagent.context.session-meta` | `context-management-contracts` | `set_session_meta(SetSessionMetaParams)`、`get_session_meta(session, plugin_name, name)`、`get_session_metas`、`delete_session_meta_key`、`delete_session_meta` | `session-meta` 插件 |
| `ContextAttachmentsService` | `context-attachments` | `context-management-contracts::context` | `register_static_section(name, Arc<StaticAttachmentProvider>)`、`unregister_static_section(handle)`、`register_attachment_serialize_service(subtype, Box<dyn AttachmentSerializeService>)`、`static_attachments(&AttachmentContext)`、`serialize_attachment(session_id, &AttachmentMessage)` | `context_assembly` 插件 |
| `SessionPermissionModeSwitchService`（及 `...QueryService`） | `codeagent.permission.session_mode` / `codeagent.permission.session_mode.query` | `permission-contracts` | `set_session_permission_mode(ModeSelection)`、`get_session_permission_mode(session_id)`、`restore_session_permission_mode`、`remove_session_permission_modes` | `permission` 插件 |
| `PermissionApprovalService` | `permission_approval` | `authorization-and-approval-contracts` / `permission-approval` 契约 | `CreateAskRequest`、`AskRequestView`、`ReplyAsk { request_id, command_id, choice: Once\|Always\|Reject, message }` | `permission-approval` 插件 |
| `FeatureFlagSdk` | `codeagent.feature-flags` | `configuration-and-feature-flags-contracts` | `is_on(key)`、`get_feature_value(key, default)`、`eval_feature(key)`、`subscribe()` | `feature-flags` 插件 |
| `SettingsProvider` | `codeagent.settings.provider` | `configuration-and-feature-flags-contracts` | `bind_workspace(WorkspaceBinding)`、`read_config(&BoundWorkspace, Option<ConfigSource>)` | `settings` 插件 |
| `ConfigSchemaRegistry` | `codeagent.settings.registry` | `configuration-and-feature-flags-contracts` | `register_fields(Registration)`（强类型字段注册，不是任意 key/value） | `settings` 插件 |
| `FileStore` | `codeagent.fs` | `fs-contracts` | `write_text(target, content, FsWriteIntent, signal) -> FsWriteOutcome`、`read_text`、`stat`、`resolve` | `fs` 插件 |
| `StorageService` | `codeagent.storage` | `storage-contracts` | `save_file` / `read_file` / `delete_file` / `file_exists`、`append_jsonl` / `read_jsonl` / `flush_jsonl` / `close_jsonl`、`open_database` | `storage` 插件 |

补充说明：

- **`FileStore::write_text` 的原子性由实现内部完成**（同目录临时文件 + 刷盘 + 版本校验 + 原子替换），本插件不自己拼锁与重试；`FsWriteIntent::{CreateIfAbsent, ReplaceIfVersion}` 分别对应"首次建档"与"按版本替换"（`ReplaceIfVersion` 即 `revision` 校验后的原子提交）。
- **会话分叉经 `SessionService` 的 `SessionApi::fork_session`**：继承型子代理用
  `ForkOptions { mode: Clone, agent_id: None, at_anchor: None, custom_title: None, full: None }` 分叉，
  校验 `ForkOutcome.parent_session_id`。旧的 `SessionForkService`（`codeagent.context.session-fork`）
  只是同能力的旧轻量入口，本插件**不解析、不依赖**它。
- **`Subagent` 端口不是独立服务槽**：它是同 crate 内部模块（合并设计归属 `agent-collaboration`），提供 8 个方法（`dispatch` / `terminate` / `resume_stopped` / `query_recovery_candidates` / `batch_recover` / `get_subagent_result` / `wait_subagents` / `list_subagents`），只由 `Agent` 工具的执行体与 `AgentTeam` 内部调用；团队自己经 `ToolCatalog::register` 注册的工具是 `TeamCreate` / `TeamDelete` / `SendMessage` 三个。
- **装配规则**：`TaskJobsService` 是**必需依赖**（`.require`）；在位时成员**每一轮**经 `TaskRuntimePort::register` 登记一条 `kind = local_agent` 的任务（`owner` 是 leader 会话、`counts_as_subagent = false`），结算时 `finish` 写终态，终止时 `stop`；服务缺席时代次停在 `Pending`、不进入装配，不发布服务槽、不注册工具与 REST，因此**没有**“不登记任务、只走成员台账”的降级形态（见 team/18 §2.1 第 1 条）。`TaskRuntimePort` 只有 `TaskJobsRuntime` 一个实现，`is_available()` 恒为 `true`。
- **不引入的依赖**：成员存活判定不读任何心跳/租约文件，也不监听文件系统；状态一律来自 `AgentRuntimeService` 与运行时事件。团队也不自建"成员计数"事件——并发计数与 idle 归零通知由 Task 的独立计数版本承担。

### 4. 跨模块调用关系（服务调用图）

```mermaid
flowchart TD
    LOOP["leader Agent Loop"] -->|"工具调用"| TRT["ToolRuntimeService<br/>codeagent.tool.runtime"]
    TRT -->|"prepare / invoke"| TEAMTOOLS["Team 工具<br/>TeamCreate / TeamDelete / SendMessage"]
    TRT -->|"工具定义自带执行体"| AGENTTOOL["Agent 工具<br/>ToolDefinition name=Agent"]
    TEAMTOOLS --> TS["AgentTeam<br/>codeagent.agent.coordination"]
    AGENTTOOL --> SUBAGENT["Subagent 端口<br/>本插件内部模块"]
    TS -->|"run_agent / wait_submission / status / abort / dispose"| ARS["AgentRuntimeService"]
    TS -->|"register / progress / finish / stop"| TASKSVC["TaskJobsService<br/>codeagent.execution.task-jobs"]
    TS -->|"create_session / close_session / get_session_messages"| SESS["SessionService"]
    TS -->|"set_session_meta / get_session_meta"| SMS["SessionMetaService"]
    TS -->|"register_static_section / context attachments"| CAS["ContextAttachmentsService"]
    TS -->|"set_session_permission_mode"| PSM["SessionPermissionModeSwitchService"]
    TS -->|"CreateAskRequest / ReplyAsk"| PAS["PermissionApprovalService"]
    TS -->|"write_text / read_text"| FST["FileStore"]
    TS -->|"is_on"| FF["FeatureFlagSdk"]
    SUBAGENT -->|"dispatch: create_session 然后 run_agent"| ARS
    SUBAGENT -->|"登记与终态收敛"| TASKSVC
    ARS -->|"session.state_changed / session.idle / loop-stage"| TS
    TASKSVC -->|"task.notification / task.subagent_idle"| TS
```

**调用链说明**：leader 的工具调用先进入 `ToolRuntimeService`——`prepare` 完成解析、重写、schema 校验与模式判定，再由 `invoke` 走 `tool.execute.before` waterfall、ask 水位、guard 与准入。团队相关工具有两类落点：本插件自己注册 `TeamCreate` / `TeamDelete` / `SendMessage` 三个工具（`ToolCatalog::register`），前两个分别转调 `AgentTeam` 的 `create_team` / `disband_team`（这两个操作无 REST 契约，只经工具暴露）；派生成员复用 **`Agent` 工具**（`ToolDefinition(name="Agent")`，由 subagent 子模块注册）——执行体写在 `ToolDefinition.executor` 内，带团队参数时由同一执行体分流到 `Subagent::dispatch`，后者执行 `create_session(session_id = member_agent_id, parent_session_id = leader_session)` 再 `run_agent`。成员的"一轮工作" = 一次 `run_agent` + `wait_submission`，run settle 后进入 `Idle`（实例保留）；唤醒空闲成员 = 对同一会话再次 `run_agent`，且 `AgentOptions` 必须与首次逐字段一致，否则报 `AgentError::AgentOptionsConflict`；运行中插话 = `run_agent(steer = Some(true))`，在下一轮 `TurnStart` 的 `context/attachments` waterfall 以 `steer` 文本附件注入。**成员轮次登记任务**：`LifecycleLayer::spawn_member` 在 `run_agent` 受理之后按 `TaskRegistration { kind: LocalAgent, owner_session_id = leader 会话, counts_as_subagent: false }` 登记一条任务，把 `task_id` 写回名册成员行并交给本轮的结算 future；每轮 settle 时 `finish(TaskTerminalResult)`，终止路径在持有 `task_id` 时请求 `stop(&TaskId, CancelOrigin::Parent)`（取消先于结算时结算 future 被丢弃，不会再次 `finish`）。任务运行时不可用时整套调用跳过，名册终态收敛（`idle`）仍由成员台账承担。**前台同步完成 / 是否计数 / 是否主动取消 / 是否恢复**这些标记由 Task 的事件投影生成，团队不构造也不解释。团队自身不发布"成员数"事件，主会话 idle 由 Task 的独立并发计数归零补发 `task.subagent_idle` 决定。事件侧：`task.*` 由任务注册表声明并发射、bootstrap 已注册 4 条投影；本插件的 13 类 `team.*` 在 `agent-coordination-contracts::team::events` 声明，其中 5 类经插件内的 `TeamEventSink`（`src/team/events.rs`）唯一出口发射，公开投影在插件自己的 `src/plugin/public_events.rs`（3 类 Workspace、2 类 Process，登记时自动写事件目录）；剩余 8 类缺事实来源，未发射、未登记。旧总线的 `GLOBAL_EVENT_TYPES` 白名单已随上游重构删除。

**依赖方向约束**：

- 插件之间**没有生产依赖**（由 `scripts/check_plugin_boundaries.py` 门禁）：本插件只依赖本仓契约 crate（`crates/core/contracts/agent-coordination-contracts`）与 `cordis-plugin-sdk`，不依赖任何其它插件的 crate。
- 依赖的唯一形态是**服务槽注入**：`context.get::<S>()` → `ServiceRef<S>`，业务调用走 `call`/`call_async`；不持有上游 `Arc<S>`，不复制上游服务的所有权。
- 上游不反向依赖 team：`TaskJobsService`、`AgentRuntimeService`、`SessionService` 等不知道 team 的存在；team 侧只消费它们的接口，Task 状态机与事件语义由 Task 定义，团队只在档案状态与名册上做投影。
- team 子模块不反向依赖 `agent` / `server` / `tui`：界面与协议适配集中在 `api.rs`，由宿主挂载路由；`AgentTeam` 端口自身（团队管理、消息箱、审批桥接）不经 `ToolRuntimeService`，是服务调用。
- team 与 subagent 是**同 crate 的同级模块**：subagent 子模块注册 `Agent` 工具并提供 `dispatch`，team 只在其上叠加跨轮身份与名册，反过来 subagent 不引用 `team::` 的类型；teammate 派生必须走 `Agent` 工具内嵌的 executor（`ToolCatalog::register`），不另立派生工具。
- 契约归位：**团队契约在本仓** `crates/core/contracts/agent-coordination-contracts`——Service 槽（`AgentCoordinationService`）在 `services.rs`，领域端口（`Subagent`/`AgentTeam` 与 `Identity`/`MemberInfo` 等）在 `subagent/`、`team/` 子模块，团队事件声明（13 类 `team.*`）在 `team/events.rs`，任务运行时端口（`TaskRuntimePort` 与 `TaskRegistration` 等值类型）在 `ports.rs`；`TaskJobsService` 服务槽在契约仓的 `task-jobs-contracts::services`（插件 crate 只重导出），**插件之间不得互相依赖**。传输 DTO 在 `core-wire`（团队事件载荷直接复用 `core-wire::events::team`）；`task.*` 仍由 `task-jobs` 插件声明与发射。

---
