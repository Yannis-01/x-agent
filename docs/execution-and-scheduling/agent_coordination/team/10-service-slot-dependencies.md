# Agent协同 · Agent Team 设计：上游依赖服务槽与跨模块调用

> 本文是 [Agent协同 · Agent Team（团队）设计](../team.md) 的一部分，包含原设计文档的第 3.1.6.4 节的「3. 上游依赖：服务槽清单」与「4. 跨模块调用关系」。各章内容原样保留，章节编号沿用拆分前的设计文档。

### 3. 上游依赖：服务槽清单（唯一合法的依赖形态）

调用约定：`context.get::<S>()` 得到 `ServiceRef<S>`，业务调用一律走 `service.call(|s, _| …)` / `service.call_async(|s, _| async { … })`；**禁止** `lookup_service` / `try_service` / `peek_service`。插件之间不得出现生产依赖：本插件只依赖 contracts crate 与 `cordis-plugin-sdk`。

| 服务 | `Service::NAME` | 契约 crate | 本模块用到的方法 | 注入方（提供该槽的插件） |
|---|---|---|---|---|
| `ToolRuntimeService` | `codeagent.tool.runtime` | `tool-execution-contracts` | `register` / `unregister` / `drain_registration` / `schemas` / `lookup`（`ToolCatalog`）；`prepare` / `execution_mode` / `invoke` / `reject`（`ToolGateway`）；`register_guard` / `register_before` / `register_after` / `register_ask` / `register_rewrite` | `tool-execution` 插件 |
| `AgentRuntimeService` | `agent_runtime` | `agent-runtime-contracts` | `run_agent(RunAgentRequest)`、`wait_submission(session_id, submission_id)`、`status(&SessionId)`、`list()`、`abort(&SessionId)`、`dispose(&SessionId)`、`lifecycle()` | `agent-runtime` 插件 |
| `TaskService` | `codeagent.execution.task` | `task-contracts`（合并设计 §2.4 记为 `kernel/agent-contracts::task`；落地归属待定） | `register(ctx, TaskRegistration, QuotaReservation?) -> TaskHandle`、`mark_running(handle, RunningResources)`、`promote_to_background(ctx, handle)`、`progress(handle, TaskProgress)`、`finish(handle, TaskTerminalResult)`、`stop(ctx, TaskId, CancelOrigin)`、`get(ctx, TaskId)`、`read_output(ctx, TaskId, OutputReadOptions)`；终止经执行适配器的 `ExecutionHandle::{request_stop, wait_stopped, force_stop}` | `agent-task` 插件（Task 插件） |
| `SessionService` | `codeagent.context.session` | `context-management-contracts` | `create_session(CreateSessionParams)`、`open_session`、`close_session`、`delete_session`、`get_session_messages`、`append_message`、`list_sessions`、`get_session` | `session` 插件 |
| `SessionMetaService` | `codeagent.context.session-meta` | `context-management-contracts` | `set_session_meta(SetSessionMetaParams)`、`get_session_meta(session, plugin_name, name)`、`get_session_metas`、`delete_session_meta_key`、`delete_session_meta` | `session-meta` 插件 |
| `ContextAttachmentsService` | `context-attachments` | `context-management-contracts::context` | `register_static_section(name, Arc<StaticAttachmentProvider>)`、`unregister_static_section(handle)`、`register_attachment_serialize_service(AttachmentType, Box<dyn AttachmentSerializeService>)`、`static_attachments(&AttachmentContext)`、`attachment_message(&Attachment)` | `context_assembly` 插件 |
| `SessionPermissionModeSwitchService`（及 `...QueryService`） | `codeagent.permission.session_mode` / `codeagent.permission.session_mode.query` | `permission-contracts` | `set_session_permission_mode(ModeSelection)`、`get_session_permission_mode(session_id)`、`restore_session_permission_mode`、`remove_session_permission_modes` | `permission` 插件 |
| `PermissionApprovalService` | `permission_approval` | `authorization-and-approval-contracts` / `permission-approval` 契约 | `CreateAskRequest`、`AskRequestView`、`ReplyAsk { request_id, command_id, choice: Once\|Always\|Reject, message }` | `permission-approval` 插件 |
| `FeatureFlagSdk` | `codeagent.feature-flags` | `configuration-and-feature-flags-contracts` | `is_on(key)`、`get_feature_value(key, default)`、`eval_feature(key)`、`subscribe()` | `feature-flags` 插件 |
| `SettingsProvider` | `codeagent.settings.provider` | `configuration-and-feature-flags-contracts` | `bind_workspace(WorkspaceBinding)`、`read_config(&BoundWorkspace, Option<ConfigSource>)` | `settings` 插件 |
| `ConfigSchemaRegistry` | `codeagent.settings.registry` | `configuration-and-feature-flags-contracts` | `register_fields(Registration)`（强类型字段注册，不是任意 key/value） | `settings` 插件 |
| `FileStore` | `codeagent.fs` | `fs-contracts` | `write_text(target, content, FsWriteIntent, signal) -> FsWriteOutcome`、`read_text`、`stat`、`resolve` | `fs` 插件 |
| `StorageService` | `codeagent.storage` | `storage-contracts` | `save_file` / `read_file` / `delete_file` / `file_exists`、`append_jsonl` / `read_jsonl` / `flush_jsonl` / `close_jsonl`、`open_database` | `storage` 插件 |

补充说明：

- **`FileStore::write_text` 的原子性由实现内部完成**（同目录临时文件 + 刷盘 + 版本校验 + 原子替换），本插件不自己拼锁与重试；`FsWriteIntent::{CreateIfAbsent, ReplaceIfVersion}` 分别对应"首次建档"与"按版本替换"（`ReplaceIfVersion` 即 `revision` 校验后的原子提交）。
- **`SessionForkService`（`codeagent.context.session-fork`）本期不使用**：`fork_session` 返回 `ForkError::Persistence("session forking is not implemented")`、`list_children` 返回空，且未在 bootstrap 挂载——继承型子代理因此 ⛔ 后置。
- **`Subagent` 端口不是独立服务槽**：它是同 crate 内部模块（合并设计归属 `agent-collaboration`），提供 8 个方法（`dispatch` / `terminate` / `resume_stopped` / `query_recovery_candidates` / `batch_recover` / `get_subagent_result` / `wait_subagents` / `list_subagents`），只由 `Agent` 工具的执行体与 `AgentTeam` 内部调用；团队自己经 `ToolCatalog::register` 注册的工具是 `TeamCreate` / `TeamDelete` / `SendMessage` 三个。
- **降级规则**：`TaskService` 不可用时成员一律走同步 `run_agent`（不登记任务，`task_id = None`）；此时成员结果只能经会话转录查询，`task.*` 事件与 idle 归零通知都不产生。未登记任务不影响名册与状态机。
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
    TS -->|"register / mark_running / progress / finish / stop / get / read_output"| TASKSVC["TaskService<br/>codeagent.execution.task"]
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

**调用链说明**：leader 的工具调用先进入 `ToolRuntimeService`——`prepare` 完成解析、重写、schema 校验与模式判定，再由 `invoke` 走 `tool.execute.before` waterfall、ask 水位、guard 与准入。团队相关工具有两类落点：本插件自己注册 `TeamCreate` / `TeamDelete` / `SendMessage` 三个工具（`ToolCatalog::register`），前两个分别转调 `AgentTeam` 的 `create_team` / `disband_team`（这两个操作无 REST 契约，只经工具暴露）；派生成员复用 **`Agent` 工具**（`ToolDefinition(name="Agent")`，由 subagent 子模块注册）——执行体写在 `ToolDefinition.executor` 内，带团队参数时由同一执行体分流到 `Subagent::dispatch`，后者执行 `create_session(session_id = member_agent_id, parent_session_id = leader_session)` 再 `run_agent`。成员的"一轮工作" = 一次 `run_agent` + `wait_submission`，run settle 后进入 `Idle`（实例保留）；唤醒空闲成员 = 对同一会话再次 `run_agent`，且 `AgentOptions` 必须与首次逐字段一致，否则报 `AgentError::AgentOptionsConflict`；运行中插话 = `run_agent(steer = Some(true))`，在下一轮 `TurnStart` 的 `context/attachments` waterfall 以 `AttachmentType::Steer` 注入。成员执行生命周期由 `TaskService` 承载：`register(ctx, TaskRegistration { 归属、类型、描述、配额 }) -> TaskHandle`，紧接着 `mark_running(handle, RunningResources)` 让任务进入 `Running`；运行中 `progress(handle, TaskProgress)`，收尾 `finish(handle, TaskTerminalResult)` 固定唯一终态与输出引用，终止走 `stop(ctx, TaskId, CancelOrigin)` 并由执行适配器的 `ExecutionHandle` 多态收敛。**前台同步完成 / 是否计数 / 是否主动取消 / 是否恢复**这些标记由 Task 的事件投影生成，团队不构造也不解释。团队自身不发布"成员数"事件，主会话 idle 由 Task 的独立并发计数归零补发 `task.subagent_idle` 决定（按计数版本去重）。事件侧：`team.*` 13 类事件与 `task.*` 事件均经 `PluginRunContext::emit::<E>()` 发出，由 bootstrap 的 `EventMapping` 映射为 SSE——⛔ 当前这 13 类事件既无发射方也无 `EventMapping`，SSE 路由白名单只登记了 `team.member.status.changed`、`team.member.mode.changed`、`team.member.terminated`、`team.deleted` 四个。

**依赖方向约束**：

- 插件之间**没有生产依赖**（由 `scripts/check_plugin_boundaries.py` 门禁）：本插件只依赖本仓契约 crate（`crates/core/contracts/agent-coordination-contracts`）与 `cordis-plugin-sdk`，不依赖任何其它插件的 crate。
- 依赖的唯一形态是**服务槽注入**：`context.get::<S>()` → `ServiceRef<S>`，业务调用走 `call`/`call_async`；不持有上游 `Arc<S>`，不复制上游服务的所有权。
- 上游不反向依赖 team：`TaskService`、`AgentRuntimeService`、`SessionService` 等不知道 team 的存在；team 侧只消费它们的接口，Task 状态机与事件语义由 Task 定义，团队只在档案状态与名册上做投影。
- team 子模块不反向依赖 `agent` / `server` / `tui`：界面与协议适配集中在 `api.rs`，由宿主挂载路由；`AgentTeam` 端口自身（团队管理、消息箱、审批桥接）不经 `ToolRuntimeService`，是服务调用。
- team 与 subagent 是**同 crate 的同级模块**：subagent 子模块注册 `Agent` 工具并提供 `dispatch`，team 只在其上叠加跨轮身份与名册，反过来 subagent 不引用 `team::` 的类型；teammate 派生必须走 `Agent` 工具内嵌的 executor（`ToolCatalog::register`），不另立派生工具。
- 契约归位：**团队契约在本仓** `crates/core/contracts/agent-coordination-contracts`——Service 槽（`AgentCoordinationService`）在 `services.rs`，领域端口（`Subagent`/`AgentTeam` 与 `Identity`/`MemberInfo` 等）在 `subagent/`、`team/` 子模块，任务运行时端口（`TaskRuntimePort`）在 `ports.rs`；**不放外仓**（外仓只能经默认分支 git 依赖引用，worktree 内无法编译验证）。传输 DTO 在 `core-wire`，事件语义在 `core-domain-events`。

---

