# 3.1.6 详细设计 — Agent协同插件 · Agent Team（团队）子模块

> **v2 修订**：本节按仓库当前事实重写。任务契约以《详细设计-内核-执行与调度-Agent协同与Task插件》§2.3.1 / §2.5 / §2.6 / §2.9 为准（早期"后台任务插件"的任务命名不再使用）；团队契约以需求规格 F-TC-01~21 语义为准。旧版中"运行位置探测（tmux/iTerm2 分屏）、心跳文件 + 跨进程文件锁 + 重试退避、身份优先级链（进程内 > 会话级 > 启动参数 > 环境变量）、自建任务运行时、panic 捕获兜底"等表述在 v2 中全部替换：成员存活改为运行时信号 + 内存阶段记录，任务登记改走 `TaskService`，身份改为 `AgentOptions.extras` + session-meta 指针，成员执行形态本期只有 in-process。

> **变更类型**：架构重构 + v2 事实校订——Agent协同插件 Agent Team 子模块 Rust 设计，使用 Rust 语言开发
> **创建日期**：2026-11-24
> **v2 修订日期**：2026-12-07
> **关联文档**：需求规格 `system_spec/内核/执行与调度/Agent协同/系统设计-内核-执行与调度-Agent协同-团队.md`、总体设计（`详细设计-内核-执行与调度-Agent协同插件-总体设计.md`）、任务与协同契约（`function_spec/按分组/Core-Execution/详细设计-内核-执行与调度-Agent协同与Task插件.md`）、工具运行时（`详细设计-内核-工具与扩展-ToolExecutor工具插件.md`）
> **约束**：重构后保持当前已提供的 Agent Team 相关功能语义不变（F-TC-01~21 语义保留，见 §3.1.6.1「2. 实现要点」第 1 条），对外暴露面与需求规格一致
> **文档定位**：本文档是 Agent协同插件 Agent Team 子模块的详细设计，覆盖插件与工程形态、团队档案、成员消息箱、成员身份、成员执行形态、生命周期、存活判定、孤儿回收、审批回流、事件与任务契约；插件总体架构与服务槽清单见总体设计文档。
> **实现状态**：✅ **已交付**（口径见下方「实现状态（2026-12-08）」）。本文 v2 修订期的"⛔ 代码待落地"已过时：团队档案/邮箱/身份/生命周期/关闭/回收/存活判定/审批桥接与四个工具都在本仓落地。任务侧仍以《详细设计-内核-执行与调度-Agent协同与Task插件》§2.3.1 / §2.5 / §2.6 为准，`TaskService` 未落地、由 `TaskRuntimePort` + `DisabledTaskRuntime` 占位。

---

## 实现状态（2026-12-08）

> **已交付**：契约 crate 在本仓 `crates/core/contracts/agent-coordination-contracts`（`team/{type,api}.rs`），
> 插件 crate 在 `crates/core/plugins/execution-and-scheduling/agent-coordination`（`src/team/` 覆盖 archive/mailbox/identity/location/lifecycle/members/liveness/shutdown/approval/recovery/attachments）；
> catalog/SSOT/边界/测试布局/workspace 门禁全绿，`coordination-smoke` 退出码 0，其成员轮次步骤打印 `leader_wakes=<n>`（`≥ 1`）。
> **成员形态**：成员是**非阻塞后台轮次 + `MemberLedger` 台账**——`run_agent` 受理后由插件持有的监控任务 `wait_submission`，结算时写档案 `idle`、写邮箱、按需唤醒 leader；leader 不阻塞在成员第一轮上。
> **唤醒链路已在生产装配里接通**：协调器在 `create_team` 与 `restore_team_context` 之后按团队登记 leader 的冻结 `AgentOptions`（`MemberLifecycle::set_leader_options`，裁决 95），结算因此能真的走到 `run_agent(leader_session, steer = Some(true))`；登记缺失时只记 WARN 并跳过唤醒，汇报留在邮箱里等下一轮。
> 唤醒的**团队与 leader 会话都由档案回答**（裁决 96）：`wake_leader` 拿团队名读 `TeamArchive → leader_session`，档案没记录 leader 会话时跳过并记一条 WARN。`codeagent.team`/`membership` 指针**只服务成员身份**（成员会话反查、投递归属与审批绑定），唤醒路径不读它——leader 是主会话本身，宿主不需要先写一条本不必要的身份事实，集成用例与冒烟都只依赖档案。
> **未落地**（保留原文设计，只加状态标注）：5 个团队 REST、13 类 `team.*` 事件与 SSE 映射、真实 `TaskService` 集成、继承型 fork、tmux/iTerm2 分屏、工作副本隔离、附件瀑布 Mapper；逐项见 §3.1.6.10「8. 待落地清单」与实现设计 `docs/superpowers/specs/2026-12-07-agent-coordination-plugin-design.md` §3。

---

## 3.1.6.1 方案概述

> **架构标注**：任务能力来自 **`TaskService`**（服务名 `codeagent.execution.task`，Task 插件；契约已合入设计、代码待落地），Teams 经它登记/推进/终态/读取/停止并复用 `task.*` 事件投影，自身不持有任务运行时，也不定义第二套任务模型。工具调用一律走 `ToolRuntimeService`（注册 **`Agent` 工具**——`ToolDefinition(name="Agent")`，由同 crate 的 `subagent` 子模块注册——**执行体写在定义内**（`ToolDefinition.executor`），并参与 `tool.execute.before` / `tool.execute.ask`；带团队参数的调用由该执行体内部分流，执行体内部调 `Subagent::dispatch`）；成员运行一律走 `AgentRuntimeService`（`run_agent` / `wait_submission` / `status` / `abort` / `dispose`）；会话与身份指针走 `SessionService`、`SessionMetaService`；leader 注入与邮箱排空走 `ContextAttachmentsService`；成员权限模式走 `SessionPermissionModeSwitchService`；高危操作审批走 `ApprovalReplyPort`（宿主适配 `permission-approval`）；配置走 `FeatureFlagSdk` / `SettingsProvider` / `ConfigSchemaRegistry`；团队档案与消息箱落盘走 `FileSystemService` / `StorageService`。子模块不新增长期存活的后台线程，也不自建事件通道。

**上游服务槽（唯一合法的依赖形态）**

调用约定：`context.get::<S>()` 得到 `ServiceRef<S>`，再用 `service.call(|s, _| ...)` 或 `service.call_async(|s, _| async { ... })`；禁止 `lookup_service` / `try_service` / `peek_service`。插件之间不得有生产依赖（`scripts/check_plugin_boundaries.py`），契约只来自本仓 `crates/core/contracts/agent-coordination-contracts`（以及 `core-contracts` 等基础 crate）与 `cordis-plugin-sdk`。

| 服务（类型） | `Service::NAME` | 本模块用到的方法 | 状态 |
|---|---|---|---|
| `TaskService` | `codeagent.execution.task` | `register(ctx, TaskRegistration, QuotaReservation?) -> TaskHandle`、`mark_running(handle, RunningResources)`、`progress(handle, TaskProgress)`、`finish(handle, TaskTerminalResult)`、`stop(ctx, TaskId, CancelOrigin)`、`get(ctx, TaskId)`、`read_output(ctx, TaskId, OutputReadOptions)`、`promote_to_background(ctx, handle)` | 🟡 契约已合入设计，代码待落地 |
| `ExecutionHandle`（Task 登记的执行句柄，非独立服务） | — | `request_stop(CancelOrigin)`、`wait_stopped(Deadline)`、`force_stop(Deadline)` | 🟡 |
| `AgentCoordinationService`（本插件发布的服务槽，持 `subagent` + `team` 两个端口） | `codeagent.agent.coordination` | 团队端口 13 个方法，见 §3.1.6.4 §2.2 | ✅ 已发布 |
| `Subagent` 端口（同插件实现） | —（不单独发布服务槽） | `dispatch` / `terminate` / `resume_stopped` / `query_recovery_candidates` / `batch_recover` / `get_subagent_result` / `wait_subagents` / `list_subagents`（8 方法） | ✅ 已发布 |
| `ToolRuntimeService` | `codeagent.tool.runtime` | `register` / `unregister` / `schemas` / `lookup`（`ToolCatalog`）、`prepare` / `execution_mode` / `invoke` / `reject`（`ToolGateway`）、`register_guard` / `register_before` / `register_after` / `register_ask` / `register_rewrite` | ✅ |
| `AgentRuntimeService` | `agent_runtime` | `run_agent(RunAgentRequest)`、`wait_submission(session_id, submission_id)`、`status(&SessionId)`、`list()`、`abort(&SessionId)`、`dispose(&SessionId)`、`lifecycle()` | ✅ |
| `SessionService` | `codeagent.context.session` | `create_session(CreateSessionParams)`、`open_session`、`close_session`、`get_session_messages`、`append_message`、`list_sessions`、`get_session` | ✅ |
| `SessionMetaService` | `codeagent.context.session-meta` | `set_session_meta`、`get_session_meta(session, plugin_name, name)`、`get_session_metas`、`delete_session_meta_key` / `delete_session_meta`（写要求会话 Active，否则 `MetaError::NotActive`） | ✅ |
| `SessionForkService` | `codeagent.context.session-fork` | `fork_session`、`list_children` | ⛔ 桩：返回 `ForkError::Persistence("session forking is not implemented")` / 空列表，且未在 bootstrap 挂载 |
| `ContextAttachmentsService`（插件 `context_assembly`） | `context-attachments` | `register_static_section` / `unregister_static_section`、`register_attachment_serialize_service`、`static_attachments`、`attachment_message` | ✅ |
| `SessionPermissionModeSwitchService` / `…QueryService` | `codeagent.permission.session_mode` / `codeagent.permission.session_mode.query` | `set_session_permission_mode(ModeSelection)`、`get_session_permission_mode(session_id)`、`restore_session_permission_mode`、`remove_session_permission_modes` | ✅ |
| `PermissionApprovalService` | `permission_approval` | `CreateAskRequest`、`AskRequestView`、`ReplyAsk{request_id, command_id, choice}` | ✅ |
| `FeatureFlagSdk` | `codeagent.feature-flags` | `is_on(key)`、`get_feature_value(key, default)`、`eval_feature(key)`、`subscribe()` | ✅ |
| `SettingsProvider` | `codeagent.settings.provider` | `bind_workspace(WorkspaceBinding)`、`read_config(&BoundWorkspace, Option<ConfigSource>)` | ✅ |
| `ConfigSchemaRegistry` | `codeagent.settings.registry` | `register_fields(Registration)`（强类型字段注册） | ✅ |
| `FileStore`（插件 `fs`） | `codeagent.fs` | `write_text(target, content, FsWriteIntent, signal)`、`read_text`、`stat`、`resolve` | ✅ |
| `StorageService`（插件 `storage`） | `codeagent.storage` | `save_file` / `read_file` / `delete_file` / `file_exists`、`append_jsonl` / `read_jsonl` / `flush_jsonl` / `close_jsonl`、`open_database` | ✅ |

### 1. 整体实现策略

> **实现状态**：✅ 本节描述的能力已在 `agent_coordination` 插件的 `team/` 子模块落地（档案/邮箱/身份/位置/生命周期/成员台账/存活/关闭/审批/回收/附件静态段）。**未落地**的只有：5 个团队 REST、13 类 `team.*` 事件与 SSE 映射、真实 `TaskService` 集成、继承型 fork、tmux/iTerm2 分屏、工作副本隔离、附件瀑布 Mapper。

本子模块负责内核执行与调度层中"有身份的长期多智能体协作"能力——团队档案（磁盘事实源）+ 成员消息箱（通信）+ 成员身份（隔离）+ 成员生命周期/存活判定/回收 + 协商关闭与强制终止 + 高危操作委托审批。落点是 `agent_coordination` 插件 crate 内的 `team/` 子模块，与 `subagent/` 子模块并列；对齐合并设计时该 crate 归入 Collaboration 插件（`codeagent.execution.collaboration`，包 `agent-collaboration`）承载 Team 部分，任务侧由 Task 插件（`codeagent.execution.task`，包 `agent-task`）独立发布 `TaskService`。

1. **插件目录与包名**：交付形态是**单个 crate**——`crates/core/plugins/execution-and-scheduling/agent-coordination/`（目录名用**连字符**），包名 `codeagent-plugin-agent-coordination`，`package.metadata.codeagent` 声明 `domain = "execution-and-scheduling"`、`plugin_id = "agent_coordination"`、`logical_plugins = ["agent_coordination"]`；`contracts/core-plugins.json` 已从预留改为 `delivery: "mvp"`、`package: "codeagent-plugin-agent-coordination"`，**不再**生成 `ReservedPortContract`（预留期的 `codeagent.agent.coordination.v0` 已作废）。入口固定为 `src/plugin.rs`（Cordis 适配：`Factory`/`Activation`、`prepare`/`inject`/`apply`、`context.provide`、`context.defer` 注销），另有 `src/plugin/factory.rs`、`src/descriptor.rs`（`core_plugin_catalog::find("agent_coordination")`）与 `src/lib.rs` 重新导出。**不拆成 `agent-task` / `agent-collaboration` 两个包**：单 crate 由"一个 plugin 一个 directory"的 catalog 规则、边界门禁与 SSOT 门禁共同决定；合并设计的两包形态是目标态，本轮不采用。
2. **发布服务槽**：本插件只发布一个服务槽 `AgentCoordinationService`（`Service::NAME = "codeagent.agent.coordination"`，**没有 `.v0` 后缀**），它只持两个领域端口 `subagent: Arc<dyn Subagent>` 与 `team: Arc<dyn AgentTeam>`；`TaskService`（`codeagent.execution.task`）不在本插件，仍归 Task 插件（未落地）。团队端口的方法名以契约 crate 为准（13 个，见 §3.1.6.4 §2.2）：`create_team` / `disband_team` / `create_member` / `send_message` / `shutdown_member` / `terminate_member` / `list_teams` / `set_member_modes` / `get_member_detail` / `resolve_identity` / `restore_team_context` / `cleanup_orphan_teams` / `check_heartbeat`（合并设计的 `disband_team`/`create_member`/`get_member_detail`/`shutdown_member` 旧命名不再使用）。`team/` 与 `subagent/` 在**同一个 crate** 内：成员 = 普通子代理 + 跨轮团队身份，二者共用同一个 **`Agent` 工具**（`ToolDefinition(name="Agent")`，执行体在插件内），带团队参数时在执行体内分流为成员派发——拆成两个 crate 会迫使 `team/` 通过服务槽反向调用同插件的 `subagent/`，既违反"插件内不得自建服务回环"也丢失类型化 `DispatchInput`。
3. **任务登记走 `TaskService`**：成员派发时 `register(ctx, TaskRegistration, QuotaReservation?) -> TaskHandle`，登记内容含归属（`root_session_id` / `owner_session_id` / `parent_session_id` / `branch_id`）、`kind = local_agent`（队友与子代理同型，工作流为 `local_workflow`）、描述与保留策略；`TaskHandle` 携带 `TaskId` 与 `attempt`，`TaskId` 全局唯一（按类型前缀 + 随机标识生成），子代理的 `TaskId` 等同于 `AgentId`。登记成功后立刻 `mark_running(handle, RunningResources)`（隔离资源尚待启动的成员允许短暂停在 `Pending`），运行中 `progress(handle, TaskProgress)`，终态 `finish(handle, TaskTerminalResult)`，读输出 `read_output(ctx, TaskId, OutputReadOptions)`。**状态机为 `Pending → Running → Completed | Failed | Stopped`**；`Stalled` 仅用于后台化工具（无活动约 30 分钟进入、恢复活动回 `Running`），成员不使用。配额用 `QuotaReservation` 按根会话原子预留（会话派发默认 10、嵌套深度默认 5），不再由团队自建槽位计数。清理交给宿主与 `TaskSupervisor`：父代理执行结束清理其命令与前台子代理、会话关闭撤销派发、回退按父会话/分支取消、进程退役按类型移交或回收；团队不自己扫描或重建任务，恢复候选只经 `Subagent::query_recovery_candidates` / `recover` 取得。降级规则（代码待落地期间）：任务不可用 → 成员按同步方式执行；不登记任务 → 只保留会话转录可查，不产生 `task.*` 事件与并发计数。
4. **依赖只能经服务槽**：任何跨插件能力都只能经 §3.1.6.1 上游服务槽表取得，通过 `ServiceRef` 的 `call` / `call_async` 调用；不持有上游插件的具体类型，不 import 上游插件 crate，不做全局单例。`TaskService` 与本模块是单向依赖：`TaskService` 不反向依赖团队；终止走 `ExecutionHandle`（`request_stop` / `wait_stopped` / `force_stop`）多态分发。
5. **隔离三层**：① 会话级——按 `session_id` 隔离内存态（档案缓存、邮箱视图、成员身份反查、审批等待、识别色分配），单会话至多一支队伍，多团队按会话命名空间互不可见、不支持跨团队通信；团队档案按工作区与会话隔离（`TeamManifest` 带 `team_id` 与 `leader_id`）。② 团队级（磁盘目录级）——`{config_home}/teams/<teamName>/` 是硬隔离边界，团队与成员名先规整、冲突时生成唯一名；该目录已在 `permission` 插件的系统白名单 `SystemWhitelistEntry::TeamsDir` 中放行。成员工作副本（worktree）当前是 ⛔ 桩（"not implemented"），因此本期没有项目级工作副本隔离，成员与 leader 共用同一 cwd。③ 进程级——8 色调色板常量、失联阈值表、feature flag 快照只读；不跨进程共享可变状态，也不依赖进程内全局锁。
6. **持久化**：① 团队档案 `TeamManifest`（`{config_home}/teams/<teamName>/team.json`）：`team_id`、名称、描述、创建时间、`leader_id`、leader 会话、允许路径、隐藏页、`revision`、成员表（成员含 ID、名称、类型、成员 `agent_id`、后端/页标识、cwd、worktree、初始任务、模型、颜色、订阅、先出计划、状态、权限模式）。写入方式：临时文件与目标文件同目录、刷盘、校验 `revision` 后原子替换；读失败或档案损坏**保留原件**并报诊断，不覆盖写。② 成员消息箱 `TeamMessage`：每收件人独立持久邮箱（`{config_home}/teams/<teamName>/mailbox/<recipient>/<sender>.jsonl`，**每个 (发送者, 收件人) 一个文件、单写者**），保存存储序号 `seq`、`messageId`、发送者、时间、正文、摘要、颜色；协议消息另带 `requestId`、类别、`expiresAt`。已读状态由**收件人游标**维护（session-meta 或 `_cursor.json`，见 §3.1.6.5-4），不写进发送者的分片，已读项不重新出现。③ 成员归属指针：session-meta `(plugin_name="codeagent.team", name="membership")`，值 `{ team_id, team_name, member_id, member_name, color, role }`，随会话转录恢复、跨进程可读。④ 任务输出由 `TaskService` 的 `OutputRef` 管理（普通任务按会话目录逐任务追加写、子代理引用独立会话记录；内部是受控引用，对外经适配器投影为 `output_file`），团队只保存 `task_id` 关联。
7. **可靠性**：panic 不在本模块捕获——统一在 agent-runtime 的 worker 边界收敛为 `AgentError::WorkerFaulted` / `InstanceFaulted`，本模块只负责把这些错误按成员维度上报并收敛名册；不使用 `unsafe`（除必要的系统调用，且需注释论证）。事件发布失败只记日志、不阻塞主流程，界面靠查询接口恢复。锁只用 `std::sync` 原语，且只保护进程内短临界区，不跨 await 持有；超时计时用单调时钟。

### 2. 实现要点

> **实现状态**：✅ 下列 10 条即实际实现口径；第 2 条给出逐项落地状态，凡标 ⛔/🟡 的能力一律不得在别处写成现有能力。

1. **功能等价迁移（保留 F-TC-01~21 语义）**：迁移以需求规格行为为准，但**实现口径按 v2 事实重写**，不照搬旧方案的机制。对照如下：

| 需求规格语义（F-TC 族） | v2 实现口径 |
|---|---|
| 团队档案是"成员是否在册"的唯一事实源 | `TeamManifest` + 原子替换 + `revision` 版本校验 + 读失败保留原件；容器内缓存只做加速 |
| 成员消息箱 13 类结构化协议消息 | 每 (发送者, 收件人) 一个 `.jsonl`，单写者；协议消息按第 4 条分流 |
| 身份优先级链（进程内 > 会话级 > 启动参数 > 环境变量） | 成员身份 = `AgentOptions.extras` 冻结快照 + session-meta `membership` 指针 + 团队档案，无优先级链 |
| 运行位置 auto/tmux/in-process 降级 | 本期恒 in-process；分屏 ⛔ 后置（见第 6 条） |
| 每 15 秒心跳 + 分级阈值（60/300/600/60/30 秒 + 30 秒缓冲） | 运行时信号 + 内存阶段记录（见第 7 条），不落心跳文件、不加文件锁 |
| 成员三态（running / idle / shutdown_requested） | 与 wire 枚举一致；档案状态与 Task 执行状态**独立** |
| 协商关闭 + 超时强杀兜底 | `shutdown_member` 发 `close_request` → 成员模型决定 → 等当前轮自然 settle → `abort`/`dispose` → `stop(ctx, TaskId, CancelOrigin)` |
| 孤儿回收三时机 + 四条件 | 见第 8 条（四条件 Rust 化） |
| 5 个 V2 接口、13 类 SSE 事件 | 契约已在 `core-wire` / `core-openapi` 定义，⛔ 无发射方、无路由（见第 10 条） |
| 高危操作委托 leader 审批 | 复用 `tool.execute.before` / `tool.execute.ask` + `PermissionApprovalService`，不自建判定链（见第 9 条） |
| 团队成员不得再创建成员（花名册扁平） | 成员的工具策略 `tool_policy` 不授予 `Agent` 工具的团队参数分支（即不进 `Subagent::dispatch` 的团队分流）；普通子代理不受限 |

2. **实现状态总表**（Team 侧已交付，Task 侧仍待落地；逐条状态见下表，服务槽状态列见 §3.1.6.11）：

| 能力 | 状态 |
|---|---|
| `TaskService`（`codeagent.execution.task`）+ `ExecutionHandle` | 🟡 契约已合入设计，代码待落地；本插件按 `TaskRuntimePort` + `DisabledTaskRuntime` 降级 |
| Team 子模块（含 in-process 成员、成员台账） | ✅ 已落地（catalog `delivery: "mvp"`，服务槽 `codeagent.agent.coordination`） |
| tmux / iTerm2 分屏成员 | ⛔ 后置：需独立进程 + IPC 桥 + 跨进程租约；当前 `run_agent` 只能驱动本进程实例 |
| `fork_session`（继承型子代理） | ⛔ 桩：返回 `ForkError::Persistence`，且未挂载 |
| `list_children` | ⛔ 桩：返回空，不可作为"扫子会话"的依据 |
| `session-worktree`（成员工作副本） | ⛔ 桩："not implemented"；成员与 leader 共用 cwd |
| 工具运行时、agent-runtime v2、会话、权限、审批、附件、特性开关 | ✅ 已落地 |
| 团队 13 类事件、5 个 REST、`task.*` 事件投影 | ⛔ 事件无发射方/无 `EventMapping`；REST 无路由 |

3. **成员执行形态**：本期唯一形态是 in-process——成员是同进程内由 `AgentRuntimeService::run_agent` 驱动的实例。派生链路固定为：模型调用 **`Agent` 工具** → 其执行体（`ToolDefinition.executor`）内识别团队参数 → `Subagent::dispatch` → `TaskService.register` + `create_session` + `run_agent`。**成员的执行生命周期（创建到退出）= 多个工作轮次**，每个工作轮次 = 一次 `run_agent` + `wait_submission`；run settle 后成员进入 `idle`（档案状态），若该成员仍有活动 Task，`Task` 仍处 `Running`——两者独立。会话 ID 就是成员的 `agent_id`（`create_session(session_id=member_agent_id, parent_session_id=leader_session)`），`AgentOptions` 必须与首次逐字段一致（含 `extras`、`source`），否则 `AgentError::AgentOptionsConflict`，因此改身份必须先 `dispose` 再重建；唤醒 = 对同一会话再次 `run_agent`；运行中插话 = `run_agent(steer = Some(true))`，在下一轮 `TurnStart` 的 `context/attachments` waterfall 以 `AttachmentType::Steer` 注入（只注入 `prompt.text`）。取消是 Run 级，`abort(session_id)` 不结算排队输入；`dispose(session_id)` 把排队输入结算为 `NotProcessed(Closing)`。实例不自动回收，终态后必须显式 `dispose`。
4. **13 类结构化消息收敛**：消息箱协议仍是 13 类，但"由谁处理"按现有服务收敛：**8 类系统消息由协议处理器消费**（权限请求与响应、沙箱权限请求与响应、计划审批响应、关闭批准、规则更新、模式切换请求），**5 类交模型处理**（空闲汇报、计划审批请求、关闭请求、关闭拒绝、任务分派），未知类别按非特权纯文本处理。系统类落点：

| 类别 | 处理方（v2） |
|---|---|
| 授权请求 / 授权响应 | `tool.execute.ask` waterfall → `PermissionApprovalService`（`CreateAskRequest` / `ReplyAsk`）；团队的 `team.permission_request` / `team.permission_response` 仅作展示意图，⛔ 无发射方 |
| 执行环境（沙箱）授权请求 / 响应 | 同上 + 路径安全判定；`team.sandbox.permission.request` / `…response` ⛔ 无发射方 |
| 规则更新 | 权限侧 `AlwaysAuthorizationPlan` 效果处理器 `settings_rule_grant`（写 `LocalSettings/{tool}` 规则并热刷新）或 `mode_grant`（切会话模式） |
| 模式切换请求 | `SessionPermissionModeSwitchService::set_session_permission_mode(ModeSelection)`，变更发 `permission.mode_changed` |
| 计划审批响应 | 本期无承载服务（不冒充审批代理），✅ 由模型判断处理；若需系统化结论为"待落地" |
| 关闭批准 / 关闭拒绝 / 关闭请求 | 团队内部协议：`shutdown_member` 写请求，成员模型决定接受/拒绝（拒绝必须给原因，若被系统吞掉 leader 无从得知） |

成员空闲时的处理顺序固定为：**用户插话 → 整体终止 → 成员终止 → 退出请求 → 计划审批结论 → 未读来信（leader 优先，同优先级按顺序）→ 自主领任务 → 等待**。投递由团队侧选择下一条消息，**Runtime 队列是 FIFO、无优先级**；仅符合规格的普通汇报在 leader 没有运行中工作时触发唤醒（摘要约 120 字符），执行中的来信留到后续处理。审批/退出答复按请求 ID、发送者、目标和有效期匹配，首个有效答复生效；计划只能由 leader 审批。
5. **身份落点**：成员身份一次性冻结进 `AgentOptions.extras`（`BTreeMap<String, Value>`，键带命名空间前缀）：`codeagent.team.name`、`codeagent.team.member`、`codeagent.team.color`、`codeagent.team.role`；`AgentOptions { agent_id = member_agent_id, parent_agent_id = leader_agent_id, agent_name = member_name, agent_type = "teammate", source = "team" }`。`extras` 参与实例复用比较，因此身份字段在成员存活期内不可变。跨进程/跨恢复的只读副本由 session-meta `(plugin_name="codeagent.team", name="membership")` 提供；运行时反查时注意 `AttachmentContext` 里**没有** `agent_id`，必须由 session-meta / 团队档案自行反查。`ToolExecuteAskAgent { id, name, color }`（id 约定 `workerName@teamName`）已在审批链落点。
6. **auto / tmux / in-process 降级**：本期 `auto` 恒命中 in-process——分屏后端不存在，**不做环境探测、不置会话级降级标记**；显式指定 `tmux` / `iterm2` 直接返回可操作错误（安装与前置说明），绝不静默改走 in-process。`--agent-teams` / `CODEAGENT3_EXPERIMENTAL_AGENT_TEAMS` 任一开启即启用团队能力（默认关闭）。分屏形态 ⛔ 后置，原因是 `run_agent` 只能驱动本进程实例：跨进程成员既无法被 `run_agent` 创建，也无法被 `abort`/`dispose`/`status` 观察，必须先有独立进程 + IPC 桥 + 跨进程租约，才能谈分屏。
7. **存活判定（运行时信号 + 内存阶段记录，不落心跳文件）**：规格保留"**每 15 秒更新心跳与迭代进度**"，失联阈值 生成/查询/工具/空闲/退出 = **60/300/600/60/30 秒**，超阈值后再给 **30 秒缓冲**，收到新响应或有进展即取消处置，明确崩溃立即收场，计时用**单调时钟**，重启后首次观测先记基线。实现口径：本期 in-process 由 `MemberSupervisor` / `TeamBackend` 以**内存阶段记录**维护，数据来源是 `AgentRuntimeService::status(member_session)`（`agent_state.status` / `loop_status` / `agent_status`）、`session.state_changed` / `session.idle` / `session.completed` / `session.error`、`agent-runtime/loop-stage`（`TurnStart` / `TurnEnd` / `After{tool_call_count}`）；leader 端 15 秒／30 秒巡检读同一份内存投影。**不写心跳文件、不加文件锁**；分屏后端后置后才引入"每成员一个租约文件、单写者、原子替换、含 seq/TTL/pid"。

| phase | 推导条件 | 阈值 | 缓冲 |
|---|---|---|---|
| `spawning` | 已建会话但未 `Running` | 60s | 30s |
| `querying` | `Busy` + 最近一次 `Before(ModelRequest)` | 300s | 30s |
| `tool_running` | `Busy` + `After(ModelRequest){tool_call_count>0}` 之后尚无 `TurnEnd` | 600s | 30s |
| `idle` | `Idle` 且无活动 Run | 60s | 30s |
| `terminating` | 已发 stop / abort 未 settle | 30s | 30s |
| `crashed` | `session.error` 或 `InstanceFaulted` | 0s（立即） | — |

判死动作固定为 `abort(member_session)` → `dispose(member_session)` → `stop(ctx, TaskId, CancelOrigin)` → 名册 / 上下文附件 / 任务三处收敛 → 发 `team.member.terminated`。**禁止**用心跳文件作为第二事实源（文件缺失但 Run 活着、进程崩了留过期文件，都会与 `status()` 打架）。
8. **孤儿回收（四条件 Rust 化）**：三时机——会话退出（宿主清理收尾本会话登记团队）、用户主动解散（`disband_team`）、下次启动（扫 `{config_home}/teams`）。四条**同时**成立才回收：① 档案可解析（`serde_json::from_str` 成功；解析失败只记录，不删、不覆盖）；② 不属于当前会话；③ 无活跃成员——in-process 下为 `AgentRuntimeService::status(member_agent_id)` 不为 `Busy`/`Running` 且该成员无活动 Task（分屏形态为"无活跃分屏成员"）；④ 超保留期（默认 7 天，`CODEAGENT_CLEANUP_ORPHANED_TEAMS_DAYS` 只接受正数）。回收顺序：先处理已登记工作树（`session-worktree` 当前 ⛔ 桩，跳过并记录待处理）→ 清团队目录 → 任务记录默认按 30 天保留策略归档或删除；回收须核验目录归属、后端存活与有效变更，无法确认时记录待处理并独立处理其他队伍。**宁可留下残留，也不得误删仍在使用的团队**。`CODEAGENT_CLEANUP_ORPHANED_TEAMS_DISABLED`（禁用值 `1`）保留为兼容契约，标注"当前未读取"。
9. **权限逐次判定**：成员**每个**工具调用都走 `ToolRuntimeService` 管线，不做成员级缓存、不自建判定链。判定入口是 `tool.execute.before` waterfall（`PreToolDecision::{Allow, Deny{reason}, Ask{reason}}`），guard 走 `tool.execute.guard`（只有 `Allow`/`Deny`，不能 `Ask`），`Ask` 经 `tool.execute.ask` single-claim waterfall 转 `PermissionApprovalService`；`PermissionApproval` 发 `permission.asked` SSE，回填走 `POST /api/v{1,2}/permission/{requestID}/reply`，choice 为 `Once | Always | Reject`，**无应答按拒绝**（`Pending → Unavailable → Deny`）。成员按 leader 模式、路径白名单与团队授权裁剪能力；强制计划时只授予规划能力，批准与计划版本绑定，批准后按真实权限模式重新装配。请求经 leader 路由，界面可见成员名与颜色；单次允许、持久同类规则、拒绝、无答复各自记审计，后两类向成员返回拒绝。调用者身份由 Loop 用 `(agent_context.agent_id, session_id)` 铸造的 `TrustedCaller` 提供，白/黑名单来自 `AgentOptions.tool_policy`。已知缺口：`handle_tool_execute_ask` 的 `tool_request()` 当前写死 `agent: None`，需由 ask 发起侧用 `TrustedCaller.agent_id` 解析填充（待修），否则 `PendingPermission.agent_id/agent_name/agent_color` 为空，界面无法标注成员。
10. **事件、REST 与任务契约**：Task 与子代理维持 `task.started`、`task.progress`、`task.notification`、`task.subagent_idle`、`message.part.delta` 的原字段与触发语义；`task.notification` 对外发送 `completed/failed/stopped`，读取端兼容已有 `aborted`，`sessionID` / `task_id` / `output_file` / `foreground` / `cancelled` 由兼容映射生成。终态事件与给模型的收件分开投递，outbox 用 `(task_id, attempt, event_kind, destination)` 去重并按目标顺序发送；父会话收件在同一键上原子写入，注入前再确认父级存在、分支有效且未被回退或同步消费；每轮按 5 条及约 32,000 字符取通知，硬封顶 200 条及 160,000 字符；通知摘要默认保尾 8,000 字符、上限 32,000，空内容标"无输出"。事件投影标记（前台同步完成／是否计数／是否主动取消／是否恢复）由 Task 事件投影生成，**不是一个可构造的结构体**。后台普通子代理计入直接父级活动数，首个归零变化发布 `task.subagent_idle`。团队事件共 13 类（`core-wire::events::team`）：`team.member.mode.changed`、`team.member.status.changed`、`team.member.terminated`、`team.deleted`、`team.inbox.message`、`team.permission_request`、`team.permission_response`、`team.plan_approval_request`、`team.plan_approval_response`、`team.permission_update`、`team.mode_set_request`、`team.sandbox.permission.request`、`team.sandbox.permission.response`（注意 `team.permission_request` 用下划线、`team.sandbox.permission.request` 用点号），以档案 `revision` 或 `messageId` 关联去重，事件缺失时从档案或邮箱重读；退出原因保持正常退出／被强制终止／团队解散三种。发射路径是 Cordis 事件 `PluginRunContext::emit::<E>()` + bootstrap `EventMapping` 映射为 SSE，**不引入事件总线 trait**。落地前置：13 类事件当前无发射方、bootstrap 无 `EventMapping`，SSE 路由白名单只登记了 4 个（`team.member.status.changed` / `team.member.mode.changed` / `team.member.terminated` / `team.deleted`），其余 9 个需补。REST 共 5 个（`team.list`、`team.set_member_modes`、`team.member.shutdown`、`team.member.terminate`、`team.sendMessage`），其中退出请求确认与真正退出结果分别返回；`create_team`、`disband_team`、`get_member_detail` **没有 REST 契约**，只经工具（`TeamCreate` / `TeamDelete`）或 `AgentTeam` 端口内部调用；`team.list` 返回裸数组且无 leader 字段。Hook 侧：`SubagentStart` / `SubagentStop` 在成员启动与终止时 emit，一轮工作结束转 idle 时 emit `TeammateIdle`（该 Hook 已注册但 ⛔ 目前无生产者）。附件侧：`AttachmentType::TeammateMailbox`、`TeamContext`、`TeammateHeartbeatStatus` 已存在（**没有** shutdown_batch），邮箱排空走 `context/attachments` waterfall，常驻上下文走 `register_static_section`；未 `register_attachment_serialize_service` 的类型写会话会报 `SessionWriteError::SerializationFailed`。

---

## 3.1.6.2 关键技术选型

> **实现状态**：✅ 选型已落地（下表 6 项均为仓库既有基础依赖）；本模块**不新增任何第三方依赖**，上游能力全部经服务槽消费（`TaskService` / `AgentRuntimeService` / `ToolRuntimeService` 等，见 §3.1.6.1 服务槽表）。

### 1. 选型清单

| 组件/依赖名称 | 版本 | 类型 | 用途 | 引入原因 | 替代方案 | 许可证 | 备注 |
|---|---|---|---|---|---|---|---|
| tokio | 1.x | 开源库 | 异步运行时 | 成员 `run_agent` / `wait_submission` 的异步驱动、关闭协商等待与解散轮询、15s 心跳与阶段超时定时器 | async-std / smol | MIT | 不加跨语言构建，不自建 runtime；与 workspace 版本对齐 |
| serde / serde_json | 1.x | 开源库 | 序列化/反序列化 | `TeamManifest` / `TeamMessage` 读写、13 类协议消息、事件与 REST 出入参（`core-wire` 统一 `#[serde(deny_unknown_fields)]`） | 手写 JSON 解析 | MIT/Apache-2.0 | 字段名 snake_case，会话 ID 例外为 `sessionID` |
| thiserror | 2.x | 开源库 | 错误类型定义 | 定义本模块错误枚举（团队已存在 / 能力关闭 / 邮箱写入失败 / 成员不存在等），对外只暴露结构化错误 | 通用错误上下文库 / 手写 `Display`+`Error` | MIT/Apache-2.0 | 对外错误必须结构化，供 HTTP 状态码映射 |
| chrono | 0.4 | 开源库 | 时间戳 | 档案创建时间、`team.inbox.message` 的 `timestamp`、审批 `expiresAt`、保留期计算 | `std::time::SystemTime` + 手写格式化 | MIT/Apache-2.0 | 需要 RFC 3339 字符串输出；**超时计时另用单调时钟** |
| tracing | 0.1 | 开源库 | 日志追踪 | `team.approval` / `team.member_exit` / `team.mode_change` / `subagent.dispatch` 等结构化日志点 | log / slog | MIT | 正文固定一句话，变化值放属性；禁止写入提示词、消息正文、审批参数、文件内容、本机绝对路径 |
| uuid | 1.x | 开源库 | 唯一标识 | 成员 `agent_id` / 会话 ID（`CreateSessionParams.session_id` 必须是 UUID 形状）、审批 correlation 标识 | 自增 + 时间戳拼接 | MIT/Apache-2.0 | 与 `SessionId` 形状约束一致；`TaskId` 由 `TaskService` 生成，不在此列 |

#### 1.1 已移除的依赖与理由

旧版选型清单中的 5 个库在本期**全部删除**，理由是它们所解决的问题在 v2 中已不存在或不成立：

| 旧用途 | 为什么不再需要 |
|---|---|
| 跨进程文件锁（团队档案并发读改写） | 不需要文件锁。团队档案是单写者文件：写方只有持有该团队内存态的插件实例，落盘统一走 `FileStore::write_text`（`FsWriteIntent::ReplaceIfVersion` 内部即"临时文件 + fsync + rename"，原子替换）并校验 `revision`，读方永远读不到半截内容；读失败或损坏保留原件。跨进程并发写同一档案的场景本期不存在（分屏成员 ⛔ 后置）；后置之后也设计为"每成员一个租约文件、只有成员自己写"，单写者 ⇒ 仍不需要文件锁 |
| 邮箱并发写重试 + 退避 | 不需要。邮箱已改为**每个 (发送者, 收件人) 一个 `.jsonl`、单写者**，多写者写同一文件被设计禁止；读方按目录扫描 + 只读尾部，写入原子替换或 `append_jsonl` |
| 第三方读写锁/互斥量库 | 不需要。本模块的进程内共享态只有会话级档案缓存与邮箱视图，临界区短且不跨 await，`std::sync::{RwLock, Mutex}` 足够；`std` 原语无额外依赖、无许可证评审，且"中毒"语义在 panic 已由 worker 边界收敛的前提下不需要额外包装 |
| 路径 canonical 化库 | 不需要。路径解析统一走 `FileStore::resolve` / `stat`，团队目录直接由 `{config_home}/teams` 拼接，不做自定义 canonical 化；需要归一化的场景由 `fs` 插件承担 |
| 正则匹配库 | 不需要。本模块没有正则需求：路径白名单由 `permission` 插件的系统白名单与路径安全判定负责，消息摘要截断按字符边界截取即可 |
| 通用错误上下文库 | 不需要。跨插件错误以契约错误枚举传播（`AgentError` / `ForkError` / `SessionError`），本模块对外只暴露 `thiserror` 派生的结构化枚举；引入两套错误类型会让 HTTP 状态码映射变模糊 |

> 说明：本模块**不引入 panic 捕获**（panic 由 agent-runtime 的 worker 边界收敛为 `AgentError::WorkerFaulted` / `InstanceFaulted`），因此也不需要"错误上下文库 + 捕获宏"这一组合。

### 2. 选型对比说明

#### 2.1 异步运行时选型对比

| 对比维度 | tokio | async-std | smol |
|---|---|---|---|
| 生态完善度 | 最完善 | 中 | 低 |
| 与 workspace 依赖一致 | 是（`AgentRuntimeService` / `ToolRuntimeService` 同栈） | 否 | 否 |
| 关闭协商等待 | `tokio::sync` 通道（`wait_submission` 已提供） | 有 | 有 |
| 15s 心跳与阶段超时定时器 | `tokio::time::interval` / `timeout` | 有 | 有 |
| 解散团队轮询（最长 10s，每 500ms 一轮） | `tokio::time::sleep` + 循环 | 有 | 有 |
| 结论 | **选用** | 不选用 | 不选用 |

#### 2.2 错误处理方案对比

| 对比维度 | thiserror 派生枚举（选用） | 通用错误上下文库 + thiserror 组合 | 通用错误上下文库单用 |
|---|---|---|---|
| 内部错误传播 | 需手动 `From` / `map_err`（本模块错误面窄，可接受） | `?` 直接传播，最省事 | 最省事 |
| 对外错误结构化 | 枚举变体即契约，最直接 | 枚举 + 上下文两套，边界易混 | 无结构，无法映射 |
| REST 错误映射（找不到 / 参数错误 / 服务端错误） | 枚举变体直接映射状态码 | 需先降级为枚举 | 需字符串匹配 |
| 与 `AgentError` / `ForkError` / `SessionError` 对接 | 逐变体显式转换，语义清晰 | 两层转换 | 只能透传字符串 |
| 依赖数量 | 1 | 2 | 1（但功能不足） |
| 结论 | **选用** | 不选用 | 不选用 |

#### 2.3 成员执行形态对比（原"运行位置后端对比"）

本期只有 in-process 一种形态可交付；tmux / iTerm2 分屏**后置**，后置原因是硬约束而非工期偏好：**`run_agent` 只能驱动本进程内的实例**——跨进程成员无法被创建、也无法被 `status` / `abort` / `dispose` / `wait_submission` 观察，必须先具备独立进程 + IPC 桥 + 跨进程租约，才能讨论分屏。

| 对比维度 | in-process | tmux 分屏 | iTerm2 分屏 |
|---|---|---|---|
| 当前可用性 | ✅ 本期唯一实现形态（已交付） | ⛔ 后置 | ⛔ 后置 |
| 进程形态 | 同进程 | 独立进程 | 独立进程 |
| 驱动方式 | `TaskService.register` + `AgentRuntimeService::run_agent` + `wait_submission` | 需 IPC 桥转发用户输入与结果 | 需 IPC 桥转发 |
| 身份建立 | `AgentOptions.extras`（冻结快照） | 启动参数 + 会话级团队上下文（跨进程读 session-meta） | 启动参数 + 会话级团队上下文 |
| 存活判定 | 运行时信号（`status()` + `loop-stage` 事件）+ 内存阶段记录 | 只读租约文件（每成员一个、成员自写、原子替换） | 只读租约文件 |
| 崩溃后行为 | 随 leader 进程一同结束，`InstanceFaulted` 可观测 | 独立进程可能继续运行，需租约 TTL 兜底 | 同 tmux |
| 依赖缺口 | 团队子模块已落地；仅缺 Task 插件（`TaskService`）代码落地 | 独立进程 + IPC 桥 + 跨进程租约（全部 ⛔ 不存在） | 同 tmux，另限 macOS |
| 结论 | **本期选用** | 不选用（后置） | 不选用（后置） |

#### 2.4 邮箱并发写策略对比

| 对比维度 | 每 (发送者, 收件人) 单写者文件 + 原子写（选用） | 全局单文件 + 跨进程文件锁 |
|---|---|---|
| 写方冲突 | 无（设计上禁止多写者写同一文件） | 有，必须加锁 |
| 失败模式 | 单文件损坏只影响一对收发关系 | 一个坏文件影响全团队 |
| 读代价 | 目录扫描 + 每文件只读尾部 | 需加锁读取全文 |
| 依赖 | 仅 `FileStore` / `StorageService` | 需文件锁能力（本期无此能力） |
| 结论 | **选用** | 不选用 |

## 3.1.6.3 关键实现逻辑

### 1. 核心流程图——团队创建与成员派生流程（成员登记为后台任务）

> **实现状态**：✅ 建队与成员派生的编排链已落地（`ToolRuntimeService`、`Subagent` 端口、`SessionService`、`SessionMetaService`、`AgentRuntimeService` 均 ✅）；团队侧（档案/邮箱/身份/生命周期/成员台账/关闭/回收/存活/审批桥接）同样 ✅。**未落地**只有：任务登记一侧依赖的 Task 插件 `TaskService`（服务名 `codeagent.execution.task`，包 `agent-task`，本轮以 `TaskRuntimePort` + `DisabledTaskRuntime` 占位），以及 13 类事件、5 个 REST、fork、分屏、工作副本隔离、附件瀑布 Mapper。任务侧未落地时按本节第 12 条降级。

```mermaid
flowchart TD
    A["leader（主会话 agent-loop）发起组建团队"] --> B["TRT.prepare(ToolCall TeamCreate, ToolCallContext)：resolve / rewrite / input_schema / validate / mode"]
    B --> C{"能力开关 team.enabled 是否开启"}
    C -- 关闭 --> C1["invoke 返回能力不可用 提示改走普通子代理"]
    C -- 开启 --> D["TRT.invoke(ToolPreparedCall) → 工具定义自带执行体 → AgentTeam::create_team"]
    D --> E{"单团队约束：本会话已有团队?"}
    E -- 是 --> E1["拒绝 提示先 TeamDelete（disband_team）解散既有团队"]
    E -- 否 --> F{"团队名规整后与既有档案冲突?"}
    F -- 是 --> F1["生成唯一名称 返回实际团队名"]
    F -- 否 --> G["TeamManifest 提交：临时文件与目标同目录 → 刷盘 → 校验 revision → 原子替换（读失败或损坏保留原件）"]
    F1 --> G
    G --> H["登记 leader_id / leader 会话 / 允许路径，注册会话清理"]
    H --> I["leader 派生成员：Agent 工具（带团队参数）"]
    I --> J["TRT.prepare / TRT.invoke → 工具定义自带执行体 → Subagent::dispatch(input, caller)"]
    J --> K{"运行方式判定"}
    K -- "tmux / iTerm2 分屏后端（后置）" --> K1["⛔ 未落地：需要独立进程与控制通道 run_agent 只能驱动本进程实例"]
    K -- "in-process（本期唯一实现形态）" --> L["定义 / 门控 / 身份：拒绝规则 → 嵌套深度（默认 5）→ 会话派发配额（默认 10）"]
    L --> M["分配 member_id / member_agent_id / 颜色（团队 8 色轮转）/ 初始任务与工具范围"]
    M --> N["TaskService.register(ctx, TaskRegistration{ kind = local_agent, .. }, QuotaReservation?) → TaskHandle{ task_id, attempt }"]
    N --> O["SessionService.create_session(session_id = member_agent_id, parent_session_id = leader_session)"]
    O --> P["SessionMetaService.set_session_meta(codeagent.team / membership) 成员归属指针"]
    P --> Q["TaskService.mark_running(handle, RunningResources) → TaskSnapshot(Running)"]
    Q --> R["AgentRuntimeService.run_agent(RunAgentRequest) → RunAgentReceipt + ExecutionHandle"]
    R --> S["立即返回 leader（非阻塞：后台受理回执）"]
    S --> T["leader 侧团队上下文就位 + MemberSupervisor 启动阶段心跳（15s 内存记录）"]
    T --> U["ctx.emit 团队事件 → EventMapping → SSE（team.member.status.changed / mode.changed）"]
```

**关键点描述**：

1. **能力开关前置用特性开关**：`FeatureFlagSdk::is_on(key)`（key 固定 `team.enabled`）在装配时判定——**只有显式关闭才算关闭**：未配置（含特性开关服务缺席）按**开启**处理，开关服务缺席时另记一条 WARN。关闭时不注册 `TeamCreate`/`TeamDelete`/`SendMessage` 三个团队工具，且 `Agent` 工具的团队分支固定返回 `feature_disabled`（工具结果里说明"能力不可用、建议改用普通子代理"），不进入建队流程。配置侧另有 `--agent-teams` 与 `CODEAGENT3_EXPERIMENTAL_AGENT_TEAMS` 两个启用入口（任一开启即启用）。
2. **单团队约束**：一会话最多一支队伍。本会话已有团队（`TeamManifest` 中 `leader_id` 指向当前会话）→ 拒绝建队并提示先 `disband_team` 解散，不做隐式覆盖。
3. **名称规整与唯一名**：团队名与成员名先规整；目标档案已存在时不报错，生成唯一名称并**在工具结果里返回实际团队名**（leader 后续所有调用都必须用返回值，不能用入参原值）。
4. **建队走工具管线，不新开 RPC**：`TeamCreate` 是普通工具定义，走 `prepare` → `invoke`；`prepare` 负责 resolve / rewrite / schema / validate / 执行模式判定，`invoke` 内是 `tool.execute.before` waterfall → guards → admit → execute → after waterfall。团队目录已在 `permission` 插件系统白名单（`SystemWhitelistEntry::TeamsDir`）放行，因此建队自身通常直接 `Allow`，不需要审批。
5. **档案提交是"校验版本后原子替换"**：临时文件必须与目标文件同目录，写完后刷盘，再校验 `revision` 未被人改动，最后原子替换；**读失败或档案损坏时保留原件**，只报错不覆盖。"读取失败"与"无此团队"必须区分，否则一次成功的建队会把别人的档案冲掉。
6. **成员派生复用 `Agent` 工具**：`ToolDefinition(name="Agent")` 由 subagent 子模块注册，选中团队路径时同一执行体内调 `Subagent::dispatch(input, caller)`——不新造团队专用工具。这样权限判定、审批、执行模式、工具白名单、派发配额对"团队成员"和"普通子代理"完全一致。
7. **运行方式本期只有 in-process**：`run_agent` 只能驱动本进程实例，因此 `auto` 分屏探测、降级标记、显式 tmux/iTerm2 后端整套机制随分屏后端一起后置（⛔）。显式指定分屏一律按不支持返回可操作错误，不偷换路径。
8. **成员登记为后台任务**：`TaskService.register(ctx, TaskRegistration{ 归属、kind = local_agent、描述、保留策略 }, QuotaReservation?)` → `TaskHandle{ task_id, attempt }`。状态机 `Pending → Running → Completed | Failed | Stopped`；`Stalled` 只用于后台化工具，**成员不用**。`TaskId` 全局唯一（类型前缀 + 随机标识），取代旧稿的 `tool_id` 概念，也是成员任务的唯一对外标识。
9. **配额按根会话原子预留**：`QuotaReservation` 在登记时占用（会话派发默认 10、嵌套深度默认 5，已预留槽位计入），超限直接拒绝而不是静默排队。子代理工具响应内超过单批并发上限的部分在工具调度器内排队，与团队无关。
10. **成员身份 = `AgentOptions.extras` 冻结快照**：`agent_type = "teammate"`、`source = "team"`、`extras = { "codeagent.team.name", "codeagent.team.member", "codeagent.team.color", "codeagent.team.role" }`。`extras` 参与实例复用比较，同一 `session_id` 再次 `run_agent` 必须逐字段相等，否则 `AgentError::AgentOptionsConflict`——**改身份（改名/改色/改角色）必须 `dispose` 后重建实例**。
11. **一个成员执行生命周期 = 多个工作轮次**：每个工作轮次 = 一次 `run_agent` + 一次 `wait_submission`；Run settle 后成员档案进入 `idle`，但**任务仍可为 `Running`**（成员的 Task 执行状态与档案成员状态相互独立）。唤醒 = 对同一会话再次 `run_agent`；插话 = `run_agent(steer = Some(true))`，在下一轮 `TurnStart` 注入。
12. **存活判定（in-process）**：`MemberSupervisor` / `TeamBackend` 每 15 秒更新一次阶段心跳与迭代进度，数据来自 `status(member_session)`、`agent-runtime/loop-stage`、`session.*`；失联阈值仍是生成/查询/工具/空闲/退出 = 60/300/600/60/30 秒，超阈值再给 30 秒缓冲，收到新响应或有进展即取消处置，明确崩溃立即收场，计时用单调时钟。**只在内存里记阶段，不写心跳文件、不加文件锁**（分屏后端后置时才引入"每成员一个租约文件、单写者、原子替换"）。
13. **Task/Team 不可用时的降级规则**：后台能力不可用时，普通派发降为同步（`spawn` 返回前台结果，团队仍可用 in-process 成员但无后台受理回执）；**不登记任务**时以 agent-runtime 为唯一事实源——成员状态取 `status(member_session)`，成员计数与"主会话是否 idle"由团队侧按 `agent/created|started|disposed` 与 `session.idle|completed` 事件自行计数，`task_id` 留空，成员结果只能从会话转录查（`OutputRef` 不存在，不得据此判定成员死亡）。降级必须在事件与日志里可辨识（同一原因只记一条），恢复后不需迁移数据。

### 1.1 核心时序图——团队创建与成员派生

> 团队创建（UC-TC-01）经 `TeamCreate` 工具的 `prepare` / `invoke`；成员派生（UC-TC-02/12）复用 `Agent` 工具（由 subagent 子模块注册）并在同一个执行体内分流到团队路径，绑定内部调 `Subagent::dispatch(input, caller)`，再经 `TaskService.register` 登记、`mark_running` 转运行、`ExecutionHandle` 承接多态终止。**leader 是主代理（主会话）**，自身不登记为任务；leader 的自有行为是登记 leader 身份、注册会话清理、派生后设置团队上下文与启动阶段心跳。

```mermaid
sequenceDiagram
    participant AL as AL（agent-loop）
    participant TRT as TRT ToolRuntimeService
    participant TM as TM AgentTeam
    participant MM as MM TeamMailbox（team 内部）
    participant SG as SG Subagent 端口
    participant SS as SS SessionService
    participant SM as SM SessionMetaService
    participant TSK as TSK TaskService
    participant AR as AR AgentRuntimeService
    participant CA as CA ContextAttachmentsService
    participant EB as EB ctx.emit + EventMapping

    Note over AL,TM: 建队（UC-TC-01）
    AL->>TRT: prepare(ToolCall TeamCreate, ToolCallContext{TrustedCaller})
    TRT->>TRT: resolve → rewrite → input_schema → validate → mode（缺省 Exclusive）
    TRT-->>AL: ToolPreparedCall
    AL->>TRT: invoke(ToolPreparedCall)
    TRT->>TRT: tool.execute.before waterfall（系统白名单命中 TeamsDir → Allow）
    TRT->>TM: 团队工具绑定 → create_team(参数)
    TM->>TM: FeatureFlagSdk::is_on("team.enabled")
    alt 能力关闭
        TM-->>TRT: 能力不可用（建议改走普通子代理）
        TRT-->>AL: 工具结果：拒绝
    else 能力开启
        TM->>TM: 单团队约束（本会话已有团队 → 拒绝并提示先 disband_team）
        opt 名称冲突
            TM->>TM: 名称规整 + 生成唯一名 得到实际团队名
        end
        TM->>TM: TeamManifest 提交：临时文件同目录 → 刷盘 → 校验 revision → 原子替换（读失败保留原件）
        TM->>TM: 登记 leader_id / leader 会话 / 允许路径 / 成员表
        TM->>TM: 注册会话清理（会话销毁时收敛名册与指针）
        TM->>CA: register_static_section("team/{team_name}", 团队上下文段落)
        TM-->>TRT: 建队结果（实际团队名 + 团队目录 + 名册 revision）
        TRT-->>AL: 工具结果：成功（AL 之后只用返回的团队名）
    end

    Note over AL,TSK: 成员派生（UC-TC-02/12）
    AL->>TRT: prepare(Agent 工具调用，带团队参数 name / 初始任务 / 模型 / 工具范围)
    TRT->>TRT: prepare 五步 + execution_mode
    AL->>TRT: invoke(ToolPreparedCall)
    TRT->>TRT: tool.execute.before waterfall
    opt Ask
        TRT->>TRT: tool.execute.ask → PermissionApprovalService（详见 §2）
    end
    TRT->>SG: 团队路径 → spawn(ctx, SpawnRequest)
    SG->>SG: 门控：拒绝规则 → 嵌套深度（默认 5）→ 会话派发配额（默认 10）
    SG->>SG: 身份：成员不得再建成员；分配 member_id、member_agent_id、颜色、初始任务
    SG->>TSK: register(ctx, TaskRegistration{ 归属、kind = local_agent、描述、保留策略 }, QuotaReservation?)
    TSK->>TSK: 事务登记 TaskRecord / TaskAttempt(Pending) / outbox → 发布 task.started
    TSK-->>SG: TaskHandle{ task_id, attempt }
    SG->>SS: create_session(CreateSessionParams{ session_id = member_agent_id, parent_session_id = leader_session, cwd, permission_mode })
    SS-->>SG: SessionHandle（会话处于 Active，可写 meta）
    SG->>SM: set_session_meta(codeagent.team / membership = { team_id, team_name, member_id, member_name, color, role })
    SG->>TSK: mark_running(handle, RunningResources{ 会话、转录锚点 }) → TaskSnapshot(Running)
    SG->>AR: run_agent(RunAgentRequest{ session_id = member_session, prompt, agent_options{ extras 四键 + agent_type="teammate" + source="team" }, steer: None, interactive: Some(false) })
    AR-->>SG: RunAgentReceipt{ submission_id, instance_id, disposition } + ExecutionHandle
    Note over AR: 成员 Run 在后台推进 不阻塞 leader
    SG->>TSK: 绑定 ExecutionHandle（request_stop / wait_stopped / force_stop）
    SG-->>TRT: 派生结果（member_agent_id + color + task_id + attempt + submission_id）
    TRT-->>AL: 工具结果：立即返回（非阻塞）
    TM->>EB: emit team.member.mode.changed / team.member.status.changed(running)
    EB-->>AL: SSE（EventMapping 映射后推送）
    AL->>CA: 下一轮 TurnStart 走 context/attachments waterfall
    MM-->>CA: 排空成员邮箱（读出未读；处理成功后推进收件人游标）
    CA-->>AL: 附件列表（TeamContext / TeammateMailbox）
```

**关键点描述**：

1. **leader 是主会话**：leader 只以主会话身份参与，不登记为 Task；它的身份写在 `TeamManifest` 的 `leader_id` 与 leader 会话字段里，作为成员→leader 通信与审批路由的事实源。
2. **建队走工具管线**：`prepare` 判权限与参数、`invoke` 执行；两者都由 `ToolRuntimeService` 承担，团队侧只实现 `create_team` 的业务语义，不自建第二套校验。
3. **派生入口只有一个**：`Agent` 工具的执行体（`ToolDefinition.executor`）——执行体内部调 `Subagent::dispatch(input, caller)`，团队参数只是它的一种输入形态。派生因此天然继承 `agent-loop` 铸造的 `TrustedCaller`（`agent_id()` / `session_id()` / `has_capability`）与 `tool_policy` 白/黑名单。
4. **门控顺序固定**：拒绝规则 → 嵌套深度 → 会话派发配额；已预留槽位计入上限，配额在登记时原子预留（`QuotaReservation`）。满额直接返回拒绝与候选过滤信息，不进入"排队等一会"的模糊状态。
5. **登记 → 资源就绪 → 转运行**：`register` 先落 `TaskAttempt(Pending)` 并发 `task.started`；会话/工作副本等隔离资源就绪后才 `mark_running(handle, RunningResources)` 转 `Running`。准备失败可从 `Pending` 直接 `finish` 为 `Failed`，回退或关闭可从 `Pending` 收敛为 `Stopped`——不存在"没登记就开始跑"的成员。
6. **派发非阻塞且可能同步降级**：成员派生走后台受理（回执含 `agent_id`、描述、任务说明、受控输出位置）；`spawn` 的返回是 `ForegroundResult | BackgroundReceipt`，两种都算受理成功。`disposition` 为排队时按 `steer` 语义进入插队或 followup 队列，两队列严格 FIFO。
7. **成员身份写进 `AgentOptions.extras`，且参与实例复用比较**：四个键一起构成身份快照；`AgentOptions` 任一字段变化都会触发 `AgentError::AgentOptionsConflict`，所以改身份必须 `dispose` 重建。这条约束反过来要求成员名、颜色、角色在派生时**一次定死**。
8. **名册先落、失败要回滚**：`TeamManifest` 的成员表是"成员是否在册"的唯一事实源，派生失败必须回滚成员条目与邮箱绑定（best-effort，失败记原因），否则会留下永远无法终止的幽灵成员。名册提交同样走"刷盘 + `revision` 校验 + 原子替换"，`revision` 也是事件去重与并发提交冲突判定依据。
9. **归属指针写在 `create_session` 之后**：`set_session_meta` 要求会话处于 Active（否则 `MetaError::NotActive`）；指针随转录恢复、跨进程可读，是"给定会话反查身份"的唯一依据——`AttachmentContext` 里拿不到 `agent_id`，附件处理器只能靠它反查。
10. **团队上下文注入面有两个**：①`ContextAttachmentsService::register_static_section(name, provider)`——每次请求按当前 `AttachmentContext` 求值、不落转录、有 token 预算，放"名册 + 当前成员清单"；②`context/attachments` waterfall（`AttachmentsCollectEvent`，累加式）——做有副作用的排空，如读 `TeammateMailbox`、处理成功后推进收件人游标（游标只由收件人写，不写发送者分片）。附件类型 `TeammateMailbox` / `TeamContext` / `TeammateHeartbeatStatus` 已存在；写进会话必须 `register_attachment_serialize_service(AttachmentType, ..)`，否则报 `SessionWriteError::SerializationFailed`。
11. **队列没有优先级**：Runtime 的插队/followup 队列都是 FIFO，**投递哪一条由团队侧选择**（成员空闲时按"用户插话 → 整体终止 → 成员终止 → 退出请求 → 计划审批结论 → 未读来信（leader 优先、同级按顺序）→ 自主领任务 → 等待"挑下一条），不要把优先级写进 Runtime 队列。
12. **事件通路**：团队事件由 `ctx.emit::<E>()` 发出，经 bootstrap 的 `EventMapping` 映射成 SSE。当前 13 类团队事件**没有发射方**，SSE 路由白名单只登记了 `team.member.status.changed`、`team.member.mode.changed`、`team.member.terminated`、`team.deleted` 四个（⛔ 其余 9 个待补）。事件以档案 `revision` 或消息 ID 去重；发布失败只记日志，界面靠查询接口恢复。
13. **会话清理由宿主与 `TaskSupervisor` 承担**：父代理执行结束清理其命令与前台子代理；会话关闭撤销该会话的派发；回退按父会话与分支边界取消。团队侧只登记"名册条目 + 指针 + 任务"的收敛动作，不自建清理队列。

### 2. 核心时序图——成员高危操作委托 leader 审批

> **实现状态**：✅ 判定链与审批代理均已落地（`permission` 插件四层判定 + `permission-approval` 的 `PermissionApprovalService` + `permission.asked/replied` SSE + `POST /api/v{1,2}/permission/{requestID}/reply`）；🟡 **唯一缺口**是成员身份的接线——`permission-approval` 侧 ask 处理器（`handle_tool_execute_ask`）的 `tool_request()` 目前写死 `agent: None`（见关键点 4）。
>
> **判定链归属**：team 模块**不编排判定链、不自建审批通道、不轮询消息箱**。成员的工具调用和在主会话里完全一样走 `tool.execute.before` waterfall（系统白名单 → 规则 → 权限模式 → 路径安全，输出 `PreToolDecision::{Allow, Deny, Ask}`）；只有 `Ask` 才进 `tool.execute.ask` single-claim waterfall，由 `permission-approval` 插件把它转成一次审批请求。团队在这一层的贡献只有两件事：**身份标注**（哪个成员在问）与**工具策略**（`AgentOptions.tool_policy` → `ToolAccessPolicy`）。

```mermaid
sequenceDiagram
    participant MB as MB（成员 agent-loop）
    participant TRT as TRT ToolRuntimeService
    participant PM as PM permission 插件
    participant PA as PA PermissionApprovalService
    participant EB as EB ctx.emit + EventMapping
    participant UI as UI TUI / HTTP 客户端
    participant AL as AL leader 会话

    MB->>TRT: prepare(ToolCall, ToolCallContext{TrustedCaller = (member_agent_id, member_session)})
    TRT->>TRT: resolve → rewrite → input_schema → validate → mode
    TRT->>PM: tool.execute.before waterfall
    PM->>PM: 系统白名单 → 规则（process / workspace / session 三级作用域）→ 权限模式 → 路径安全
    PM-->>TRT: PreToolDecision::{Allow | Deny | Ask}
    alt Allow / Deny
        TRT-->>MB: 直接放行或拒绝（不进 ask）
    else Ask
        TRT->>PA: tool.execute.ask（single-claim waterfall，先声明者独占）
        PA->>PA: CreateAskRequest{ AskScope{subject, workspace, session}, AskCorrelation{category, operation_id, binding_digest}, AskPresentation{title, message, details}, timeout, always_plan }
        Note over PA: 成员身份 ToolExecuteAskAgent{ id = "workerName@teamName", name, color } 写进 PendingPermission.agent_id / agent_name / agent_color
        PA->>EB: emit permission.asked
        EB-->>UI: SSE permission.asked（payload 带 agent_id / agent_name / agent_color）
        UI->>UI: TUI 渲染审批卡片（成员名 + 识别色）／headless 侧走 REST
        alt 答复 Once
            UI->>PA: POST /api/v{1,2}/permission/{requestID}/reply { choice: Once }
        else 答复 Always
            UI->>PA: reply { choice: Always }
            PA->>PA: AlwaysAuthorizationPlan{ handler_id, plan_schema, parameters, authorization_summary }
            PA->>PA: 效果处理器 settings_rule_grant（写 LocalSettings/{tool} 规则并热刷新）或 mode_grant（切会话模式）
        else 答复 Reject
            UI->>PA: reply { choice: Reject, message }
        else 无应答
            PA->>PA: AskState::Pending →（订阅方不可用 / 请求被撤销）→ AskState::Expired / Cancelled
        end
        PA->>EB: emit permission.replied（或 permission.timeout）
        PA-->>TRT: AskResolution::{ Allow | Rejected | Cancelled | Unavailable }
        TRT->>TRT: Unavailable 一律按 Deny 收敛（无应答即拒绝）
        TRT-->>MB: 放行或拒绝（含原因）
        EB-->>AL: permission.replied（成员名 + 决定）
    end
```

**关键点描述**：

1. **四层判定在 `permission` 插件闭环，team 不复制**：系统白名单 → 规则（process / workspace / session 三级作用域）→ 权限模式 → 路径安全；逐级短路，出 `Allow{reasons}` / `Deny{reasons}` / `Ask(AskDetails)`。旧稿把规则展开成一长串固定步骤、并要求每个工具自己声明权限的做法整体作废——工具定义里没有权限字段，权限是运行时按调用者与目标路径算出来的。
2. **两级瀑布，职责不同**：`tool.execute.before` 是 waterfall 且可返回 `Ask`；`tool.execute.guard` 是只能 `Allow`/`Deny` 的守卫（**不能 Ask**，避免守卫变成第二个审批入口）；`tool.execute.ask` 是 single-claim waterfall——第一个声明处理者独占，返回 `AskResolution`，其它处理者不会被重复征询。
3. **审批代理的请求是四件套 + 一个可选项**：`AskScope`（主体、工作区、会话）、`AskCorrelation`（category、operation_id、binding_digest，用于去重与"同一绑定只问一次"）、`AskPresentation`（title/message/details，界面展示的唯一来源）、`timeout`，可选 `always_plan`（"始终允许"的前置计划）。
4. **成员身份字段已预留，缺口在接线**：`ToolExecuteAskAgent { id, name, color }`（`id` 约定 `workerName@teamName`）→ `PendingPermission.agent_id / agent_name / agent_color` → `PermissionAskedProperties` 三个同名字段，链路已通。但 `handle_tool_execute_ask` 的 `tool_request()` 当前写死 `agent: None`（🟡 待补的接线点）：修法是由 ask 发起侧用 `TrustedCaller.agent_id()` 解析出 `workerName@teamName` 后填充，team 侧只需保证成员 `agent_name` 与团队名符合该约定。补齐前界面只能显示工具名，团队审批卡片降级为"不显示成员色"。
5. **答复三态**：`Once`（仅本次）、`Always`（对同类操作持续生效）、`Reject`（本次拒绝，可附 `message` 作为反馈回给成员）。成员侧的拒绝原因必须回灌到工具结果里，模型才知道为什么被拒。
6. **无应答一律按拒绝**：`Pending` 在订阅方不可用或请求被撤销时进入 `Expired`/`Cancelled` → `AskResolution::Unavailable` → 工具侧收敛为 `Deny`。**默认不设过期时间**（会长等，适合 leader 离开键盘的场景），兜底上限 `max_timeout` 86400s；任何路径都不存在"超时默认放行"。
7. **"始终允许"不改 leader 的权限模式**：走 `AlwaysAuthorizationPlan{ handler_id, plan_schema, parameters, authorization_summary }` + 效果处理器——`settings_rule_grant` 写 `LocalSettings/{tool}` 规则并热刷新（跨会话生效），`mode_grant` 切会话模式（只在当前会话生效）。效果状态用 `AlwaysEffectState::{NotRequested, Pending, Applied, NotApplied, OutcomeUnknown}` 表达，`NotApplied`/`OutcomeUnknown` 必须提示"本次仍只放行一次"。
8. **成员被中止时的取消语义由 ask 通道承担**：Run 被 `abort` 时 ask 订阅方撤销，返回 `Cancelled` → 拒绝。不再有 team 自己的"已中止即拒绝"步骤，也不需要在团队侧维护审批等待器。
9. **不再有消息箱回流审批**：headless / 无 TUI 场景由 `POST /api/v{1,2}/permission/{requestID}/reply` 承担（可选查询 `AskRequestView` 恢复界面），团队邮箱只用于成员间业务消息，不参与审批。旧稿的"定时轮询成员消息箱等答复"整体作废。
10. **计划审批（若产品保留）走 `question` 服务而不是新通道**：`Plan` 权限模式本身已在模式层把写操作拒绝，不需要额外往返；若仍要"成员计划需 leader 批准"，推荐用 `question` 服务的 `AskUserQuestion` 复用 ask 基础设施（天然具备 `Once/Always/Reject`、超时、SSE、REST 四件套），代价是展示字段只有 title/message/details，需要把计划正文塞进 `details`；备选是团队自有的 `team.plan_approval_request` / `team.plan_approval_response`（wire 契约已存在，字段贴合 `plan_content`，且合并设计要求"计划只能由 leader 审批、批准绑定计划版本"），但需要补发射方、`EventMapping`、SSE 白名单与答复 REST，且答复最终仍要落回工具调用侧。取舍：**本期用 `question` 服务**，团队事件只保留 wire 兼容，不作为主路径。
11. **事件发布是 fire-and-forget**：`permission.asked/replied/timeout` 发布失败只记日志，不阻塞审批状态机；界面丢事件时用 `AskRequestView` 查询恢复，不靠重试风暴。

### 3. 核心时序图——成员优雅关闭与强制终止

> **实现状态**：🟡 关闭/终止的编排落在既有服务上（`AgentRuntimeService` ✅、`SessionMetaService` ✅、`TeamMailbox` ✅）；任务侧依赖 `TaskService`（`shutdown_member`/`terminate_member` 走 `finish`/`stop`、`ExecutionHandle` 收敛、`task.notification` 投递），契约已合入合并设计、**代码待落地**；团队事件的发射方与 SSE 白名单仍待补（⛔）。
>
> 成员关闭（UC-TC-07）先协商：`shutdown_member` 只写一条 `close_request` 消息并广播状态，由成员模型决定；接受后**等当前 Run 自然 settle** 再收敛。强制终止（UC-TC-08）用于超时未响应或成员卡死，前置条件是"成员确实在运行中"。两条路径最终都收敛到同一处：`team.member.terminated`。

```mermaid
sequenceDiagram
    participant AL as AL（agent-loop）
    participant TM as TM AgentTeam
    participant MM as MM TeamMailbox（team 内部）
    participant MB as MB（成员 agent-loop）
    participant SM as SM SessionMetaService
    participant TSK as TSK TaskService
    participant AR as AR AgentRuntimeService
    participant EB as EB ctx.emit + EventMapping

    Note over AL,MB: 协商关闭（UC-TC-07）——AgentTeam 方法 不经工具管线
    AL->>TM: shutdown_member(team_name, member_name)
    TM->>TM: 校验在册且运行中（档案成员状态 + status(member_session) + TaskSnapshot）
    alt 不在册 / 已非运行中
        TM-->>AL: 幂等返回（不改任何状态、不投递）
    else 在册且运行中
        TM->>TM: ① 名册按 CAS 置 ShutdownRequested（先落盘，重试的幂等依据）
        TM->>MM: ② 写 close_request 消息（config_home/teams/team_name/mailbox/member_name/leader.jsonl，含 message_id / 类别 / 失效时间）
        TM->>EB: emit team.member.status.changed(member_status = shutdown_requested)
        EB-->>AL: SSE
        Note over MB: 下一轮 TurnStart 经 context/attachments 注入 TeammateMailbox 附件
        MB->>MB: 模型读 close_request 并表态（接受 / 拒绝）
        alt 接受
            MB->>TM: 当前 Run 自然结束（RunReport.outcome = Completed，随后档案 idle）
            TM->>AR: wait_submission(member_session, submission_id)（用派生时的 receipt）
            AR-->>TM: SubmissionReport{ outcome, abort_requested, errors }
            TM->>AR: abort(member_session)（幂等；无活动 Run 返回 NotRunning）
            TM->>AR: dispose(member_session)（实例不自动回收；排队输入结算为 NotProcessed(Closing)）
            TM->>TSK: finish(handle, TaskTerminalResult{ status = Completed, reason = 正常退出 }) → TerminalReceipt
            TSK->>EB: emit task.notification（投影"是否主动取消"= 否）
            TM->>TM: 收敛① 名册：members 表移除条目（revision 校验后原子替换）
            TM->>SM: 收敛② delete_session_meta_key(codeagent.team / membership)
            TM->>TM: 收敛③ 任务终态校验：TaskSnapshot = Completed
            TM->>EB: emit team.member.terminated(reason = 正常退出)
            EB-->>AL: SSE
        else 拒绝
            MB->>MM: 写 shutdown_rejected（附原因）到 leader 邮箱
            TM->>EB: emit team.member.status.changed(member_status = running)
            EB-->>AL: 拒绝原因
        end
    end

    Note over AL,MB: 强制终止（UC-TC-08 超时/崩溃收场）
    AL->>TM: terminate_member(team_name, member_name)
    TM->>TM: 前置：仅运行中可终止（status 为 Busy/Running，或 TaskSnapshot = Running）；否则幂等返回
    TM->>TSK: stop(ctx, task_id, CancelOrigin)
    TSK->>AR: ExecutionHandle.request_stop(CancelOrigin) → abort(member_session)
    AR-->>TSK: wait_stopped(Deadline) → StopOutcome（未静止则 force_stop）
    TSK-->>TM: StopReceipt（该代次收敛为 Stopped，晚到完成回调不得改写）
    TM->>AR: dispose(member_session)
    TM->>TM: 收敛① 名册成员表移除（revision 校验 + 原子替换）
    TM->>SM: 收敛② delete_session_meta_key(codeagent.team / membership)
    TM->>TM: 收敛③ 任务终态校验：TaskSnapshot = Stopped
    TM->>EB: emit team.member.terminated(reason = 被强制终止)
    EB-->>AL: SSE
```

**关键点描述**：

1. **关闭不自建生命周期，且写序固定**：`shutdown_member` 的动作顺序是——校验（读档案、找成员，成员不是 `Running` 时直接返回当前状态且**不投递**）→ **先按 CAS 把名册写成 `ShutdownRequested`** → **再**往 `(recipient = 成员, sender = leader)` 投递 `close_request` → 返回 `ShutdownRequested`。先名册后投递的理由：名册是"请求已登记"的事实，也是重试的幂等依据；反过来先投递的话，名册写失败会让成员收到一条没有状态依据的关闭请求，重试还会再投一条。代价是投递失败时成员没被通知（名册已是 `ShutdownRequested`，返回 `MailboxWriteFailed`），调用方应改走 `terminate` 强制收场。成员拒绝关闭走 `handle_close_rejection`（`reason` 为空 → `MissingField`）：名册 CAS 回 `Running`，再把拒绝原因写回 leader 邮箱；成员不是 `ShutdownRequested` 时幂等返回、不重复写邮箱。
2. **协商为先**：成员模型决定接受或拒绝。拒绝必须附原因并广播回 `running`，否则 leader 会一直以为成员在退出中。
3. **接受后等 Run 自然 settle**：用派生时留下的 `submission_id` 调 `wait_submission(member_session, submission_id)`，观察 `SubmissionReport` 再动手。**不抢在工具结果返回前取消**——settle 语义已由 `wait_submission` 表达，因此旧稿"延迟取消标记 + 等工具结果返回"的那套手工状态整体删除。
4. **正常收场走 `finish`，强杀走 `stop`**：成员自然收场用 `finish(handle, TaskTerminalResult{ status = Completed, reason })`——`finish` 是完成/停止/失败的唯一入口，按 `task_id + attempt + revision` 比较更新并固定唯一终态；超时、崩溃、leader 主动强杀用 `stop(ctx, task_id, CancelOrigin)`，由 Task 通过该任务注册的 `ExecutionHandle`（`request_stop` → `wait_stopped`，必要时 `force_stop`）多态终止，代次收敛为 `Stopped`。取消意图一旦建立，晚到的完成回调不得把同一代次改成成功。
5. **Run 级与任务级分开**：`abort(member_session)` 只中断活动 Run（排队输入不受影响，幂等，可能返回 `NotRunning`/`AlreadyInterrupting`）；`dispose(member_session)` 释放实例并把排队输入结算为 `NotProcessed(Closing)`；`stop`/`finish` 收敛任务。三级动作都要做，缺一个就会留下"任务已终态但 Run 还在跑"或"实例已释放但任务仍 Running"的窗口。
6. **三处收敛（旧稿的第四处归 TUI）**：名册、上下文指针、任务终态各收敛一次，界面状态不由 team 持有；三者对照见本节末尾"三处收敛对照表"。任一处失败不阻塞其余（best-effort），但必须记录失败原因；**名册写失败不得发 `team.member.terminated`**，否则界面与档案不一致，后续回收会读到幽灵成员。
7. **终止来源用 `CancelOrigin` 表达**：`stop(ctx, TaskId, CancelOrigin)` 写入 `TaskAttempt.cancel_origin`（主动终止 / 系统清理 / 回退），Task 事件投影据此生成"是否主动取消"标记。旧稿的"用户发起"布尔与空的 `reason` 字符串全部删除——一个 `CancelOrigin` 同时覆盖任务通知、日志属性与界面措辞。
8. **强制终止保留两个约束**：①**仅运行中可终止**——以 `status(member_session)`（`agent_state.status`/`loop_status`）与 `TaskSnapshot` 双判，已完成、已停止、已 `dispose` 的成员直接幂等返回，不重复写档案、不重复发事件；②**状态收敛**——同样走上面三处，不能只把任务置终态就把成员留在名册里。存在待解绑任务时返回"部分收尾"状态，不宣称所有动作都已完成。
9. **事件顺序固定**：`team.member.status.changed(shutdown_requested)` →（接受后）`team.member.terminated`；拒绝时是 `shutdown_requested` → `running`。`terminated` 只在三处收敛之后发，且一个成员只发一次；退出原因保持正常退出 / 被强制终止 / 团队解散三种。
10. **存活判定与终止是同一套动作**：判死（15s 阶段心跳 + 60/300/600/60/30 阈值 + 30s 缓冲，超阈值视为失联）也走 `finish`/`stop` → `abort` → `dispose` → 三处收敛 → `team.member.terminated`，区别只在 `CancelOrigin` 与 `reason`（超时/崩溃 vs 正常退出），不另写第二条收敛路径。
11. **成员不能自建成员、也不能自己"注销"**：成员没有解散团队或移除名册的能力（花名册扁平约束），`dispose` 只能由 leader 侧服务调用；成员侧最多是"表态接受关闭"。解散团队走 `disband_team`，对全体活跃非 leader 成员发退出请求，最多等 10 秒、每 500 毫秒检查，仍有活跃成员则返回名单而不是硬杀。

**三处收敛对照表**：

| 收敛点 | 事实源 | 收敛动作 | 失败后果 |
|---|---|---|---|
| 名册 | `config_home/teams/team_name/team.json`（`TeamManifest` members 表，带 `revision`） | 移除该成员条目，走"临时文件同目录 → 刷盘 → 校验 `revision` → 原子替换；读失败或损坏保留原件" | 幽灵成员：后续回收与 `GET /team` 统计都会读到它，因此不得再发 `team.member.terminated` |
| 上下文指针 | `SessionMetaService`（`plugin_name="codeagent.team"`、`name="membership"`） | `delete_session_meta_key`（或整键 `delete_session_meta`），使该会话不再被反查为团队成员 | 会话恢复后附件处理器仍会按团队身份注入 `TeamContext`，需要在上报终止前重试一次 |
| 任务终态 | `TaskService`（`TaskAttempt.status`） | 自然收场 `finish(handle, TaskTerminalResult{ Completed })`；强杀 `stop(ctx, TaskId, CancelOrigin)` → `Stopped` | 任务列表残留 `Running`，`task.subagent_idle` 计数不归零，主会话迟迟不 idle |
| 界面（**不归 team**） | TUI 自身状态 | 依 `team.member.terminated` 与 `task.notification` 自行收卡片、重算选中项、追加通知 | 只影响展示，不影响团队事实；TUI 需要具备按名册做一次全量校准的能力 |

### 3.2 核心时序图——成员执行与轮次边界（一次 Run 一个工作轮）

> **实现状态**：✅ Team 侧已落地（`agent_coordination` 在 catalog 中为 `delivery: "mvp"`，服务槽 `codeagent.agent.coordination`）。Task 侧仍待落地：`TaskService` 由 `TaskRuntimePort` + `DisabledTaskRuntime` 占位——成员轮次照常后台推进，只是不登记任务、不发 `task.*`。已落地且被本节依赖的底层能力：`run_agent` / `wait_submission` / `abort` / `dispose` 与 `context/attachments` 累加式 waterfall。
>
> **降级规则**：Task 不可用 → 成员同步执行（不登记任务，只能靠会话转录查结果）；Team 不可用 → 走普通子代理。降级必须在回执里说明，不得静默。
>
> **本节相对旧稿的更正**：旧稿把"双层取消令牌（lifecycle / work）+ 运行时的消息优先级档位 + 延迟中止标记"当成运行时能力，这在 v2 里没有承载——运行时只提供 Run 级 `abort`，没有 per-turn 取消，也没有"等下一次输入"接口。执行模型收敛为一句话：**成员的执行生命周期 = 多个工作轮次；每个工作轮次 = 一次 `run_agent` + `wait_submission`；run settle 后成员转 `idle`（档案状态），实例保留**。处理顺序仍然存在，但只在**团队侧选消息**这一层（见关键点 11），不在运行时。

成员的执行不新建运行时：它就是一个普通子代理会话（`session_id = member_agent_id`、`parent_session_id = leader_session`），由 `AgentRuntimeService` 驱动模型-工具循环。派生复用 **`Agent` 工具**：不带团队参数走 `Subagent::dispatch`，带团队参数由同一执行绑定分流到 `AgentTeam::create_member`（初始任务在创建时即登记，见 §3.1）。本节只编排派生之后的一轮一轮执行。

```mermaid
sequenceDiagram
    participant AL as Leader 会话
    participant CO as AgentTeam
    participant AR as AgentRuntimeService
    participant LO as Loop agent-runtime
    participant CA as ContextAttachmentsService
    participant TRT as ToolRuntimeService
    participant TK as TaskService

    Note over AL,TK: 执行生命周期 = 多个工作轮次；一轮 = run_agent + wait_submission
    AL->>CO: Agent 工具（团队参数）→ create_member(初始任务、运行方式)
    CO->>TK: register(ctx, TaskRegistration{kind=local_agent, 根会话/父会话归属, QuotaReservation})
    TK-->>CO: TaskHandle{task_id, attempt}
    CO->>AR: run_agent(RunAgentRequest{session_id=member_session, prompt, agent_options, steer, interactive})
    AR->>AR: 实例复用比较 AgentOptions 逐字段（含 extras、source）
    alt AgentOptions 与既有实例不等
        AR-->>CO: AgentError::AgentOptionsConflict（须先 dispose 再重建）
    else 无活动 Run 且两队列为空
        AR-->>CO: RunAgentReceipt{disposition: Started{run_id}}
        CO->>TK: mark_running(handle, RunningResources)
    else 已有活动 Run
        AR->>AR: steer 为 None/Some(true) → 插队队列；Some(false) → followup 队列（严格 FIFO，无优先级）
        AR-->>CO: RunAgentReceipt{disposition: Queued{position}}
    end
    loop 每个 Turn
        LO->>CA: emit context/attachments（CollectType::TurnStart，累加式 waterfall）
        CA-->>LO: payload.attachments（AttachmentType::Steer、AttachmentType::TeammateMailbox）
        LO->>LO: 模型推理 → 工具调用
        LO->>TRT: prepare(ToolCall, ToolCallContext) → invoke(ToolPreparedCall)
        LO->>AR: emit agent-runtime/loop-stage（TurnStart / Before(phase) / After{..} / TurnEnd）
        AR->>TK: progress(handle, TaskProgress)（状态/用量/工具活动变化时，可合并）
    end
    LO-->>AR: LoopEnd{outcome, turn_count}
    AR-->>CO: wait_submission → SubmissionReport{outcome: Executed(RunReport)}
    CO->>CO: 档案 CAS 写 idle + 待发汇报引用（Task 仍是 Running，二者独立）
    CO->>CO: 写 idle_report 到 leader 邮箱 → emit team.inbox.message
    Note over CO,TK: 退出/终止时才 finish(handle, TaskTerminalResult) 或 stop(ctx, TaskId, CancelOrigin)
```

**关键点描述**：

1. **一轮工作的定义**：成员"干完一轮活"= 一次 `run_agent` 并在 `wait_submission(session_id, submission_id)` 上收到 `SubmissionReport`。轮次边界由 Run 决定，不由心跳、轮询或消息条数决定。`RunReport.outcome` 为 `LoopOutcome::{Completed, Stopped, Interrupted, Failed}` 之一，`stop_reason`、`turn_count`、`usage`、`errors` 一并回报，团队据此更新档案与汇报内容。

2. **run 结束 = `idle`，实例与任务都还在**：run settle 后成员档案状态转 `idle`（`TeamManifest` 成员表 CAS 写入空闲态与待发汇报引用），但**实例不自动回收**（转录、`AgentOptions` 快照、工具装配都在实例里），其 `Task` 记录也**仍是 `Running`**——成员执行生命周期跨多个工作轮次，任务只在整个生命周期结束时收敛。两种状态**互相独立**：档案只有 `running` / `idle` / `shutdown_requested` 三值；`Task` 走 `Pending → Running → Completed | Failed | Stopped`（`Stalled` 是后台化工具专用态，成员不使用）。显式回收实例只有一条路径：`dispose(session_id)`。

3. **唤醒 = 再次 `run_agent`**：对同一 `session_id` 再次 `run_agent` 即叫醒空闲成员，前提是 `AgentOptions` 与首次**逐字段相等**（含 `extras` 与 `source`），否则返回 `AgentError::AgentOptionsConflict`。直接后果：团队身份（`codeagent.team.*` 等 `extras` 键）在成员存续期间不可变，改身份必须 `dispose` 后按新 `AgentOptions` 重建实例。

4. **运行时输入队列只有两个，且没有优先级**：

   | 输入形态 | `steer` 取值 | 落入队列 | 生效时机 |
   |---|---|---|---|
   | 运行中插话（用户 / leader 打断性补充） | `None` 或 `Some(true)` | 插队队列 | 下一轮 `TurnStart` 注入 |
   | 等当前 Run 处理完再说的追加 | `Some(false)` | followup 队列 | 当前 Run 结束后作为新的 Run 起点 |

   两队列**严格 FIFO、没有优先级档位**。优先级只存在于**团队侧的选消息顺序**（见关键点 11）：投递哪一条消息由团队侧决定，一旦投给 Runtime，就按 FIFO 执行，运行时不提供抢占或插队语义。

5. **插话注入路径**：插队输入不进入当前 Turn 的上下文，而是在**下一轮 `TurnStart` 的 `context/attachments` waterfall** 中以 `AttachmentType::Steer` 注入，且**只注入 `prompt.text`**（`PromptPart` 不进附件）。这条路径同时是 leader 注入与邮箱排空的唯一入口，团队不自建消息注入通道。

6. **`abort` 是 Run 级，没有 per-turn 取消**：`abort(session_id)` 只中断当前活动 Run，返回 `AbortReceipt{instance_id, run_id, disposition}`，`AbortDisposition::{Accepted, AlreadyInterrupting, NotRunning, StaleRun}`；**排队输入不受影响**，Run 结束后仍会依次执行。旧稿"work 取消令牌 = 只停当前轮、不退出主循环""Escape 只取消当前操作"的能力**没有对应 API**，本期不支持；需要"停手"只能 abort 整个 Run，需要"保留成员"就把实例留着（abort 不 dispose）。

7. **没有"等下一次输入"接口**：运行时没有等待原语可用——`wait_idle()` 只存在于插件具体类型 `AgentHandle` 上（**不在契约里**），其它插件与团队编排拿不到。因此团队侧不允许写"成员阻塞等待下一条指令"的时序：成员空闲就是 Run 已结束、控制权回到 leader，下一次输入由 leader 显式发起 `run_agent`（或用户经 REST `POST /team/{teamName}/messages` 投消息后由 leader 唤醒）。

8. **`dispose` 的排队结算**：`dispose(session_id)` 会把尚未执行的排队输入结算为 `SubmissionOutcome::NotProcessed(NotProcessedReason::Closing)`，对应 `wait_submission` 直接返回，不会悬挂。因此"先 abort 再 dispose"必须按此顺序，且每步检查 disposition，不能假定成功。

9. **配额与容量**：成员登记按**根会话原子预留**派发配额（会话派发默认 10、嵌套深度默认 5），配额计入"待运行 + 运行中"；配额满直接拒绝（F-TC-02），不得静默降级。运行时侧另有 `RuntimeConfig{ max_instances: 128, max_pending_inputs: 64, creation_timeout: 30s, drain_timeout: 30s, outcome_retention: 3600s, outcome_capacity: 1024 }`，超期读取回报 `AgentError::ReportExpired`。

10. **没有 per-run 预算注入**：`LoopLimits` 属于 Loop 引擎，生产装配不设置（默认不限）。"成员每轮最多 200 轮"是**弱约束**——只能靠订阅 `agent-runtime/loop-stage` 的 `TurnStart` 自行计数后 `abort`，或等 agent-runtime 扩展；文档不得写成运行时保证。

11. **成员空闲处理顺序（合并设计 §2.3.3-4）**：成员空闲时按以下顺序处理，顺序即优先级——

    ```
    用户插话 → 整体终止 → 成员终止 → 退出请求 → 计划审批结论
      → 未读来信（leader 优先，同优先级按到达顺序）→ 自主领任务 → 继续等待
    ```

    - **用户插话**永远优先；**整体终止**（团队解散 / 会话销毁）先于**成员终止**（只停本成员）。
    - **退出请求**（`shutdown_member` 的 `close_request`）必须先于普通来信处理，否则会被对等消息积压。
    - **未读来信**优先于自主领任务，避免成员先领活再读信而漏掉 leader 安排；leader 来信优先，同级按到达顺序（F-TC-09 按序阅读）。
    - **自主领任务**经 `SharedWorkListPort`（建/列/查/改/取输出/停 + 原子认领，按 team ID 独立存储，认领以工作项版本、未被认领、依赖已完成为条件），未结任务须向模型说明其标题与描述。
    - 读信失败不得当成"没有新消息"；无团队上下文不入该等待。
    - 这一顺序是**团队侧选消息**的顺序；投递之后 Runtime 队列仍是 FIFO、无优先级。

12. **可观测信号**：`agent/created|started|aborted|disposing|disposed`、`loop/started|aborted|finished`、`session.state_changed|idle|completed|error`、`message.part.delta|updated`、`agent-runtime/loop-stage`、`task.started|task.progress|task.notification|task.subagent_idle`。成员计数与主会话 idle 靠 Task 的活动数与"首个归零补发 `task.subagent_idle`"，团队不另设计数事件。团队事件（`team.member.status.changed` 等 13 类）当前**无发射方、无 `EventMapping`**，实现标为待落地。

13. **终态收敛不在本节发生**：Run 结束只把成员转 `idle`（F-TC-07），不算退出。退出（协商关闭 / 强制终止 / 失联 / 解散 / 会话销毁）见 §3.1 与 §4：`terminate_member` 校验 → `abort` → `dispose` → `stop(ctx, TaskId, CancelOrigin)` → 名册/上下文/工作项绑定/界面投影收敛（F-TC-18），存在待解绑任务时给部分收尾状态。

#### 3.2.1 成员动作 → 运行时动作对照表

旧稿的"双层取消机制"（lifecycle 取消令牌 vs work 取消令牌）整表删除：v2 没有第二层令牌，"整体退出"与"只停当前工作"的区分退化为"是否 `dispose`"。下表把团队业务动作逐一映射到服务方法（`AgentTeam` / `TaskRuntimePort` / `AgentRuntimeService`）与可观察结果：**"调用形态"里的工具入口与"运行时动作"已落地实现，"结果与边界"中的团队侧（写邮箱、写档案、名册/session-meta/任务终态三处收敛）同样已落地**；同一张表里的 REST 入口（`POST /team/...` 等 5 个）与 `task.*` 事件投影**未落地**（见 §3.1.6.6 §2）。

| 成员动作（业务语义） | 调用形态 | 动作链 | 结果与边界 |
|---|---|---|---|
| 发消息（成员 ↔ 成员 / 成员 → leader，F-TC-09） | `SendMessage` 工具（含团队参数的团队路径）/ REST `POST /team/{teamName}/messages` | `AgentTeam::send_message` → 收件人邮箱一次追加 → `team.inbox.message` | 不触碰任何 Run；收件人空闲也照常落盘，下次 `run_agent` 的 `TurnStart` 读到；只接受纯文本广播 |
| 插话（用户 / leader 给运行中成员补充输入） | `run_agent(steer = Some(true))`（或 `None`） | 入插队队列 → 下一轮 `TurnStart` 以 `AttachmentType::Steer` 注入 | 只注入 `prompt.text`；不改当前 Turn 的模型请求与工具执行；不改 `AgentOptions` |
| 追加输入（等当前 Run 结束再说） | `run_agent(steer = Some(false))` | 入 followup 队列，当前 Run 结束后作为新 Run 起点 | 两队列严格 FIFO、无优先级；不改变档案的 `idle` 之外可见状态 |
| 唤醒空闲成员 | `run_agent`（`AgentOptions` 逐字段一致） | 在既有实例上 `Started{run_id}`；档案转 `running` | 字段不一致 → `AgentError::AgentOptionsConflict`，必须先 `dispose` 重建 |
| 请求关闭（协商退出，F-TC-14） | `AgentTeam::shutdown_member` / REST `POST /team/{teamName}/members/{memberName}/shutdown` | 写退出请求到成员邮箱（档案转 `shutdown_requested`） | 不 abort；成员决定接受或带原因拒绝；接受后等当前操作返回才终止；"已请求退出"≠"已退出" |
| 强制终止成员 | `AgentTeam::terminate_member` / REST `DELETE /team/{teamName}/members/{memberName}` | 校验成员/团队/运行状态 → 确认后端停止 → `abort` + `dispose` → `stop(ctx, TaskId, CancelOrigin)` → 移除名册、上下文、工作项绑定与界面投影 | 运行状态不成立返回"未终止"且不改任何状态；任务解绑失败给"部分收尾"结论与原因，不反复重试 |
| 团队解散 / 会话销毁 | `AgentTeam::disband_team` / `SessionDeletedEvent`、`SessionClosedEvent` | 见 §4 三时机；终止动作同上，任务侧由宿主/`TaskSupervisor` 清理 | 解散最多等 10s（每 500ms 检查），仍有活跃成员则返回名单并拒绝解散 |
| 崩溃 / 失联 | 无调用方，由 `MemberSupervisor` 判定 | `abort` → `dispose` → `stop(ctx, TaskId, CancelOrigin)` → 三处收敛 | 由 `session.error` 或 `AgentError::InstanceFaulted` 触发，见 §4.1 |
| 只停当前工作、保留成员 | 无对应 API | — | v2 **不支持**：没有 per-turn 取消，"停手"= abort 整个 Run 且不 dispose |
| 成员阻塞等待下一个指令 | 无对应 API | — | v2 **不支持**：`wait_idle()` 只在插件具体类型 `AgentHandle` 上，不在契约里；空闲 = 控制权回到 leader |

补充边界三条：

- **取消作用域**：`abort` 只影响活动 Run，排队输入继续排队；`dispose` 才把排队输入结算为 `NotProcessed(Closing)`。
- **身份不可变**：任何动作都不得改写 `AgentOptions`（尤其 `extras` 与 `source`），否则下一次 `run_agent` 直接冲突。
- **状态双轨**：档案三态（`running` / `idle` / `shutdown_requested`）与 Task 状态（`Pending → Running → Completed | Failed | Stopped`）分别更新、互不推导；文档不得用 Task 状态替代成员可见状态。

### 4. 核心时序图——团队回收（三时机）

> **实现状态**：✅ Team 侧已落地（`TeamArchive`/`OrphanSweeper` 的回收判据、`cleanup_orphan_teams`、`TeamPaths::remove_team_dir`）。已落地且被本节依赖的旁路能力：`SessionDeletedEvent` / `SessionClosedEvent` 订阅面、`AgentRuntimeService::status/abort/dispose`、`FileSystemService` 原子写。⛔ 桩：`SessionForkService::list_children`（返回空且未挂载）、`fork_session`（返回 `ForkError::Persistence`）、`session-worktree`（"not implemented"）——三者都不得作为回收判定依据。Task 侧 `TaskService` 未落地。
>
> **实现口径**：任务侧没有"团队可调用的会话级清理入口"。清理由**宿主 / `TaskSupervisor`** 承担：父代理执行结束清理其命令与前台子代理；会话关闭撤销该会话的派发（取消后台 MCP 与工作流，并使迟到结果失效）；回退按父会话与分支边界取消。团队只负责终止成员执行体、清理档案与邮箱。

三个回收时机不变（F-TC-19）：**会话销毁时**收尾本会话登记的团队、**用户主动解散时**请全体非 leader 成员退出、**下次启动时**扫描团队数据目录清残留。

```mermaid
sequenceDiagram
    participant SE as SessionService
    participant CO as AgentTeam
    participant AR as AgentRuntimeService
    participant TK as TaskService
    participant FS as FileStore

    Note over SE,TK: 时机一 会话销毁（SessionDeletedEvent / SessionClosedEvent）
    SE->>CO: emit SessionDeletedEvent / SessionClosedEvent
    CO->>CO: 由会话绑定与 TeamManifest.leader_session 反查本会话登记的团队
    loop 每个团队
        CO->>AR: abort / dispose 运行中成员
        CO->>TK: stop(ctx, TaskId, CancelOrigin)（成员任务收敛为 Stopped）
        CO->>CO: 会话关闭侧撤销派发由宿主 / TaskSupervisor 完成
        CO->>FS: 清理团队目录（team.json 与 mailbox/ 下的消息文件）
    end
    Note over CO: 单团队失败只记日志，不阻塞会话销毁

    Note over CO: 时机二 用户主动解散（TeamDelete 工具 / disband_team）
    CO->>CO: 向全体活跃非 leader 成员写退出请求
    loop 上限 10s，每 500ms 检查
        CO->>AR: status(member_session)
        AR-->>CO: AgentSnapshot（是否仍有活动 Run）
    end
    alt 全体已退出（无活动 Run 且名册成员清空）
        CO->>TK: 各成员任务 stop / finish
        CO->>FS: 清理团队目录
        CO->>CO: emit team.deleted
    else 仍有活跃成员
        CO->>CO: 拒绝解散，返回需手动终止的成员名单
    end

    Note over CO: 时机三 插件 activation 启动扫描
    CO->>FS: 扫 {config_home}/teams/*，逐个读 team.json
    loop 每个团队目录
        CO->>CO: 四条件判定：可解析 + 非当前会话 + 无活跃成员 + 超保留期 7 天
        alt 四条同时成立
            CO->>TK: 相关任务按保留策略归档或删除（默认 30 天）
            CO->>FS: 先处理已登记工作树（本期为桩），再清理团队目录
        else 任一不成立
            CO->>CO: 跳过并记录待处理（宁可留残留，不误删）
        end
    end
```

**三时机的判定与失败处理**：

| 时机 | 触发源 | 判定条件 | 清理动作 | 失败处理 |
|---|---|---|---|---|
| 会话销毁 | `SessionDeletedEvent` / `SessionClosedEvent`（Cordis 事件） | 该团队登记在本会话（会话绑定 + `TeamManifest.leader_session` 一致） | 逐成员 `abort` → `dispose`；成员任务 `stop(ctx, TaskId, CancelOrigin)`；清理团队目录与邮箱；派发撤销由宿主 / `TaskSupervisor` 完成 | 单团队失败只记日志、继续下一个；会话销毁不等团队收尾 |
| 用户解散 | `TeamDelete` 工具 / `disband_team` | 全体活跃非 leader 成员已无活动 Run（`status()` 非 `Busy`） | 同上；成功后 emit `team.deleted` | 10s（每 500ms 检查）内仍有活跃成员 → **拒绝解散**，返回名单，不改任何状态 |
| 启动扫描 | 插件 activation | 四条同时成立：①`team.json` 可解析；②非当前会话；③无活跃成员（`status()` 非 `Busy`）；④创建时间超过保留期（默认 7 天） | 任务记录按保留策略归档或删除；工作树（桩）→ 团队目录 | 任一条件不成立即跳过并记录待处理；单团队失败不影响其它 |

**关键点描述**：

1. **会话销毁改为事件订阅**：旧稿"注册清理函数、销毁时回调"在 Cordis 里没有承载。v2 订阅 `SessionDeletedEvent` / `SessionClosedEvent`，处理器反查团队并收尾；必须幂等（两个事件都可能到，成员也可能已被手动终止），重复执行不得产生副作用。

2. **任务清理的描述边界**：团队不发"清会话"请求；任务的终止走 `stop(ctx, TaskId, CancelOrigin)`（`CancelOrigin` 保留主动终止、系统清理、回退等来源），终态走 `finish(handle, TaskTerminalResult) -> TerminalReceipt`（按 `task_id + attempt + revision` 比较更新，只允许一个终态胜出）。会话级"撤销派发、使迟到结果失效"由宿主 / `TaskSupervisor` 承担，团队文档不得写成自己完成。

3. **解散 = 请退 + 有上限地等**：解散先给全体活跃非 leader 成员写退出请求（协商，不是强杀，F-TC-14），再以 **10s 上限、每 500ms 检查** 观察 `status()`；超时仍有活跃成员就**阻止解散**并返回名单。这是"防强杀正在进行的工作"的唯一手段。

4. **启动扫描四条件 Rust 化**：旧稿"无活跃终端页成员"来自分屏形态，本期无分屏成员，改为**无活跃成员**（`AgentRuntimeService::status()` 的 `agent_state.status` 非 `Busy`）。四个可判定布尔：反序列化成功、`leader_session != 当前会话`、`status()` 非 Busy、`created_at` 早于 `now - 保留期`。保留期默认 7 天、只接受正数、可整体关闭（`CODEAGENT_CLEANUP_ORPHANED_TEAMS_DAYS` / `..._DISABLED`，禁用值 `1`）。系统重启后首次观测只记基线，不立即判为残留。

5. **回收顺序与"宁可留残留"保留**：顺序仍是 **已登记工作树 → 团队目录 → 任务记录**（任务记录默认按 30 天保留策略归档或删除）。但本期"工作树"是**桩**（`session-worktree` 返回 "not implemented"），"先收回工作副本"这一步**标为待落地**——落地前不得承诺已清理工作副本。回收须核验目录归属、后端存活与有效变更；无法确认时记录待处理。

6. **不得用 `list_children` / `session-worktree` 作判定依据**：`SessionForkService::list_children` 是桩（返回空、未挂载），`fork_session` 返回 `ForkError::Persistence`；"扫子会话找成员""列工作树找工作副本"这类判定一律不得写入回收条件——它们永远返回空，会让残留永远不被回收或误判可删。

7. **目录删除的承载**：`FileStore` 只覆盖 `write_text` / `read_text` / `stat` / `resolve`，`StorageService` 覆盖文件级 `delete_file`，**都不覆盖目录删除**。团队目录清理（删 `team.json` 与 `mailbox/` 下消息文件、再移除目录）按标准文件系统操作执行，具体承载与错误映射标为待落地。

8. **档案是唯一事实源**：`TeamManifest` 带 `team_id`、`revision`、`leader_id`、leader 会话与成员表（成员含 ID、名称、类型、后端/页标识、cwd、worktree、初始任务、模型、颜色、订阅、先出计划、状态、权限模式）。读失败（IO/权限）与"没有该团队"必须区分；反序列化失败视为损坏，**不按残留处理、不覆盖写**（F-TC-04），只记日志留待人工处理；写入是"临时文件与目标同目录 + 刷盘 + 校验版本 + 原子替换"。

9. **单团队失败隔离**：三个时机里所有循环都是"逐个团队独立处理"，一个团队的失败不影响其余团队，也不回滚已成功的部分。

### 4.1 核心时序图——心跳与存活判定（阶段心跳 + 分级超时 + 缓冲期交叉验证）

> **实现状态**：✅ Team 侧已落地（`team/liveness.rs` 按运行时信号推导阶段并做分级判定，不落心跳文件）。信号来源 ✅ 已落地：`AgentRuntimeService::status()`、`session.state_changed|idle|completed|error`、`agent-runtime/loop-stage`；Task 侧未落地。
>
> **口径更正（不是"删除心跳"）**：15 秒心跳与 **60/300/600/60/30 秒**分级阈值、**30 秒缓冲**、崩溃立即收场这些规格全部保留。变化的是承载：**本期 in-process 的心跳由 `MemberSupervisor` / `TeamBackend` 以"内存阶段记录"维护——不写心跳文件、不加任何文件锁**；旧的"成员端 15s 写文件 + leader 30s 扫目录"改为"成员端阶段更新（内存）+ leader 端 15s/30s 巡检（内存投影）"。分屏（tmux/iTerm2）后端后置，届时才引入租约文件。理由：同进程成员的存活已由 `status()` 完整可观测，再写一份文件就是**第二个事实源**，必然与之打架（文件缺失但 Run 活着 / 进程崩了留下过期文件）；而跨进程成员本来也无法用 `run_agent` 驱动，文件救不了它。

```mermaid
sequenceDiagram
    participant MB as 成员代理
    participant MS as MemberSupervisor
    participant AR as AgentRuntimeService
    participant SE as SessionService
    participant TS as AgentTeam
    participant TK as TaskService

    Note over MB,AR: 成员端：内存阶段更新，不写文件
    MB->>AR: 驱动 Run（模型-工具循环）
    AR->>MS: agent-runtime/loop-stage（TurnStart / Before / After{..} / TurnEnd / LoopEnd）
    SE->>MS: session.state_changed / session.idle / session.completed / session.error
    MS->>MS: 内存投影：阶段 + 迭代进度 + 最近进展时间（单调时钟）
    loop 每 15s
        MS->>MS: 更新心跳与迭代进度（内存，无 IO，无锁）
    end

    Note over TS: leader 端：15s/30s 巡检同一内存投影
    loop 每 30s
        TS->>AR: status(member_session)
        AR-->>TS: AgentSnapshot{agent_state{status, loop_status, agent_status}}
        TS->>TS: 由运行时事实推导 phase（见阈值表）
        alt phase = crashed（阈值 0）
            TS->>TS: 立即判死，不给缓冲
        else 距最近进展超过该 phase 阈值
            TS->>TS: 记 stale 与 grace_deadline（+30s 缓冲）
            alt 缓冲期内收到新响应或有进展（新 loop-stage / TurnStart / session.* 事件）
                TS->>TS: 撤销处置，仅提示
            else 缓冲到期仍无进展
                TS->>TS: 判死
            end
        else 未超阈值
            TS->>TS: 清除 stale 标记
        end
    end
    Note over TS,TK: 判死动作序列（F-TC-16）
    TS->>TS: terminate_member（校验成员/团队/运行状态）
    TS->>AR: abort(member_session)
    AR-->>TS: AbortReceipt{instance_id, run_id, disposition}
    TS->>AR: dispose(member_session)
    TS->>TK: stop(ctx, TaskId, CancelOrigin)
    TS->>TS: 名册/上下文/工作项绑定/界面投影收敛 → emit team.member.terminated{reason}
```

**phase 与分级超时阈值表**（阈值沿用 F-TC-16 / 合并设计 §2.3.3，判据是运行时事实）：

| Phase | 由哪些运行时事实推导 | 超时阈值 | 超时后的处置 |
|---|---|---|---|
| spawning（生成） | 已 `create_session` 但未观察到 `agent/started`（`AgentStatus::Creating`） | 60s | 进入 30s 缓冲，缓冲期后判死 |
| querying（查询） | `status` 为 `Busy` 且最近一次 `loop-stage` 是 `Before(ModelRequest)` | 300s | 进入缓冲，缓冲期后判死 |
| tool_running（工具执行） | `status` 为 `Busy` 且最近一次是 `After(ModelRequest){tool_call_count > 0}`，其后尚无 `TurnEnd` | 600s | 进入缓冲，缓冲期后判死 |
| idle（空闲） | 档案 `idle` 且 `status` 非 `Busy`（无活动 Run，实例保留） | 60s | 不判死：空闲是正常态，该行只用于界面陈旧度提示与巡检节奏 |
| terminating（退出） | 已发 `terminate_member` / `abort` 但 `status` 尚未进入 `Idle` / `Disposed` | 30s | 升级为强制 `dispose`；仍失败则记日志、留待启动清理 |
| crashed（崩溃） | `session.error`，或 `AgentError::InstanceFaulted` / `WorkerFaulted` | 0（立即） | 立即判死，不给缓冲 |

**关键点描述**：

1. **内存阶段记录是本期唯一的心跳载体**：`MemberSupervisor` / `TeamBackend` 维护"阶段 + 迭代进度 + 最近进展时间"，每 15s 刷新一次，零 IO、零锁；leader 侧的巡检读同一份投影，不再扫目录、不再解析文件。进程内不存在第二份存活事实。

2. **phase 是推导值，不是成员上报值**：成员不上报 phase（没有上报 API）。团队侧按上表把 `status()` + 最近事件映射成 phase；映射不到任何一行时按 `querying` 处理并记诊断日志（不猜成 `idle`，避免把"卡住"误判成"空闲"）。

3. **阈值语义是"多久没有响应"，不是"在某步停留多久"**：计时起点是"最近一次可见进展"，不是"进入某 phase 的时刻"；持续流式输出或持续调用工具的成员，其计时被每次 `After` / `TurnStart` 重置，长任务不算失联。**计时用单调时钟**，不受系统时间跳变影响。

4. **30s 缓冲与"有进展即取消"**：超阈值后不立即处置，先给 30 秒缓冲；缓冲期内收到新响应或有进展（新的 `loop-stage`，尤其 `TurnStart`，或 `session.*` 事件）即取消处置，只记一次提示。`crashed` 例外（阈值 0，立即收场）。系统重启后首次观测只记基线、不判定（F-TC-16）。

5. **判死动作序列**：`terminate_member`（校验成员存在、属于本团队、仍在运行）→ `abort(member_session)` → `dispose(member_session)` → `stop(ctx, TaskId, CancelOrigin)` → **名册 / 上下文 / 工作项绑定 / 界面投影**收敛 → emit `team.member.terminated{reason}`。`AbortReceipt.disposition` 为 `NotRunning` 表示 Run 已自然结束，仍继续 `dispose` 完成收敛；`stop` 失败只记日志，不阻塞前三步（best-effort）。

6. **"可能失联"是中间态**：stale 记录只用于界面提示与日志，不对外承诺，也不写 `team.member.status.changed`（该事件只有 `running` / `idle` / `shutdown_requested` 三值）。"成员还在响应但任务永不完成"的卡死检测不到——文档不得声称覆盖。

7. **分屏后端后置（⛔ 本期不做）**：成员成为独立进程、`run_agent` 驱动不了它时，才需要租约文件，且约束是：**每成员一个文件、只有成员自己能写、原子替换，内容带两个计数器（进程 `renewed_at`/`expires_at` 与循环 `progress_seq`/`last_progress_at`）加 `pid`/`boot_id`**，leader 只读不写。**单写者模型下不需要文件锁**——写入方只有一个进程，读方只读，因此"锁 + 重试 + 退避"整套不需要；`progress_seq` 单调递增可识别"同一成员的旧租约"，也可与 `renewed_at` 分开判断"进程活着但循环卡死"。同理消息箱禁止多进程写同一个文件。届时心跳刷新周期（15s）与阈值表保持不变，只是承载换成租约文件。

**挂死检测的触发场景（leader 侧，in-process）**

> 成员**不需要主动上报任何东西**：观察者（`MemberSupervisor`/`AgentTeam`）与被观察者（成员 Run）在同一进程，
> 且 `AgentRuntimeService` 本身就是心跳源。省略的只是**落盘的心跳文件**，不是心跳机制。
> **注意能力边界**：in-process 的判死是"基于进展的看门狗 + 协作式取消"，能覆盖"不再产生进展"，
> 不能覆盖"持续产生进展但永不结束"，也不能强制杀死**不响应取消**的用户态代码（详见下表最后三行）。

| 场景 | 谁先发现 | 观察依据 | 处置 | 能否真正停下 |
|---|---|---|---|---|
| 模型请求卡住（querying） | Supervisor 30s 巡检 | `status = Busy` 且最近是 `Before(ModelRequest)`，距最近进展 > 300s | 记 stale + 30s 缓冲；缓冲内无新事件 → 判死序列 | 能：`abort` 取消 Run 令牌，模型调用按取消收敛 |
| 工具/IO 卡在**可取消**异步点（tool_running） | 同上 | 最近是 `After(ModelRequest){tool_call_count > 0}` 且其后无 `TurnEnd`，> 600s | 同上；工具侧 600s deadline 通常先报超时/取消 | 能：工具执行以取消令牌 + deadline 协作退出 |
| 工具内部**不可取消**（阻塞 syscall、死锁、在工具实现里 CPU 自旋） | Supervisor 只能看到"无进展" | `abort` 回执 `Accepted`，但 Run 在终止窗口（30s）内不收敛 | 升级 `dispose`；仍不收敛 → 记 WARN + 进"资源未回收"对账清单 | **不能**：in-process 无法强杀一个不响应的用户态执行体。依赖宿主的进程级看门狗/超时 kill，或下次启动对账收敛；**文档不承诺"必被杀死"** |
| 无限进展的循环（每轮都发 `TurnStart`/`After`，永不结束） | 检测不到 | 进展始终新鲜，阈值永不触发 | 只能靠 per-run 预算（`LoopLimits{max_turns, max_tokens, max_tool_calls}`）或按 `loop-stage` 计 `TurnEnd` 次数到上限后 `abort`（弱约束） | 取决于预算是否装配：**当前生产未注入 `LoopLimits`（`with_limits` 仅测试使用），属待补项** |
| 成员 panic / worker 崩 | runtime 自身（推送） | `session.error`、`AgentError::WorkerFaulted` / `InstanceFaulted` | `crashed` 阈值 0，立即判死，不给缓冲 | 能：执行体已终止，只需收敛记录 |
| 创建卡住（spawning） | Supervisor | 已 `create_session` 但无 `agent/started`（`AgentStatus::Creating`）> 60s | 判死 + 回滚名册与邮箱绑定 | 能：`dispose` 未完成的实例 |
| 退出卡住（terminating） | Supervisor | 已发 `terminate_member`/`abort`，`status` 30s 内未进入 `Idle`/`Disposed` | 升级 `dispose`；仍不动记 WARN、留待启动清理 | 同"不可取消"行 |
| 整个进程崩溃 | 下次启动 | `TaskAttempt` 仍活动但租约无人持有 | 对账收敛为 `Stopped(crashed)`，见 §4.1.1 | 能：进程已不在，只剩记录 |
| 分屏成员（跨进程，后置） | leader 读租约 + 成员侧自愈 | `progress_seq` 停滞（循环）/ `expires_at` 过期（进程）/ `pid` 不存在 | 同阈值表；成员侧先 `abort` 自愈，leader 兜底 SIGTERM→SIGKILL | 能：跨进程可以强杀（见 §4.1.2） |

> **判死的"人证物证"**：① 运行时事实（`status()`、`loop-stage`、`session.*`）说明"多久没进展"；② `abort`/`dispose` 的回执说明"是否真的停下"；③ `TaskAttempt` 的租约说明"执行体是否还在"。三者缺一不可——只看超时会把 GC 暂停/慢工具误杀，只看回执会在 worker 卡死时谎报成功。

**为什么"卡在 loop 里"不能只靠 status**：`status()` 在 hang 期间会一直是 `Busy`，它区分不了"正在思考/执行"与"卡在某个 await 上"。能区分的只有**进展的年龄**（多久没看到 `loop-stage`/`session.*`）与**阶段的最近一次事件**；因此判死口径必须是"最近一次可见进展 + 该 phase 的阈值"，而不是"status 是否 Busy"。`status` 只用来判断"是否还在跑"和取 `loop_status`，不承担"是否卡住"的判断。

#### 4.1.1 存活事实的落点与重启对账

> **结论先给**：**"活着"不进磁盘，"活过"和"做过什么"进磁盘。** 15 秒心跳只服务**进程内**的活体判死；
> 跨重启的判定不读心跳时间戳，改读 Task 服务的租约与代次事实 + 团队档案。因此不需要心跳文件，也不存在
> "状态没落盘"的缺口——落盘的是**可对账的事实**，不是心跳。

**三类事实的落点（谁写、什么时候写）**：

| 事实 | 落点（持久） | 写者 | 写入时机 |
|---|---|---|---|
| 成员在册与档案状态（`running`/`idle`/`shutdown_requested`） | `TeamManifest.members[].status` + `revision`（`team.json`，原子替换） | 团队（单写者） | **只在状态迁移时**写（工作轮起止、收到关闭请求、退出），不按 15s 写 |
| 这一轮工作是否仍在执行 | `TaskAttempt{status, revision, lease_owner, lease_epoch, usage, updated_at}`（SQLite） | Task 服务（`mark_running`/`progress`/`finish`/`stop`） | 登记、每轮工具调用后的 `progress`、终态 |
| 会话属于哪个团队/成员 | session-meta `(plugin_name="codeagent.team", name="membership")` | 团队 | 派生时写一次，退出时删 |
| 最近一次可见进展（进程内） | `MemberSupervisor` 内存投影（单调时钟） | 团队 | 每次 `loop-stage`/`session.*` 事件 + 15s 刷新 |

**为什么 15s 心跳不落盘**：

1. **写放大**：`team.json` 是整档原子替换，15s 一次 × 成员数会把"心跳"变成"持续重写名册"，
   而它承载的信息（"刚才还活着"）在进程崩溃后立刻失效，写下去只有**假精确**（文件停在上次写入，
   与实际死活无关）。
2. **语义错位**：15s 心跳回答的是"现在有没有响应"，这只有在**同一进程还活着**时才有意义；
   重启后这个问题的正确答案是"上一轮已被中断"，而中断事实由租约/attempt 状态给出，不需要心跳。
3. **不需要第二份事实源**：Task 服务已经在持久层为每个 attempt 写 `status`/`lease_owner`/`revision`，
   并带 CAS，团队再造一份心跳文件就会与之漂移。

**重启 / 会话恢复时的对账算法**（启动或 `SessionRestoreEvent` 后执行一次，逐步可失败重试）：

| 步骤 | 判据 | 处理 |
|---|---|---|
| 1 | 读 `TeamManifest.members[]`，取每个成员的 `latest_attempt` | 以档案 + Task 两处事实对齐 |
| 2 | attempt 不存在，或已是终态（`Completed`/`Failed`/`Stopped`） | 成员状态以终态为准：`Completed` → `idle`；`Stopped`/`Failed` 且档案已标退出 → `terminated`；顺手修正档案（`revision` CAS） |
| 3 | attempt 为 `Pending`/`Running`，且 `lease_owner`/`lease_epoch` **仍由当前进程持有**（热重载、同进程恢复） | 保持 `running`，交回 `MemberSupervisor` 继续巡检 |
| 4 | attempt 为 `Pending`/`Running`，但租约**不再被任何活动执行体持有** | 视为中断：`finish(handle, Stopped{reason=crashed})`（或由 `TaskSupervisor` 对账收敛）→ 生成恢复候选（`Subagent::query_recovery_candidates`）→ 成员转 `idle` 并标注"上一轮被中断"。**判据是租约，不是"心跳文件缺失"** |
| 5 | 档案有成员但 session-meta 指针缺失 | 会话 Active 时按档案补写指针；两处冲突时以 session-meta 为准（它更接近"这个会话是谁"） |
| 6 | 任一步失败 | 保留档案与 attempt、记 WARN、留待下次对账；**不得删除档案，也不得猜成 `terminated` 以外的状态** |

**与规格的对应**：F-TC-16 的"分级阈值 + 30 秒缓冲"作用于**活体进程内**；"崩溃立即收场"在跨重启场景由
步骤 4 的租约对账实现（等价于 `crashed` 阈值 0）。界面若要显示"最后一次活动"（如"3 分钟前"），
用 `TaskAttempt.updated_at`（`progress()` 事务已更新）或 `TeamManifest.members[].last_seen_at`（wall clock，
随状态迁移与进度上报顺带写，**不单开写路径**）；该字段只用于展示，**不参与判死**。

#### 4.1.2 非 in-process（分屏）成员的存活与判死（后置能力，设计先定）

> **现状**：该形态 ⛔ 不存在。`AgentRuntimeService::run_agent` 只能驱动**本进程**实例，分屏后端（tmux/iTerm2）
> 既没有成员进程启动器，也没有控制通道。因此"非 in-process 怎么判死"今天的正确答案是：**没有执行路径，
> 也就没有判死对象**。下面的方案是接通这条路径时必须一起交付的三件套，不能只补心跳文件。

**先补齐的前置能力（缺一不可）**：

| 前置 | 作用 | 当前状态 |
|---|---|---|
| 成员进程启动器 | 在 tmux/iTerm2 或本地子进程里拉起一个成员执行体（绑定 `member_agent_id`、`task_id`、团队目录） | ⛔ 无（`local_subprocess_executor` 只提供子进程执行底座，不含终端页后端） |
| 控制通道 | leader → 成员：投递/插话/关闭；成员 → leader：事件与结果（stdio 管道或本地 socket） | ⛔ 无 |
| 租约文件 | 成员写、leader 只读的存活证据 | ⛔ 无（见下） |
| **会话归属约束** | 成员进程必须**独占**自己的会话转录（`session_id = member_agent_id`）；leader 只读它的转录，绝不与它写同一文件 | 设计约束，无实现 |

**心跳是刚需：跨进程必须由成员写，但要写"租约"，不是"我还活着"**

> 只有观察者看不到被观察者时才需要成员自己写心跳——正是分屏形态。但**单一时间戳会掩盖 loop 卡死**：
> 如果心跳任务不管循环有没有进展都每 15s 刷新一次"我还活着"，成员主循环死锁时文件照样新鲜，
> 与旧方案"文件一直在写、进程其实已僵"是同一个坑。因此租约必须带**两个语义不同的计数器**。

**租约文件**：

- 路径：`{config_home}/teams/<team>/members/<member_id>/lease.json`；
- 写者**只有一个**：成员侧心跳任务（单写者 ⇒ 无需文件锁）；leader 只读；临时文件 + `rename` 原子替换，读不到半截 JSON；
- **loop 不直接写文件**：循环只更新进程内原子量（`progress_seq`、`phase`、`last_progress_at`），由心跳任务每 15s 合并写出——既保持单写者，又让"进程活着"与"循环在动"成为两件可分别判断的事；
- 读失败 ≠ 成员死亡：报 `LeaseUnreadable` 并重试，不据此判死。

| 字段 | 语义 | 由谁更新 | 用来判什么 |
|---|---|---|---|
| `attempt` | 该租约属于哪个执行代次 | 心跳任务（启动时写） | 与 `TaskAttempt` 对齐；旧代次租约不得冒充新代次 |
| `renewed_at` / `expires_at` | **进程**存活：每 15s 续 `expires_at = now + 3×15s` | 心跳任务 | 过期 ⇒ 进程已死/被挂起 ⇒ 进程级处置 |
| `phase` | 循环当前阶段（spawning/querying/tool_running/idle/terminating/crashed） | 循环更新、心跳任务写出 | 选哪一档阈值 |
| `progress_seq` / `last_progress_at` | **循环**进展：只在 `TurnStart` / `After` / `TurnEnd` 等事件推进 | 循环更新、心跳任务写出 | **判死的主依据**（与 in-process 同口径） |
| `pid` / `boot_id` | 进程身份；`boot_id` 防机器重启后 pid 复用 | 启动时写一次 | 交叉验证 |
| `backend` | tmux / iTerm2 / local-subprocess | 启动时写一次 | 终止策略分发 |

**两层判死：成员先自愈，leader 再兜底**

| 层 | 观察者 | 判据 | 动作 |
|---|---|---|---|
| 第一层（成员侧） | 成员进程内的 supervisor | `progress_seq` 停滞超该 phase 阈值 + 30s 缓冲 | **自己 `abort` 自己的 run**（同进程、可协作取消），把 `phase=crashed|stalled` 写进租约并上报控制通道；进程不死就不需要 leader 杀 |
| 第二层（leader 侧） | leader 读租约（15s/30s 巡检） | ① `expires_at` 过期（不再续约）；② `renewed_at` 新鲜但 `progress_seq` 长期不动（进程活着、循环卡死且成员侧未能自愈）；③ `pid` 不存在 / `boot_id` 变化 | ①③ → 按 `crashed` 走进程级终止；② → 先 `request_stop`，30s 不收敛再 `SIGTERM` → 5s → `SIGKILL`（进程树，经 `SubprocessExecutor`） |

**判定规则（与 in-process 共用同一张阈值表）**：

1. 读租约 → `phase`、`progress_seq`、`last_progress_at`、`renewed_at`、`expires_at`、`pid`/`boot_id`；
2. `progress_seq` 比上次观测推进 ⇒ 撤销 stale（等价于 in-process 收到新事件）；
3. `now - last_progress_at` 超该 phase 阈值 ⇒ 30s 缓冲；缓冲内 `progress_seq` 又推进 ⇒ 撤销；`crashed` 阈值 0，立即收场；
4. 仍不推进 ⇒ 走第二层判死动作；
5. `expires_at` 过期 / `pid` 不存在 / `boot_id` 变化 ⇒ 直接按 `crashed`，不等阈值。

**为什么不能只写"我还活着"**：单计数器租约区分不了"进程活着但循环卡死"与"两者都正常"，而前者恰恰是最需要处理的一类；把 `renewed_at`（进程）与 `progress_seq`（循环）分开，才能复用 in-process 的同一套 phase 阈值，也才能让成员侧先自愈、leader 只兜底。

**比 in-process 强的地方**：跨进程可以**强杀**——`SIGKILL` 一定能停住"不响应取消"的代码，in-process 做不到。代价是新增失败模式（管道背压、时钟偏差、文件不可读、控制通道断开），所以判死必须"租约（两个计数器）+ pid/boot_id + 控制通道 ping"交叉，不能只看其中一路。

**leader 重启后**：成员进程与租约继续存在 ⇒ leader 读租约重新附着（`progress_seq` 继续推进就不处置）；控制通道断开则尝试重连，重连失败按"控制通道不可用"处理（可停可留，由策略决定），**不得**因为 leader 自己重启就把成员判死。

**时钟与偏差**：`last_progress_at` / `expires_at` 由成员用**自己的 wall clock** 写，leader 用自己时钟比较。同机偏差可忽略；跨机器（本期不做）必须改成"leader 侧观测 `progress_seq` 停滞时长"，或引入带偏移估计的租约协议。

### 4.2 核心时序图——成员通信（消息箱投递）

> **实现状态**：✅ 邮箱读写已落地（`team/mailbox.rs` 的 `append`/`pending`/`mark_read` + 收件人游标）；承载能力 ✅ 已落地：`StorageService::append_jsonl` + `FileSystemService::list_dir` + `SessionMetaService` 游标。⛔ 未落地：`team.inbox.message` 事件本身（无发射方，SSE 白名单只登记 4 个 team 事件）。

每个收件人有一个**独立持久邮箱**目录，目录内按发送者分片为追加文件：`{config_home}/teams/<team>/mailbox/<recipient>/<sender>.jsonl`。**每个分片文件只有一个写者（该发送者）**，因此**不需要文件锁、不需要重试、不需要退避**；读方按目录扫描，每个分片只读尾部即可拿到新消息。消息记录字段：`seq`（该分片内的存储序号，单调递增）、`message_id`、`sender`、`received_at`、`body`、`summary`（5–10 词预览）、`color`，协议消息另含 `request_id`、`category`、`expires_at`。跨分片按 `(received_at, sender, seq)` 归并即得收件人视角的到达顺序。**已读状态不在消息记录里**——它属于收件人，另存游标（见下方"已读游标"）。

```mermaid
sequenceDiagram
    participant AL as Leader 会话
    participant TRT as ToolRuntimeService
    participant CO as AgentTeam
    participant FS as FileStore
    participant ST as StorageService
    participant AR as AgentRuntimeService

    Note over AL,ST: 单发（F-TC-09）：一条消息 = 一个分片文件的一次追加
    AL->>TRT: prepare(ToolCall, ToolCallContext) → invoke(ToolPreparedCall)
    TRT->>CO: 团队路径 → send_message(team, sender, recipient, content)
    CO->>CO: 校验收件人在册（TeamManifest）且未 Disposed（存活只查 status()，不读文件）
    alt 收件人不在册
        CO-->>TRT: 失败：收件人不存在（不落盘）
    else 在册
        CO->>CO: 分类：纯文本 / 团队协议消息 / 未知类别
        alt 结构化协议消息
            CO->>CO: 只允许单发，广播直接拒绝
        end
        CO->>ST: append_jsonl("mailbox/<recipient>/<sender>.jsonl", record)
        ST-->>CO: 追加成功（单写者，无锁、无重试）
        CO->>CO: emit team.inbox.message{team_name, recipient_name, sender_name, message_text, timestamp}
        Note over CO: 收件人是否空闲不影响写入结果
    end

    Note over AL,ST: 广播（F-TC-09）：逐成员各写一份，排除发送者
    AL->>TRT: prepare → invoke
    TRT->>CO: send_message(..., broadcast)
    CO->>CO: 只接受纯文本广播（协议消息禁止广播，F-TC-10）
    loop 名册中每个活跃成员（排除发送者）
        CO->>ST: append_jsonl("mailbox/<member>/<sender>.jsonl", record)
        CO->>CO: emit team.inbox.message（收件人=该成员）
    end
    Note over CO: 个别成员写入失败 → 记日志并继续其余成员

    Note over CO,AR: 读取（成员或 leader 下一次 Run 的 TurnStart）
    CO->>FS: read_text 各 <sender>.jsonl 尾部（按文件名即发送者分片）
    CO->>CO: 按 (received_at, sender, seq) 归并；交给执行端，成功后推进收件人游标
    CO->>AR: 经 context/attachments 注入（TeammateMailbox）
```

**关键点描述**：

1. **写入承载二选一，都有原子性兜底**：追加用 `StorageService::append_jsonl`；需要整体替换的单条记录用 `FileStore::write_text`（临时文件与目标同目录 + 刷盘 + 原子替换）。二者都不需要额外锁——**单写者**才是并发安全的来源，不是锁。

2. **文件锁 / 重试 / 退避全部删除**：旧稿"文件锁 + 最多 10 次重试 + 5–100ms 退避"在 v2 里没有依赖可用，也不需要：发送者只写自己的 `<sender>.jsonl`，不存在两个写者争同一文件。跨进程分屏（后置）同样成立；**禁止多进程写同一个消息箱文件**，这条是文件布局的前提。

3. **"收件人不在场暂存"退化为"文件本来就在盘上"**：不需要额外暂存机制，也不需要进程序列化。收件人空闲或进程重启后，下一次 `run_agent` 的 `TurnStart` 读邮箱即可看到未读；跨轮、跨进程天然存活（F-TC-09）。

4. **已读与不重复处理（F-TC-09）**：一条消息一旦标记已读，即使后续处理失败也不得再作为新消息出现；**邮箱读失败与无新消息必须分开**（读失败报失败，不得当成"没有新消息"）；读取后**先交给执行端处理，处理成功才推进收件人游标**（处理失败不推进，宁可重复投递一次，也不丢消息）。游标内容 `{ "<sender>": { last_read_seq, read_at } }`，落点见下方"已读游标"；`seq <= last_read_seq` 即视为已读，已读项不重新出现。

5. **广播 = 逐成员各写一份**：遍历名册中每个活跃成员（排除发送者），各写一份自己的 `<sender>.jsonl` 并各发一条 `team.inbox.message`。个别收件人写入失败只记日志并继续（F-TC-14 一致口径）；**只接受纯文本广播**，结构化协议消息广播直接拒绝（F-TC-10）。

6. **协议消息归属收敛**：合并设计 §2.3.3 列出的 8 类系统消息里，权限请求/响应、沙箱权限请求/响应、计划审批响应**不再由团队消息箱承载**——它们由 `permission` / `permission-approval` / `question` 服务承担（`tool.execute.ask` waterfall → `CreateAskRequest` → `PermissionApprovalService` → `permission.asked/replied/timeout` → `POST /api/v{1,2}/permission/{requestID}/reply`），成员身份经 `ToolExecuteAskAgent{id, name, color}` 带到 `PendingPermission.agent_id/agent_name/agent_color`，团队只做身份解析与配色。团队侧只消费/投递 6 类团队特有消息：

   | 协议消息 | 处理方 | 业务承诺 | 说明 |
   |---|---|---|---|
   | `idle_report` | 交模型（leader） | F-TC-07 空闲汇报：空闲原因 / 完成状态 / 失败原因（过长截断）/ 工作项标识 / 上一轮简讯 | 写入 leader 邮箱，下一轮 `TurnStart` 注入；仅普通汇报且 leader 无运行中工作时才唤醒（摘要约 120 字符） |
   | `close_request` | 交模型（成员） | F-TC-14 协商退出：成员决定接受或带原因拒绝 | 接受后等当前操作返回才终止；"已请求退出"≠"已退出" |
   | `close_rejection` | 交模型（leader） | 拒绝必须附原因；被系统吞掉 leader 就无从得知 | 必须投递给 leader，不得静默 |
   | `task_assignment` | 交模型（成员） | 初始任务与追加任务分派 | 与 `SharedWorkListPort` 的"自主领任务"区分：分派是 leader 指定，认领是成员自取 |
   | `rule_update` | 系统处理 | "始终允许"落规则后的成员侧通知 | 规则产生与持久化在 `permission-approval` 效果处理器，团队只转发 |
   | `mode_set_request` | 系统处理 | F-TC-08 模式切换的成员侧通知 | 实际写入走 `SessionPermissionModeSwitchService::set_session_permission_mode`；批量入口是 `PUT /team/{teamName}/members/modes` |

   审批/退出答复按**请求 ID + 发送者 + 目标 + 有效期**匹配，首个有效答复生效；未知类别按非特权纯文本处理，字段缺失不猜测补全；对应请求已作废的答复丢弃并记录。

7. **`team.inbox.message` 是唯一消息事件**：字段 `team_name` / `recipient_name` / `sender_name` / `message_text` / `timestamp`（全 `String`，`#[serde(deny_unknown_fields)]`）。该事件**没有 `sessionID` 字段**（13 类里多数有、它没有），界面只能按 `team_name` 归属，不能按会话过滤；当前**无发射方**、bootstrap 无 `EventMapping`、SSE 白名单未登记，三点都待补。事件按消息 ID 与档案版本去重，事件缺失时从邮箱重新读取；发布失败只记日志，不阻塞写入。

8. **消息不触发成员启动（除规定的唤醒）**：v2 没有"任意投消息即唤醒成员"的机制。普通汇报在 leader 无运行中工作时才触发唤醒，摘要约 120 字符；发给其他成员的消息、协议类消息、以及 leader 正在执行时的来信都不唤醒，后者留待下一轮且不得丢失。向可恢复的异步代理发送时交给 Subagent 的续接入口校验归属（`Subagent::resume_stopped` → `Queued | Resumed`）。

9. **通信不越团队边界**：单会话至多一支队伍（F-TC-02），路径中的 `<team>` 是硬边界；不存在跨团队通信，`sender` 必须是在册成员或 `"user"`（REST 的 `senderName` 缺省值）。共享工作清单按 team ID 独立存储，清单数字 ID 与运行时 Task ID 只能通过显式关联字段互查。

### 5. 核心时序图——成员空闲汇报与 leader 唤醒

**实现状态**：✅ Team 侧已落地——成员 run settle 后由 `MemberLifecycle` 写档案 `Idle`、写邮箱 `idle_report`、按需唤醒 leader（后台轮次由 `MemberLedger` 记账；leader 的冻结选项由协调器在建队/恢复上下文时登记，因此唤醒是**生产装配里真的会发生的调用**，不是只在单元用例里可达）；Task 侧未落地（`TaskRuntimePort` + `DisabledTaskRuntime`）。`session.idle` 事件 ✅ 已落地。唤醒的断言落在 leader 会话上：`tests/plugin.rs` 的 `settling_a_member_round_wakes_the_idle_leader` 与 `coordination-smoke` 的 `leader_wakes` 都要求一条 `run_agent(leader_session, steer = Some(true))`。

**团队与 leader 会话的来路（裁决 96）**：唤醒以团队名为入参，leader 会话由 `TeamArchive::load(team_name) → leader_session` 给出；档案没记录 leader 会话（旧档案/建队未完成）时跳过唤醒并记一条 WARN。`codeagent.team`/`membership` 指针**只服务成员身份**（成员会话反查团队、投递归属校验、审批绑定），**唤醒路径不读它**——leader 是主会话本身，把唤醒建在指针上等于要求宿主先写一条本不必要的身份事实。因此"宿主必须先写 leader 指针"这条前置条件**不存在**：集成用例与冒烟都只用档案，唤醒仍然可达。

**业务骨架（原样保留）**：成员一轮工作结束 → 转 idle → 把结构化 `idle_report` 写进 leader 邮箱 → leader 新轮排空邮箱时看到它，据此决定"给新指令 / 不发指令 / 请求关闭"。

**v2 实现骨架（逐段可执行）**：成员 run settle → `AgentRuntimeService` 把实例置 `Idle`（实例保留，不自动回收）→ 团队以 CAS 原子写档案 `idle` + 上一轮摘要 → 写邮箱记录（`seq`/`message_id`）→ emit `TeammateIdle` hook → emit `team.member.status.changed(member_status = idle)` → 团队读档案取 `leader_session`（裁决 96）→ 用 `AgentRuntimeService::status(leader_session)` 判 leader 是否 `Idle` → `run_agent(leader_session, steer = Some(true))` 唤醒 leader 新轮 → leader 新轮的 `context/attachments` 瀑布把 `TeammateMailbox` 附件注入上下文。

**成员执行生命周期与任务的关系**：同进程成员把**多个工作轮次维持在同一个成员执行生命周期**中。成员派生时经 `TaskService::register(ctx, TaskRegistration{ kind = local_agent, root_session_id, owner_session_id, parent_session_id, branch_id, description, retention_policy, .. }, quota)` 登记，随后 `mark_running(handle, RunningResources)`；**一轮结束只改档案状态为 `idle`，Task 仍是 `Running`**——Task 执行状态（`Pending → Running → Completed | Failed | Stopped`）与成员状态（`running`/`idle`/`shutdown_requested`）互相独立。成员真正退出时才 `finish(handle, TaskTerminalResult)` 或 `stop(ctx, TaskId, CancelOrigin)`。

```mermaid
sequenceDiagram
    participant RT as AgentRuntimeService
    participant CO as AgentCoordinationService
    participant FS as FileStore（TeamRepository）
    participant TS as TaskService
    participant HM as hook-management
    participant CAS as ContextAttachmentsService

    Note over RT: 成员"一轮工作" = 一次 run_agent + wait_submission（同一成员生命周期内可多轮）
    RT->>RT: Run Finalized → AgentStatus = Idle（实例保留）
    RT-->>CO: 事件 session.idle（成员会话）
    CO->>FS: CAS 写档案：成员状态 idle + 上一轮摘要（临时文件 + 刷盘 + 版本校验 + 原子替换）
    CO->>FS: 写邮箱记录 { seq, message_id, sender, text, summary, color }
    Note over TS: 成员 Task 保持 Running（与成员 idle 独立）
    CO->>HM: emit TeammateIdleHook（一轮结束转 idle）
    CO->>CO: emit team.member.status.changed(member_status = idle)
    CO->>RT: status(leader_session)
    RT-->>CO: AgentSnapshot.agent_state.status
    alt 五条同时成立（VisibilityStatus::Idle）
        CO->>RT: run_agent(leader_session, steer = Some(true), prompt = 一句摘要)
        Note over RT: 插队队列 → 下一轮 TurnStart 以 AttachmentType::Steer 注入 prompt.text
        RT->>CAS: 新一轮 TurnStart 触发 context/attachments
        CAS->>CO: AttachmentsCollectPayload
        CO->>FS: 读邮箱未读 + 推进收件人游标
        FS-->>CO: 未读 idle_report / 汇报
        CO-->>CAS: payload.attachments += TeammateMailbox
        CAS-->>RT: 最终附件列表（渲染之前）
    else ⑤ 不成立（Busy / RequiresAction）
        Note over CO: 不唤醒；来信留到后续处理，leader 本轮或下轮的 TurnStart 瀑布自会排空
    end
```

**唤醒五条过滤条件（F-TC-17，条件不变，判定依据换成 v2 事实）**：

| # | 条件 | v2 判定依据 |
|---|---|---|
| ① | 来信发给负责人 team-lead | 邮箱按收件人独立持久，记录落在 leader 的收件人命名空间；收件人须是档案里在册的 leader（`leader_id`/leader 成员） |
| ② | 类别是普通汇报 | 符合规格的普通汇报（`plain_text`）才触发唤醒；`permission_request`、`shutdown_request`、`plan_approval_response` 等协议消息走协议处理器，不参与唤醒 |
| ③ | 发送者不是用户本人 | 发送者名 ≠ `"user"`；REST `POST /team/{teamName}/messages` 的 `senderName` 缺省即 `"user"` |
| ④ | 消息携带成员会话标识 | 记录带成员 `session_id`（成员会话 id 即 `member_agent_id`）；缺失则无法归属，丢弃并记日志 |
| ⑤ | leader 当前 idle | `AgentRuntimeService::status(leader_session).agent_state.status == VisibilityStatus::Idle`；`session.idle` 事件只作为补充路径的触发源。**`wait_idle()` 只在插件具体类型 `AgentHandle` 上、不在契约里，其它插件拿不到，不能用来阻塞等 leader** |

**关键点描述**：

1. **成员转 idle 是运行时事实**：一轮 = 一次 `run_agent` + `wait_submission`，run 结束即 `AgentStatus::Idle`，实例保留（终态后必须显式 `dispose`）。存活判定不靠共享目录里的文件。
2. **心跳规格保留，但本期不落文件**：成员端**每 15 秒**更新心跳与迭代进度；失联阈值按阶段取生成/查询/工具/空闲/退出 = **60/300/600/60/30 秒**，超阈值后再给 **30 秒缓冲**，收到新响应或有进展即取消处置，明确崩溃立即收场，计时用单调时钟。in-process 阶段由 `MemberSupervisor`/`TeamBackend` 以**内存阶段记录**维护，数据来源是 `AgentRuntimeService::status()`、`agent-runtime/loop-stage`、`session.*` 事件；**不写心跳文件、不加文件锁**。分屏（tmux/iTerm2）后端后置时才引入"每成员一个租约文件、单写者、原子替换、含 seq/TTL/pid"。
3. **空闲汇报结构化**（F-TC-07）：档案状态只暴露 `running`/`idle`/`shutdown_requested`；轮次结束时原子写入空闲状态与待发汇报引用，汇报附完成状态、原因、工作项标识、摘要。邮箱按收件人独立持久，保存**存储序号 `seq`、消息 ID、发送者、时间、正文、摘要、颜色**（已读状态在收件人游标里，不在消息记录里）；协议消息另带**请求关联 ID、类别、失效时间**。读失败与"无新消息"必须分开；读取后把消息交给执行端，**处理成功后才推进收件人游标**，**已读项不重新出现**。
4. **档案写入不再提文件锁**：临时文件与目标文件同目录、刷盘、校验版本后原子替换（`FileStore::write_text` + `FsWriteIntent::ReplaceIfVersion`）；**读失败或档案损坏时保留原件**，不得用默认值覆盖。
5. **`TeammateIdle` hook**：`hook-management-contracts` 已注册 `TeammateIdleHook`（`"TeammateIdle"`），但**当前无生产者**；团队应在一轮结束转 idle 时 emit（启动/终止分别对应 `SubagentStartHook`/`SubagentStopHook`）。该项为 🟡 待接，不得写成"已具备"。
6. **`team.member.status.changed`**：13 类团队事件在档案/邮箱落地后才有发射方；bootstrap 里目前没有对应 `EventMapping`，SSE 白名单只登记了四个成员/团队类事件。团队在成员 settle 与唤醒后各 emit 一次（`member_status` 取 `running`/`idle`/`shutdown_requested`），并以**档案版本或消息 ID** 关联去重。
7. **唤醒动作 = 对 leader 会话 `run_agent`**：leader 已 `Idle`，理论上无活动 Run，插队与排队等价；仍显式给 `steer = Some(true)`，语义固定、不依赖缺省。`AgentOptions` 必须与 leader 首轮**逐字段相等**（含 `extras`、`source`、`agent_type`），否则 `AgentError::AgentOptionsConflict`。摘要约 **120 字符**，执行中的来信留到后续处理。
8. **唤醒 prompt 只放一句摘要，消息体走附件**：插队输入只注入 `prompt.text`（`AttachmentType::Steer`），消息体由同轮 `context/attachments` 的 `TeammateMailbox` 附件承载——避免同一内容注入两份、也避免撑爆 prompt 预算。
9. **消息注入靠附件，且必须能序列化**：`TeammateMailbox` 附件要真正写进会话，必须 `ContextAttachmentsService::register_attachment_serialize_service(AttachmentType::TeammateMailbox, ...)`；未注册写会话报 `SessionWriteError::SerializationFailed`（见 §6）。
10. **成员空闲处理顺序（按合并设计 §2.3.3-4）**：用户插话 → 整体终止 → 成员终止 → 退出请求 → 计划审批结论 → 未读来信（leader 优先，同优先级按顺序）→ 自主领任务 → 等待。**投递由团队侧选择下一条消息；Runtime 队列是严格 FIFO、没有优先级**——"leader 优先"是团队在写邮箱/排队时的选择，不是给 `run_agent` 传入的优先级参数。
11. **不打断、不丢消息**：⑤ 不成立即跳过唤醒，来信留在邮箱；leader 运行中本轮已排空、下一轮还会排空，因此"不唤醒"不等于"丢汇报"（F-TC-17）。leader 据汇报决定给新指令/不发指令/关闭。

### 5.2 核心机制——leader 行为控制

**实现状态**：上游 ✅ 已落地（`ContextAttachmentsService`、`ToolRuntimeService`、`AgentRuntimeService`、`SessionMetaService`、`FileStore`），团队侧静态段注册 ✅ 已落地（附件服务在位时注册名册静态段与序列化器；失败只降级、不阻塞装配）。Task 服务 🟡 契约已合入设计、代码待落地。

> **核心问题**：leader 是主代理（主会话），其主 loop 在 agent-runtime 插件内。team 是独立的 Collaboration 插件，**不直接控制 leader 主 loop**，也不能改 agent-loop 的代码。team 只能通过三个间接机制让 leader 每轮自主排空邮箱、感知成员状态、被及时唤醒：**附件注入**、**工具注册**、**唤醒走服务调用**。

#### 主 loop 里需要做的 team 相关行为总览

| 行为 | 目标扩展点（v2） | 定义方 | team 侧动作 | 机制 |
|---|---|---|---|---|
| teammate mailbox 附件注入 | `context/attachments` 瀑布（`CollectType::TurnStart`） | `ContextAttachmentsService` | 注册一个 Mapper，向 `payload.attachments` **累加** | 每轮组装时排空 leader 邮箱、按收件人游标读增量、处理成功后推进游标、格式化为 `AttachmentType::TeammateMailbox` |
| team context 附件注入 | `ContextAttachmentsService::register_static_section` | `ContextAttachmentsService` | 注册静态段提供者 | 按当前 `AttachmentContext` 求值，注入团队名/名册/识别色/任务列表路径，**不落转录**、受 token 预算约束 |
| teammate heartbeat status 附件注入 | `context/attachments` 瀑布（累加） | `ContextAttachmentsService` | 同一个 Mapper 内累加 | 由 `status()` 与 `agent-runtime/loop-stage` 推导阶段与存活（`running`/`idle`/`terminating`），**不读心跳目录** |
| mailbox 消息格式化 | 瀑布 Mapper 内部 | `ContextAttachmentsService` | Mapper 内部闭环 | 把未读汇报格式化为附件文本（含发送者、颜色、摘要） |
| 排空时处理关闭批准 | 瀑布 Mapper 内部 | `ContextAttachmentsService` | Mapper 内部闭环 | 排空时识别退出请求/关闭批准，转入关闭流程（等当前 Run settle 后 `abort`/`dispose` + `stop(ctx, TaskId, CancelOrigin)`） |
| 附件写入会话的序列化 | `register_attachment_serialize_service` | `ContextAttachmentsService` | 注册 3 个序列化服务 | `TeamContext`/`TeammateMailbox`/`TeammateHeartbeatStatus` 各一个；漏注册即 `SerializationFailed` |
| 权限 UI 桥接 | `tool.execute.ask` waterfall + `PermissionApprovalService` | permission / permission-approval | **不注册任何东西** | 成员 ask 由审批代理生成 `PermissionApproval`，leader 侧经 `permission.asked` SSE + `POST /api/v{1,2}/permission/{requestID}/reply` 答复 |
| 重入唤醒 | `AgentRuntimeService::status` + `run_agent` | agent-runtime | 服务调用（**不订阅 `team.inbox.message`**） | 五条件成立 → `run_agent(leader_session, steer = Some(true))`；补充路径订阅 agent-runtime 的 `session.idle` |

> **重构原则**：前 6 项统一收敛到 `ContextAttachmentsService` 的两个注入面（静态段 + `context/attachments` 瀑布）加一次序列化注册，**一个 Mapper + 一个静态段**覆盖全部注入行为；第 7 项团队不参与（不自建判定链）；第 8 项是纯服务调用。agent_runtime 与 Collaboration 之间**无生产依赖**。

**三个机制与旧方案的差异（务必按 v2 读）**：

| 旧写法 | v2 事实 | 影响 |
|---|---|---|
| 旧写法：组装瀑布由上下文组装插件触发、插件框架分发、监听器"调 next" | `ContextAttachmentsService` 的 `context/attachments` 是**累加式 waterfall**：订阅方拿 `AttachmentsCollectPayload`，把附件追加到 `payload.attachments` 后返回，末端返回最终列表 | 没有"调 next"、没有中间人框架分发；注入即"往 payload 里 append" |
| 4 类附件（含 `shutdown_batch`） | `AttachmentType` 只有 `TeamContext`、`TeammateMailbox`、`TeammateHeartbeatStatus` 三个团队相关枚举，**没有 shutdown_batch** | 批量关闭通知不单独建类型；确实需要时**属契约变更**（`context-management-contracts` + CodeAgentContracts），标注**待办** |
| 身份判定靠"优先级链" | 身份 = `SessionMetaService` 的 `(codeagent.team, membership)` 指针 + `AgentOptions.extras`（冻结快照） | `AttachmentContext` **只给 `session_id`**，必须自行反查身份 |
| 旧写法：team 注册 4 个工具，含 `Agent` 工具（内部参数路由） | 团队只注册 `TeamCreate`、`TeamDelete`、`SendMessage` 三个；派生成员复用 **subagent 子模块注册的 `Agent` 工具**（`ToolDefinition(name="Agent")`） | 团队不注册 `Agent` 工具；带 `team_name`/`name` 团队参数时，由该工具定义内嵌的 executor 内部分流 |
| 订阅 `team.inbox.message` 唤醒 | 事件是进程内广播，团队自己 emit 自己消费是自环 | 唤醒改服务调用，见机制三 |
| 旧写法：任务由后台任务服务直接 `start(spec)` 起，团队自己 reserve/release 槽位 | `TaskService`（`codeagent.execution.task`）：`register(ctx, TaskRegistration, QuotaReservation?)` + `mark_running(handle, RunningResources)`，成员 `TaskRecord.kind = local_agent` | 团队不自建槽位计数，改用 `QuotaReservation`（会话派发配额默认 10、嵌套深度默认 5，按根会话原子预留） |

#### 机制一：附件注入（`context/attachments` 累加瀑布 + 静态段）

两个注入面分工明确：**静态段**每次请求按当前 `AttachmentContext` 求值、不落转录、有 token 预算，适合"团队上下文"这类稳定信息；**`context/attachments` 瀑布**适合有副作用的排空（读邮箱、处理成功后推进游标）。

| `AttachmentType` | 注入面 | team 侧处理器 | 触发时机 | 注入内容 | 是否进转录 |
|---|---|---|---|---|---|
| `TeammateMailbox` | `context/attachments` waterfall（累加） | Mapper：排空 leader 邮箱 | 每轮 `CollectType::TurnStart` | 未读汇报格式化文本 | 是（需注册序列化服务） |
| `TeamContext` | `register_static_section("team_context", ...)` | 静态段提供者 | 每次请求求值 | 团队名、名册、识别色、任务列表路径 | 否（静态段不落转录） |
| `TeammateHeartbeatStatus` | `context/attachments` waterfall（累加） | 同一个 Mapper | 每轮 `CollectType::TurnStart` | 成员阶段与存活汇总 | 是（需注册序列化服务） |

**注册与撤销**：

| 动作 | API | 说明 |
|---|---|---|
| 注册静态段 | `ContextAttachmentsService::register_static_section(name, Arc<StaticAttachmentProvider>)` | 返回句柄；`context.defer(...)` 中 `unregister_static_section(handle)` |
| 订阅瀑布 | 订阅 `context/attachments`（`Event::NAME = "context/attachments"`），以 Mapper 接收 `AttachmentsCollectPayload` 并返回 | 累加语义：只做 `payload.attachments.push(..)`，不改写别人的附件 |
| 注册序列化 | `register_attachment_serialize_service(AttachmentType, Box<dyn AttachmentSerializeService>)` | **必须**为 3 个类型各注册一个，否则写会话报 `SessionWriteError::SerializationFailed` |

> **序列化是硬前提**：静态段不落转录，可以只求值；但 `TeammateMailbox`/`TeammateHeartbeatStatus` 作为附件进入会话转录，必须能被序列化。缺 `register_attachment_serialize_service` 时，附件"生成了但写不进会话"，表现为本轮上下文里没有消息、日志出现 `SerializationFailed`——这是最容易漏的一条。

> **角色判定（本节最容易被写错的地方）**：`AttachmentContext` 只提供 `session_id`、`collect_type`、`messages`、`context_window`、`model`，**拿不到 `agent_id`**。**leader 与 teammate 的来路不同（裁决 96）**：leader 是主会话本身，判定依据是团队档案（该会话是否等于某支团队的 `leader_session`），**不读** `membership` 指针；teammate 才用 `SessionMetaService::get_session_meta(session, "codeagent.team", "membership")` 得到 `{ team_id, team_name, member_id, member_name, color, role }`，与档案比对；`AgentOptions.extras`（`codeagent.team.name`/`codeagent.team.member`/`codeagent.team.color`/`codeagent.team.role`）作为 teammate 的交叉校验，两者不一致按"身份不明"处理（不注入私信类附件）。`get_session_meta` 读取不受会话状态限制，写入要求会话 Active。

> **继承型 fork 跳过**：继承型 fork 子代理共享 leader 的团队上下文，会误读 leader 的私信，故对"有团队 `extras` 但无 `membership` 指针"的会话跳过 `TeammateMailbox`/`TeammateHeartbeatStatus`，只保留 `TeamContext`。注意 `fork_session` 当前是桩（返回 `ForkError::Persistence`）且未挂载，该分支本期不可达，保留为防御。

#### 机制二：工具注册（`ToolRuntimeService` 只注册三个工具）

| 工具 | 模型面用途 | `AgentTeam` 方法 | 执行路径 |
|---|---|---|---|
| `TeamCreate` | leader 组建团队 | `create_team` | 工具 executor → 定位/规整名称 → 原子提交 `TeamManifest`（`team_id`、`revision`、`leader_id`）→ emit 团队事件 |
| `TeamDelete` | leader 解散团队 | `disband_team` | 向活跃非 leader 成员发退出请求，最多等 10 秒、每 500ms 检查，仍有活跃成员则返回名单 → 删档案 → emit `team.deleted` |
| `SendMessage` | leader/成员互发消息、文本广播 | `send_message` | 校验在册收件人 → 按序写邮箱 → 判 leader 是否 `Idle` → 必要时 `run_agent` 唤醒 |
| 派生成员 | leader 派生 teammate | `create_member` | **不由团队注册工具**：复用 subagent 子模块注册的 `Agent` 工具（`ToolDefinition(name="Agent")`，执行体在定义内），带 `team_name`/`name` 团队参数时由同一执行绑定内部分流 → `AgentTeam::create_member` → 分配 `member_id`/颜色 → 启动同进程成员 → `run_agent` |
| 请求退出（REST） | `POST /team/{teamName}/members/{memberName}/shutdown` | `shutdown_member` | 写退出请求消息，成员接受后等当前操作返回才终止，可带原因拒绝 |
| 强制终止（REST） | `DELETE /team/{teamName}/members/{memberName}` | `terminate_member` | 校验成员/团队/运行状态 → 确认执行体停止 → 移除名册、上下文、工作项绑定与界面投影 |

**注册与撤销细节**：

- 三个工具的 `ToolDefinition` 都走 `ToolCatalog`：`name`、`description`、`input_schema`、`required_capabilities`、`executor: ToolExecutor`、`output_descriptor`；执行体就是 `executor` 本身，**没有** `register_execution`/`ToolExecutionBinding` 这一步，也不要在同一个定义上注册多个执行体。
- `dispose` 顺序：`unregister(&ToolRegistration)` → 在 `context.defer(...)` 中 `drain_registration` 排空在途调用 → 再注销静态段与序列化服务。先排空再解锁，避免"注销了还有调用在飞"。
- **团队不自建权限判定**：工具定义本身不承载权限判定字段（`ToolDefinition` 上没有权限回调）。权限由 `tool.execute.before` waterfall（`Allow`/`Deny`/`Ask`）、`tool.execute.guard`、`tool.execute.ask` 与 `permission` 插件负责；成员身份经 `TrustedCaller`（`agent_id()`/`session_id()`）携带，白/黑名单来自 `AgentOptions.tool_policy`。团队层只做业务校验（在册收件人、单会话一队、结构化消息禁止广播、名称规整）。
- `ToolExecutionMode` 缺省 `Exclusive`；`TeamCreate` **显式**声明 `Some(|| Ok(ToolExecutionMode::Exclusive))`（建队要写"一个会话至多一支团队"这条会话级唯一约束），其余三个工具保持缺省即可——都操作同一份团队档案与邮箱，不要改成 `Parallel`。
- 派生成员时 `AgentOptions` 固定为：`agent_id = member_agent_id`、`parent_agent_id = leader_agent_id`、`agent_name = member_name`、`agent_type = "teammate"`、`extras` 四项团队键、`source = "team"`。`extras` 参与实例复用比较，因此**改成员名/颜色/角色必须 `dispose` 后重建**，不能原地改。
- 成员登记任务用 `TaskService::register(ctx, TaskRegistration{ kind = local_agent, .. }, quota)` + `mark_running(handle, RunningResources)`；停止用 `stop(ctx, TaskId, CancelOrigin)`，终态用 `finish(handle, TaskTerminalResult)`，进度用 `progress(handle, TaskProgress)`，输出用 `read_output(ctx, TaskId, OutputReadOptions)`（对外经适配器投影为 `output_file`，内部是 `OutputRef`）。

#### 机制三：唤醒走服务调用（不订阅自己 emit 的事件）

> **必须如实写出的约束**：Cordis 事件是**进程内广播**（`PluginRunContext::emit::<E>()`），没有跨进程投递能力。`team.inbox.message` 由团队自己 emit，团队又是唯一关心它的接收方——**订阅自己发出的事件来做"外部唤醒"是自环**：既不能保证唤醒发生在消息落盘之后，也无法解决"leader 已经是 `Idle`、没人再 emit 事件"的启动问题。因此唤醒**走服务调用，不订阅本插件自己 emit 的事件**。

两条合法路径：

| 路径 | 触发 | 动作 | 定位 |
|---|---|---|---|
| 主路径：写消息时直接判定 | `SendMessage` 工具执行、成员 run settle 写邮箱之后，**同一调用栈内** | `status(leader_session)`：`VisibilityStatus::Idle` → `run_agent(leader_session, steer = Some(true))` | 无窗口期（消息已落盘才判定），是唯一必须实现的路径 |
| 补充路径：订阅 `session.idle` | agent-runtime emit 的 `session.idle`（**不是团队自己的事件**） | leader 转 `Idle` 后检查邮箱是否有未读；有则 `run_agent` | 覆盖"leader 从 Busy 转 Idle"的补唤醒，避免消息滞留到 leader 下一次被用户驱动 |

- `team.inbox.message` 仍然要 emit（供 SSE 展示、供 UI 刷新），但它是**单向通知**，不参与唤醒判定；当前该事件还没有发射方与 `EventMapping`，不能把它当作唤醒的既有依赖。
- 唤醒判定用 `AgentRuntimeService::status(&SessionId)` 的 `agent_state.status`（`VisibilityStatus`）加 `loop_status`；不要用 `wait_idle()`（不在契约里），也不要自己造"等下一次输入"的接口。
- 唤醒后 leader 新轮的附件收集阶段排空邮箱，未读消息以 `TeammateMailbox` 附件进上下文；leader 运行中不唤醒（本轮已排空，下一轮还会排空）。
- 成员侧同理：**成员空闲处理顺序由团队侧选择**（用户插话 → 整体终止 → 成员终止 → 退出请求 → 计划审批结论 → 未读来信 → 自主领任务 → 等待），Runtime 队列严格 FIFO、无优先级。

#### leader 行为控制时序图

```mermaid
sequenceDiagram
    participant RT as AgentRuntimeService
    participant CAS as ContextAttachmentsService
    participant TRT as ToolRuntimeService
    participant CO as AgentCoordinationService
    participant SMS as SessionMetaService
    participant FS as FileStore（TeamRepository）

    Note over RT,CAS: 一、leader 每轮 TurnStart（组装阶段内、渲染之前）
    RT->>CAS: context/attachments（CollectType::TurnStart）
    CAS->>CAS: 静态段求值（TeamContext）
    CAS->>CO: AttachmentsCollectPayload
    CO->>SMS: get_session_meta(leader, "codeagent.team", "membership")
    SMS-->>CO: membership 指针（role = lead）
    CO->>FS: 读邮箱未读 + 推进收件人游标
    FS-->>CO: 未读 idle_report / 汇报
    CO-->>CAS: payload.attachments += TeammateMailbox / TeammateHeartbeatStatus
    CAS-->>RT: 最终附件列表
    Note over RT: 渲染（附件 → 消息）→ 模型推理；leader 决定回复 / 发指令 / 关闭

    Note over TRT,CO: 二、leader 的工具调用（模型面三个工具）
    RT->>TRT: invoke(TeamCreate / TeamDelete / SendMessage)
    TRT->>CO: 执行体分发
    CO->>FS: 原子提交档案 / 按序写邮箱（版本校验 + 原子替换）
    CO->>RT: status(leader_session)
    RT-->>CO: AgentSnapshot.agent_state.status
    alt VisibilityStatus::Idle
        CO->>RT: run_agent(leader_session, steer = Some(true))
    else Busy / RequiresAction
        Note over CO: 不唤醒，来信留到下一轮 TurnStart 排空
    end
```

**关键点描述**：

1. **team 不直接控制 leader 主 loop**：只做三件事——往 `context/attachments` 累加附件、向 `ToolRuntimeService` 注册三个工具、用 `run_agent` 触发 leader 新轮。agent_runtime 侧不需要任何团队分支。
2. **累加瀑布是关键语义**：`AttachmentsCollectPayload` 由每个订阅方依次累加，团队 Mapper 只 `push` 自己的附件并原样返回，不排序、不替换、不消费别人的附件；末端返回的列表就是最终列表。
3. **组装阶段内、渲染之前**：团队注入发生在 `CollectType::TurnStart` 的附件收集阶段，组装完成后才把附件渲染成消息、再发起模型推理。即 **附件收集（含团队注入）→ 渲染 → 模型推理**，不是"推理前再插一段"。
4. **工具注册让 leader 经管线调团队服务**：`TeamCreate`/`TeamDelete`/`SendMessage` 由 `ToolCatalog` 注册（执行体在定义内），分别调到 `AgentTeam` 的 `create_team`/`disband_team`/`send_message`，权限与审批全部复用 `tool.execute.before`/`ask` 管线，团队不建第二套判定链。
5. **唤醒是服务调用**：`status()` 判 `Idle` → `run_agent(steer = Some(true))`；订阅自己 emit 的 `team.inbox.message` 不成立（进程内广播 + 自环），补充路径只用 agent-runtime 的 `session.idle`。
6. **权限答复不经团队工具**：成员 ask 由 `permission-approval` 转成 `PermissionApproval`，leader 侧经 `permission.asked` SSE 与 reply 接口答复，无应答按拒绝。团队只负责把成员身份（`TrustedCaller.agent_id`）带到 ask 上——`ToolExecuteAskAgent` 已有 `id`/`name`/`color` 字段，但发起侧当前写死 `agent: None`，**需补，标注待落地**。
7. **继承型 fork 跳过 mailbox/heartbeat**：fork 子代理共享 leader 团队上下文，会误读私信。

#### 5.2.2 附件注入与工具注册时序图（loop 不依赖 team）

> 本图体现 leader 主 loop 每轮经 `ContextAttachmentsService` 的注入面调用 team 注册的处理器，**agent_runtime 不依赖 Collaboration**。定义方（`ContextAttachmentsService`/`ToolRuntimeService`）发起，注册方（team）被调用，两者只共享契约。
>
> **瀑布语义**：`context/attachments` 不是"先装配完再插入"，而是"装配过程本身就是一个可累加的收集过程"。`ContextAttachmentsService` 组出 `AttachmentsCollectPayload`（含 `session_id`、`collect_type`、`messages`、`attachments`），逐个交给订阅方；team 的 Mapper 收到同一 payload，把附件 `push` 进 `payload.attachments` 后返回；**所有 Mapper 跑完，payload 里的列表就是最终附件列表**——不需要"执行完调插入接口"。
>
> **触发时机澄清**：团队注入的时机是**组装阶段内部**（附件收集过程中），不是"组装之前"也不是"渲染之后"。`AgentRuntimeService` 在每轮 `LoopStage::TurnStart` 触发 `context/attachments`（`CollectType::TurnStart`），附件收集完成后才渲染上下文段、再发起模型推理。即：**组装阶段（含附件收集）→ 渲染阶段 → 模型推理**。

```mermaid
sequenceDiagram
    participant RT as AgentRuntimeService
    participant CAS as ContextAttachmentsService
    participant CO as AgentCoordinationService
    participant SMS as SessionMetaService
    participant FS as FileStore（TeamRepository）
    participant TRT as ToolRuntimeService

    Note over RT,CAS: 一、组装阶段内、渲染之前
    RT->>CAS: context/attachments（CollectType::TurnStart）
    CAS->>CAS: 静态段求值（TeamContext，按 AttachmentContext）
    CAS->>CO: AttachmentsCollectPayload
    CO->>SMS: 反查 session-meta 团队身份
    SMS-->>CO: { team_id, team_name, member_id, member_name, color, role }
    alt role = lead
        CO->>FS: 排空 leader 邮箱（读未读 + 推进游标）
        FS-->>CO: 未读消息
        CO-->>CAS: payload.attachments += TeammateMailbox / TeammateHeartbeatStatus
    else role = teammate
        CO-->>CAS: payload 原样返回（团队上下文已由静态段提供）
    else 无团队指针
        CO-->>CAS: payload 原样返回
    end
    CAS-->>RT: 最终附件列表（末端返回）
    Note over RT: 渲染（附件 → 消息）→ 模型推理

    Note over TRT,CO: 二、工具执行（模型调用）
    RT->>TRT: invoke(ToolCall)
    TRT->>CO: 执行体分发（TeamCreate / TeamDelete / SendMessage）
    CO-->>TRT: ToolBodyOutput
    TRT-->>RT: 工具结果

    Note over CO,RT: 三、唤醒（服务调用，非事件订阅）
    CO->>RT: status(leader_session)
    RT-->>CO: AgentState { status, loop_status, agent_status }
    alt VisibilityStatus::Idle
        CO->>RT: run_agent(leader_session, steer = Some(true))
        Note over RT: 下一轮回到步骤一
    else Busy / RequiresAction
        Note over CO: 跳过，不丢消息
    end
```

**依赖方向说明**：

```text
agent-runtime（leader 主 loop）          agent-collaboration（team）
    │  ──依赖──▶ tool-runtime             │  ──依赖──▶ ToolRuntimeService（注册 3 个工具）
    │  ──依赖──▶ context-attachments      │  ──依赖──▶ AgentRuntimeService（status / run_agent / abort / dispose）
    │  ──依赖──▶ session / session-meta   │  ──依赖──▶ TaskService（register / mark_running / stop / finish / read_output）
    │                                     │  ──依赖──▶ SessionService（create/open/close/append_message）
    │                                     │  ──依赖──▶ SessionMetaService（membership 指针）
    │                                     │  ──依赖──▶ ContextAttachmentsService（静态段 + 瀑布 + 序列化注册）
    │                                     │  ──依赖──▶ permission(+approval)（会话模式 / ask 回流）
    │                                     │  ──依赖──▶ FeatureFlagSdk（团队总开关）
    │                                     │  ──依赖──▶ FileStore（TeamManifest / 邮箱）
    │   ✗ 不依赖 agent-collaboration      │
    ▼                                     ▼
  服务槽契约（agent-contracts）
```

> **关键**：agent_runtime 不依赖 agent-collaboration 的任何函数；team 单向依赖上游服务槽，只经契约调用。反向的唯一通道是**契约里的扩展点**（`context/attachments` 订阅、静态段注册、`ToolCatalog` 注册），上游按契约回调 team 的处理器——定义方与注册方互不感知。

#### 5.2.3 附件注入的角色区分（leader vs teammate vs fork）

> **问题**：`context/attachments` 对所有订阅者触发、静态段对所有会话求值，框架层**不做角色过滤**；但 leader 需要排空邮箱 + 感知成员状态，teammate 只需要团队上下文。**不是"teammate 不触发"，而是同一处理器内部按角色决定注不注、注什么**。

**角色判定依据（v2）**：`AttachmentContext` 只给 `session_id`，身份必须反查。**leader 与 teammate 走两条不同的来路**（裁决 96）：leader 是主会话本身，判定依据是**团队档案**（该会话是否等于某支团队的 `leader_session`；`TeamManifest.leader_id` 是其代理标识），**不需要** `membership` 指针；teammate 才用 `SessionMetaService::get_session_meta(session_id, "codeagent.team", "membership")` 得到 `{ team_id, team_name, member_id, member_name, color, role }`，与档案比对、`AgentOptions.extras` 作交叉校验。**不能**靠"进程内上下文 > 会话级 > 启动参数 > 环境变量"这类优先级链（不存在）。

| 角色 | 判定依据 | 注入面 | 注入内容 |
|---|---|---|---|
| leader | 该会话等于某支团队的 `TeamManifest.leader_session`（档案是唯一来路，**不读** `membership` 指针） | 瀑布 Mapper + 静态段 | `TeammateMailbox`（排空邮箱）+ `TeammateHeartbeatStatus` + `TeamContext` |
| teammate | `membership.role == "member"`（`TeamRole::Member`），或 `extras["codeagent.team.role"] == "member"` | 静态段（不排空邮箱） | `TeamContext`：团队名、识别色、任务列表路径 |
| 继承型 fork | 有团队 `extras` 但**无** `membership` 指针 | 静态段 | 仅 `TeamContext`；跳过 `TeammateMailbox`/`TeammateHeartbeatStatus`（会误读 leader 私信）。`fork_session` 当前为桩，该分支仅防御 |
| 无团队身份 | 档案里没有它的团队、`extras` 也没有 | — | payload 原样返回，不注入、不报错 |

```mermaid
sequenceDiagram
    participant RT as AgentRuntimeService
    participant CAS as ContextAttachmentsService
    participant CO as AgentCoordinationService
    participant SMS as SessionMetaService
    participant FS as FileStore（TeamRepository）

    RT->>CAS: context/attachments（TurnStart）
    CAS->>CO: AttachmentsCollectPayload（只含 session_id 等）
    CO->>SMS: get_session_meta(session_id, "codeagent.team", "membership")
    SMS-->>CO: membership 指针 或 空
    alt 有指针且 role = lead
        CO->>FS: 排空邮箱 + 推导成员阶段
        CO-->>CAS: attachments += TeammateMailbox, TeammateHeartbeatStatus
    else 有指针且 role = teammate
        CO-->>CAS: payload 原样返回（TeamContext 由静态段提供）
    else 无指针但有团队 extras（继承型 fork）
        Note over CO: 跳过 mailbox/heartbeat（避免误读 leader 私信；本期为防御分支）
        CO-->>CAS: payload 原样返回
    else 无任何团队身份
        CO-->>CAS: payload 原样返回
    end
    CAS-->>RT: 最终附件列表（按角色注入）
```

**关键点**：

1. **注入面本身不区分角色**：`context/attachments` 对全部订阅者触发，静态段对每个请求求值；角色判定完全在 team 的处理器内部完成。
2. **leader 与 teammate 注入不同内容**：leader 排空邮箱 + 看成员状态；teammate 只拿团队上下文。两者都"触发了注入面"，只是内容不同。
3. **角色判定必须反查**：`AttachmentContext` 没有 `agent_id`；`session-meta` 指针是跨进程可读的唯一事实源，`extras` 只作交叉校验。
4. **`TeamContext` 走静态段**：不落转录、有 token 预算、每次请求求值，正合适；`TeammateMailbox`/`TeammateHeartbeatStatus` 需要进转录，必须注册序列化服务。
5. **没有 `shutdown_batch`**：批量关闭通知不单独建附件类型；关闭批准在 Mapper 内部处理完即以 `TeammateMailbox` 文本承载。若产品坚持要独立类型，走契约变更（**待办**）。
6. **心跳不读目录**：`TeammateHeartbeatStatus` 的内容由阶段记录（每 15 秒更新）与 `AgentRuntimeService::status()`/`agent-runtime/loop-stage` 推导，不扫描 `heartbeats` 目录、不落文件，避免与运行时事实打架。
7. **fork 与未知身份一律保守**：注不准就不注，宁可少注也不要让子会话看到 leader 私信。

### 6. 异常场景设计

**实现状态**：✅ Team 侧错误映射已落地（`AgentCoordinationError`，32 个变体 + 稳定 `code()`）；`TaskService` 未落地（🟡），相关分支按 `TaskRuntimePort::is_available` 降级。下表是实际处理规则。

#### 6.1 错误类型与上游映射

团队对外只暴露一个错误枚举 `AgentCoordinationError`（`#[non_exhaustive]`，32 个变体 + 稳定 `code()`），上游错误一律映射进来，不向上层泄漏上游类型。`Display` 文案可改、`code()` 不可改：

| 团队变体 | `code()` | `Display` 文案 | 典型上游来源 |
|---|---|---|---|
| `MissingField { field }` | `missing_field` | `the required field {field} is missing` | 工具/端口入参校验（团队名、成员名、`reason` 等） |
| `AgentTypeNotFound { agent_type }` | `agent_type_not_found` | `agent type {agent_type} was not found` | 子代理定义目录（`SubagentCatalogService`） |
| `AgentModeNotSubagent { agent_type }` | `agent_mode_not_subagent` | `agent type {agent_type} is not usable as a subagent` | 定义 `mode = primary` 被拒 |
| `CatalogueUnavailable { detail }` | `catalogue_unavailable` | `subagent catalogue is unavailable: {detail}` | 定义目录不可用 |
| `NestedDepthExceeded { depth, limit }` | `nested_depth_exceeded` | `nested agent depth {depth} exceeds the limit {limit}` | 派发门控（`DispatchGate`） |
| `ConcurrencyExceeded { running, limit }` | `concurrency_exceeded` | `{running} running subagents exceed the limit {limit}` | 派发门控 |
| `NestedAsyncSubagentNotAllowed` | `nested_async_subagent_not_allowed` | `nested agents may only dispatch synchronously` | 嵌套层请求后台/继承型 |
| `BackgroundUnavailable` | `background_unavailable` | `background execution is unavailable in this host` | `TaskRuntimePort` 不可用 / fork 桩 |
| `InheritForkNotInteractive` | `inherit_fork_not_interactive` | `inherited subagents require an interactive session` | `Status.interactive == false` |
| `SessionNotFound { session_id }` | `session_not_found` | `session {session_id} was not found` | `SessionService` |
| `AgentNotFound { agent_id }` | `agent_not_found` | `agent {agent_id} was not found` | 台账/运行时 |
| `SessionRecordMissing { agent_id }` | `session_record_missing` | `the dispatch record of {agent_id} is gone` | 进程重启后派发台账缺失 |
| `NotOwner { agent_id }` | `not_owner` | `agent {agent_id} does not belong to this caller` | 终止/续命的归属校验 |
| `TeamNotFound { team_name }` | `team_not_found` | `team {team_name} was not found` | `TeamArchive` |
| `TeamExists { team_name }` | `team_exists` | `team {team_name} already exists` | 一个会话至多一支团队 |
| `MembersStillActive { team_name, active_members }` | `members_still_active` | `team {team_name} still has active members: {active_members:?}` | 解散时仍有未收场成员（10s 等待后） |
| `MemberNotFound { team_name, member_name }` | `member_not_found` | `member {member_name} of team {team_name} was not found` | 名册查询/关闭/终止 |
| `MemberExists { member_name }` | `member_exists` | `member {member_name} already exists` | 派生重名 |
| `FeatureDisabled` | `feature_disabled` | `the team feature is disabled` | `team.enabled = false` |
| `Archive { detail }` | `archive` | `the team archive failed: {detail}` | `FileSystemService`（权限/磁盘/版本冲突） |
| `ArchiveCorrupt { team_name }` | `archive_corrupt` | `the archive of team {team_name} is corrupt` | 档案解析失败（**保留原件**，不覆盖） |
| `MailboxWriteFailed { detail }` | `mailbox_write_failed` | `the mailbox write failed: {detail}` | `StorageService`/`FileSystemService` 写未确认 |
| `MailboxRead { detail }` | `mailbox_read` | `the mailbox read failed: {detail}` | 分片全读不出来 |
| `InvalidMode { mode }` | `invalid_mode` | `the mode {mode} is not supported` | 权限模式六档校验 |
| `UnsupportedRuntime { location }` | `unsupported_runtime` | `runtime location {location} is not supported` | 显式请求 tmux/iTerm2 |
| `Meta { detail }` | `meta` | `the session metadata operation failed: {detail}` | `SessionMetaService`（`MetaError::NotActive` 等） |
| `Runtime { detail }` | `runtime` | `the agent runtime call failed: {detail}` | `AgentRuntimeService`（`InstanceLimit`/`QueueFull`/`AgentOptionsConflict`/`ReportExpired`/`WorkerFaulted`…） |
| `Task { detail }` | `task` | `the task operation failed: {detail}` | `TaskRuntimePort`（端口语义：`Unavailable`/`NotFound`/`Conflict`/`QuotaExhausted`/`InvalidInput`） |
| `UnsupportedModelAlias { alias }` | `unsupported_model_alias` | `model alias {alias} is not supported yet` | 模型角色别名（裁决 N9） |
| `ApprovalUnavailable` | `approval_unavailable` | `the approval service is unavailable` | `ApprovalReplyPort` 缺席 |
| `Cancelled` | `cancelled` | `the operation was cancelled` | 代次退出/调用方中止 |
| `Internal { detail }` | `internal` | `the coordination layer failed: {detail}` | 兜底（含归属失败、名册并发写未确认、审批侧 `NotFound`/`Conflict`/`InvalidInput` 收敛） |

> **对外表现**：`code()` 供工具错误载荷（`ToolBodyOutput::Denied { code }`）与上层判断；REST 轮次（未落地）按 `plugin-http` 的 `ApiError` 信封映射（400 入参、404 不存在、409 冲突/仍活跃、429 配额、500 内部、501 不支持的运行形态）。`detail` 可能含本机路径，只进结构化错误与日志，不得进入工具载荷、SSE 正文或日志属性。

#### 6.2 异常清单与处理机制

| 异常类别 | 异常描述 | 处理机制 |
|---|---|---|
| 系统错误 | 团队档案读写失败（权限不足/磁盘满） | 返回 `AgentCoordinationError::Archive`；写用临时文件 + 刷盘 + 版本校验 + 原子替换（`FileStore::write_text`，`ReplaceIfVersion`），不出现半写；**读失败或档案损坏时保留原件**，不得用默认值覆盖 |
| 系统错误 | 同一收件人邮箱并发写 | 每个收件人独立持久邮箱、按序追加，`seq` 单调；版本冲突重试一次后返回 `AgentCoordinationError::MailboxWriteFailed`（F-TC-06 "未确认送达"）；不引入文件锁，也不允许两个写者改写同一收件人邮箱 |
| 系统错误 | worker 内 panic（unwrap None / 数组越界） | 边界收敛为 `AgentError::WorkerFaulted` / `AgentError::InstanceFaulted`，映射 `AgentCoordinationError::Runtime`（`detail` 保留上游说明），不传染调用方；不使用 panic 捕获做兜底 |
| 系统错误 | 团队 13 类事件发布失败 | 只记日志、不阻塞主流程（fire-and-forget）；事件缺失时从档案或邮箱重新读取，以档案版本/消息 ID 去重恢复（F-TC-21） |
| 系统错误 | 成员 run 结束后未 `dispose` 导致实例泄漏 | 团队在成员退出（正常、终止、失败）后显式 `dispose(member_session)`；`RuntimeConfig.max_instances = 128`，超限新建报 `AgentError::InstanceLimit` |
| 系统错误 | 实例容量不足（`InstanceLimit`） | 派生/唤醒返回 `AgentCoordinationError::Runtime`（上游 `AgentError::InstanceLimit`）；派生失败时成员不登记进名册，避免"名册有、实例无"；提示先终止空闲成员 |
| 系统错误 | 排队输入已满（`QueueFull`） | `max_pending_inputs = 64`；唤醒时 `QueueFull` 降级为"本轮不唤醒"（消息仍在邮箱，等 leader 下次 `Idle`），派生时降级为报错 |
| 系统错误 | 读取已过期的执行结果（`ReportExpired`） | 这是 agent-runtime 的 `SubmissionReport` 保留窗口（`outcome_retention = 3600s`、`outcome_capacity = 1024`），与 Task 的 `read_output` 无关；团队**不依赖**回读报告：空闲原因/完成状态/失败原因在 run settle 时立即写入邮箱 |
| 业务逻辑错误 | 唤醒/派生时 `AgentOptions` 与首轮不一致（`AgentOptionsConflict`） | 团队持有 `AgentOptions` 冻结快照（含 `extras`、`source`、`agent_type`），逐字段复用；身份变更（成员名/颜色/角色/`tool_policy`）一律 `dispose` 后重建，禁止原地改 `extras` |
| 系统错误 | 任务配额耗尽（`TaskError` 配额语义） | 会话派发配额默认 10、嵌套深度默认 5，按根会话原子预留（`QuotaReservation`）；派生失败返回 `AgentCoordinationError::ConcurrencyExceeded`（上游 `TaskError::QuotaExhausted` 的语义）并给出当前值与上限；唤醒不占新配额（复用同一成员实例） |
| 系统错误 | 任务状态或版本冲突 | 档案用 `revision` CAS、任务用 `TaskId + attempt + revision` CAS；冲突重读后重试一次，仍冲突返回 `AgentCoordinationError::Task`（上游 `TaskError::Conflict`）；停止与完成竞争**返回胜出的终态**（幂等），晚到的完成回调不得把已 `Stopped` 的代次改为成功 |
| 系统错误 | Task 服务运行时不可用（`TaskError` 不可用语义） | 返回 `AgentCoordinationError::Task`；降级规则：后台不可用 → 同步执行；仍不可用则**不登记任务、仅会话转录可查**（成员工作记录在 `{session_dir}/subagents/agent-{agent_id}.jsonl`） |
| 系统错误 | 任务历史缺失（`TaskError` 历史缺失语义） | `TaskRuntimePort` 找不到已归档代次时返回 `TaskError::NotFound`，**不重放、不重建**副作用；向调用方给出可操作的"重新派发"提示 |
| 系统错误 | 任务存储故障（`TaskError` 存储语义） | 返回 `AgentCoordinationError::Task`（上游 `TaskError::Unavailable`）→ 500；已受理的执行继续收敛，恢复与审计索引保留，清理未完成记待办、不阻塞主流程 |
| 系统错误 | 任务停止失败（`TaskRuntimePort::stop(task_id, origin)` 报错） | 以"已退出、任务归属待清理"收尾并留记录，不反复重试（F-TC-18）；存在待解绑任务时返回部分收尾状态，不宣称全部动作已完成 |
| 系统错误 | 任务输出读取失败/越界 | `TaskRuntimePort::output_ref(&TaskHandle)` 只返回受控 `OutputRef`；越界、重解析点、超限（单次 8 MB、文件上限 5 GB）一律拒绝并给截断标记，不返回未经校验的裸路径 |
| 系统错误 | 附件序列化失败 | 3 个团队附件类型必须在 `prepare` 阶段完成 `register_attachment_serialize_service`；漏注册时写会话报 `SerializationFailed`，按"本轮不注入该附件 + 记日志"降级，禁止静默丢弃成员汇报 |
| 系统错误 | session-meta 写入时会话非 Active | 返回 `AgentCoordinationError::Meta`（上游 `MetaError::NotActive`）；成员归属指针必须在派生后、`run_agent` 前写入（此时会话 Active）；写入失败按"成员无持久身份"降级：仅内存名册可查，重启后不可恢复，记日志不重试风暴 |
| 系统错误 | Task 契约未落地（`TaskService` 未发布） | 降级：不登记任务、不依赖 `task.subagent_idle`；成员并发计数由团队内存名册维护，成员一轮工作仅会话转录可查；服务落地后由同一处改为 `register` + `mark_running`，行为对模型透明 |
| 系统错误 | 三个团队工具注册/注销失败 | `prepare` 阶段注册失败 → 激活失败（返回 `AgentCoordinationError::Runtime`），不进入应用态；`dispose` 阶段 `unregister` + `drain_registration`，失败只记日志 |
| 用户输入错误 | 创建团队时团队名为空或非法字符 | 返回 `AgentCoordinationError::MissingField`（`field = "name"`），SDK 400；团队名同时用于目录名，必须做路径安全校验（拒绝 `..`、分隔符、保留名）；冲突时按合并设计生成唯一名称 |
| 用户输入错误 | 成员名重复或超出扁平名册限制 | 返回 `AgentCoordinationError::MemberExists`（F-TC-05） |
| 用户输入错误 | 批量设定成员权限模式取值非 6 个合法取值之一 | 先校验全部成员与 6 个模式，任一非法即整体拒绝（`AgentCoordinationError::InvalidMode`，SDK 400），不做部分提交 |
| 用户输入错误 | 显式指定 tmux 但环境不具备分屏能力 | 直接报错并给安装指引，`AgentCoordinationError::UnsupportedRuntime`；`auto` 模式缺分屏能力时记本会话降级并通知用户，绝不擅自偷换路径（F-TC-03） |
| 用户输入错误 | 向已退出的成员再次发送关闭请求 | 按"收件人不存在"失败，`AgentCoordinationError::MemberNotFound`（F-TC-14） |
| 业务逻辑错误 | 当前会话已有团队时再次建队 | 拒绝并提示先解散既有团队（F-TC-02 单会话至多一队） |
| 业务逻辑错误 | 成员尝试派生成员 | 拒绝并提示改走普通子代理（F-TC-05 花名册扁平） |
| 业务逻辑错误 | 解散团队时部分成员超时未退出 | 阻止解散，返回 `AgentCoordinationError::MembersStillActive` 与需手动终止的成员名单（F-TC-14，最多等 10 秒、每 500ms 检查） |
| 业务逻辑错误 | 重复回复审批 | 由 `PermissionApprovalService` 幂等收敛：同一 `command_id` 的 `ReplyAsk` 返回已有结果；团队映射为 `AgentCoordinationError::Internal`（固定说明，500）；答复按请求 ID、发送者、目标与有效期匹配，首个有效答复生效 |
| 业务逻辑错误 | 结构化协作消息被用于广播 | 发送侧拒绝（F-TC-10）：权限请求/响应、沙箱权限、计划审批、退出请求、规则更新、模式切换等协议消息只允许单发；广播只接受纯文本并排除发送者 |
| 业务逻辑错误 | 非负责人审批计划 | 发送侧拒绝（F-TC-10）；计划只能由 leader 审批（**该能力未落地**，落地时按 `membership.role == "leader"` 判定，而不是"持有团队上下文"） |
| 业务逻辑错误 | 未知消息类别 | 按非特权纯文本处理，不进协议处理器、不触发唤醒（F-TC-10） |
| 安全类异常 | 成员自行放行高危操作 | 成员侧不存在"自动批准"；所有 `Ask` 经 `permission-approval` 回流 leader（F-TC-15），唯一自动放行来自命令类操作的安全分类器 |
| 安全类异常 | 审批请求无应答 | `permission-approval` 的 `Pending → Unavailable → Deny`，**无应答按拒绝**；默认不过期，`max_timeout = 86400s`；成员侧按拒绝继续，不回退成放行（F-TC-15） |
| 安全类异常 | "始终允许"改写 leader 自身权限模式 | 不改写 leader 权限模式；"始终允许"经 `AlwaysAuthorizationPlan` 只对同类操作持续生效（`settings_rule_grant` 写规则 / `mode_grant` 切会话模式）（F-TC-15） |
| 安全类异常 | 团队级允许路径越界 | 派生成员时把允许路径转成会话内允许规则；绝对/相对路径按"该目录下全量匹配"展开，不做前缀外的隐式放宽；成员按 leader 模式、白名单与团队授权取交集再扣除拒绝项 |
| 安全类异常 | 成员消息内容注入（进入 leader 上下文或 SSE） | 成员消息一律按纯文本处理：进入附件前转义控制字符与消息边界标记，不拼接可执行指令片段；SSE `message_text` 只承载文本；协议消息按 schema 校验，缺字段即拒绝（F-TC-10） |
| 安全类异常 | 终止/关闭的归属校验 | 终止、关闭、强制终止前校验三件事：`(team_name, member_name)` 与目标会话的 `membership` 指针双向一致、目标会话 `parent_session_id` 等于本团队 leader 会话、目标属于本团队名册；任一不匹配即拒绝，避免跨团队误杀（F-TC-18） |
| 安全类异常 | 隔离区（成员工作副本）清理误删 | 工作副本目录存在未提交变更时不删除，保留目录并在结果里报告路径与原因；`session-worktree` 当前为桩（"not implemented"），本期不产生真实工作副本，规则保留 |
| 安全类异常 | 身份缺失者获得负责人能力 | 已知放宽（F-TC-05）：无成员身份但持有团队上下文者按 leader 处理；成员身份由会话恢复阶段用 `membership` 指针补齐；明确未知成员返回"身份未解析" |
| 系统负载 | 多成员同时空闲汇报 | 每收件人独立邮箱 + 按序追加 + `seq` 单调，写不排队；唤醒侧受 `max_pending_inputs = 64` 约束，超限走 `QueueFull` 降级 |
| 系统负载 | 大量孤儿团队堆积（历史崩溃遗留） | 启动只回收能解析、非当前会话、无活跃分屏成员且超过默认 7 天的档案；先处理已登记工作树再清团队目录；单个团队失败不阻塞其他（F-TC-19） |
| 系统负载 | 分屏成员崩溃后残留 | 本期无跨进程成员（⛔ 后置：需独立进程 + IPC 桥 + 跨进程租约）；10 分钟无进展由看门狗按每 60 秒检查处理，判死后按阶段阈值 + 30 秒缓冲收场。分屏后端落地后才引入"每成员一个租约文件、单写者、原子替换、含 seq/TTL/pid"（F-TC-19） |

---

## 3.1.6.4 类或组件设计

**实现状态：✅ 已落地（Team 侧）。** 团队契约在本仓 `crates/core/contracts/agent-coordination-contracts` 的 `team` 模块（`services.rs` 发布 `AgentCoordinationService`，`Service::NAME = "codeagent.agent.coordination"`），插件在 `crates/core/plugins/execution-and-scheduling/agent-coordination`；`contracts/core-plugins.json` 中 `agent_coordination` 为 `delivery: "mvp"`、`package: "codeagent-plugin-agent-coordination"`。任务侧仍以《详细设计-内核-执行与调度-Agent协同与Task插件》§2.5/§2.6 为准，`TaskService` 未落地，本插件按 `TaskRuntimePort` + `DisabledTaskRuntime` 降级。本节给出**实际**结构。

> **cloudmodeling 类图说明**：Rust trait/struct 不适用 UML 类图，本节用文本结构树（crate/模块结构树）+ Rust trait/struct 代码块替代 UML 类图。`TeamCoordinator` 聚合结构 + 六层内部 trait + 上游服务槽关系见 §2.1 与 §2.2 的代码块。

### 1. 插件工程结构树

```text
crates/core/contracts/agent-coordination-contracts/     # 本仓契约 crate（team 部分）
└── src/team/
    ├── mod.rs
    ├── type.rs                 # TeamManifest/Member/MemberInfo/MemberDetail/TeamInfo/TeamSummary/
    │                           # Identity/MembershipPointer/MailboxEntry/MailboxCursor/StructuredMessage/
    │                           # LivenessReport/HeartbeatThresholds/各 *Request 与 *Result
    └── api.rs                  # AgentTeam trait（13 方法，全部 BoxFuture）

crates/core/plugins/execution-and-scheduling/agent-coordination/
├── Cargo.toml                  # package.metadata.codeagent: domain/plugin_id/logical_plugins
├── src/plugin.rs               # Cordis 适配：inject 声明七个必需 + 可选服务；apply 发布服务槽、注册四个工具与静态段、一个有序 defer
├── src/plugin/factory.rs
├── src/descriptor.rs           # core_plugin_catalog::find("agent_coordination")
├── src/lib.rs
├── src/config.rs               # AgentCoordinationConfig（teams_root）+ GateSettings
├── src/error.rs                # 上游错误 → AgentCoordinationError 的映射
├── src/context.rs              # 可信调用方视图（CallerView）
├── src/ports/
│   ├── mod.rs                  # 端口模块声明（重导出 DisabledTaskRuntime）
│   └── task_runtime.rs         # DisabledTaskRuntime（Task 落地前的任务运行时桩，恒不可用）
├── src/tools/                  # 四个工具定义与执行体（执行体写在 ToolDefinition 内）
│   ├── mod.rs                  # 工具名常量、tool_source_id、feature_disabled 错误码
│   ├── agent_tool.rs           # Agent：普通派发 + 团队派生（团队开关关闭时该分支固定 feature_disabled）
│   ├── team_tools.rs           # TeamCreate（Explicit Exclusive）/ TeamDelete
│   └── message_tool.rs         # SendMessage
├── src/bin/coordination_smoke.rs  # 冒烟工具（装配真实插件 + 内存替身上游，退出码 0 即通过）
├── src/team/
│   ├── mod.rs                  # TeamCoordinator（聚合）+ TeamPorts + TeamSessionState；13 个端口方法的实现
│   ├── types.rs                # TeamPaths（三处 ensure_* + remove_team_dir）/ TeamSessionState 等内部类型
│   ├── archive.rs              # TeamArchive：FileStore 原子写 + revision CAS + 损坏判别
│   ├── mailbox.rs              # Mailbox：每 (发送者,收件人) 一个 jsonl + 收件人游标
│   ├── identity.rs             # IdentityResolver：session-meta 六键指针 + 档案反查
│   ├── location.rs             # LocationAdapter：本期仅 InProcessLocation，分屏后置
│   ├── lifecycle.rs            # MemberLifecycle：派生/结算/状态迁移/唤醒 leader
│   ├── members.rs              # MemberLedger：后台轮次台账（spawn/cancel/drain/running_rounds）
│   ├── liveness.rs             # 运行时信号推导 phase + 阈值（不落心跳文件）
│   ├── shutdown.rs             # ShutdownCoordinator：request_shutdown（先 CAS 名册再幂等投递）/ handle_close_rejection / 强杀
│   ├── approval.rs             # ApprovalBridge：身份填充 + 答复桥接（上游是 ApprovalReplyPort）
│   ├── recovery.rs             # OrphanSweeper：孤儿回收四判据
│   └── attachments.rs          # 静态段 + 序列化注册
└── tests/                      # plugin.rs / contract.rs / team_*.rs / unit/ / support/ / fixtures/
```

**契约位置（易错项）**：本插件的契约 crate 在**本仓** `crates/core/contracts/agent-coordination-contracts`——Service 槽（`AgentCoordinationService`，`Service::NAME = "codeagent.agent.coordination"`，**无** `.v0` 后缀）在 `services.rs`，领域端口（`Subagent`/`AgentTeam` 与 `Identity`/`MemberInfo` 等）在 `subagent/`、`team/` 子模块。**这是对本设计的有意修订**（原稿写"CodeAgentContracts 仓"）：外仓只能经默认分支 git 依赖引用，worktree 内无法编译验证。传输 DTO 仍在 `core-wire`（`events::team`、`v2::team`），事件语义在 `core-domain-events`；REST 与事件**均未落地**。

**插件形态与合并设计的关系**：合并设计的目标态是**两个包**——Task（`codeagent.execution.task`，包 `agent-task`）与 Collaboration（`codeagent.execution.collaboration`，包 `agent-collaboration`，内含 Subagent/Team/Workflow）；本轮交付的是**单 crate** `agent_coordination`（catalog `delivery: "mvp"`）。最终归位（保留独立 crate 还是并入 `agent-collaboration`）**待后续落地**，两种形态下 `AgentTeam` 的接口与数据模型不变。

**包与元数据**：包名 `codeagent-plugin-agent-coordination`；`package.metadata.codeagent` 声明 `domain = "execution-and-scheduling"`、`plugin_id = "agent_coordination"`、`logical_plugins = ["agent_coordination"]`。目录名用**连字符**（`agent-coordination`），crate 目录不在 `native/` 之下，也不使用下划线目录名。

**测试布局**：`tests/plugin.rs`（插件生命周期：`Factory`/`Activation`、`provide`、`defer` 注销）、`tests/contract.rs`（Factory/所有权）、`tests/team_*.rs`（集成：archive/mailbox/coordinator/members/recovery/shutdown/context）、`tests/unit/team/<module>/tests.rs`（单元，经 `#[cfg(test)]` + `#[path]` 入口）、`tests/support/`、`tests/fixtures/`。

**交付前置（四件套）已全部满足**：catalog 已改为 `package: "codeagent-plugin-agent-coordination"` / `delivery: "mvp"`；`scripts/check_ssot_layout.py` 与 `scripts/generate_core_plugin_catalog.py --check` 均退出码 0；crate 骨架（`src/plugin.rs`、`src/descriptor.rs`、`src/plugin/factory.rs`、`tests/plugin.rs`、`tests/contract.rs`）齐备。

### 2. 核心 trait 设计

#### 2.1 聚合结构（契约服务槽 + 插件侧协调器）

```rust
// —— 契约 crate：crates/core/contracts/agent-coordination-contracts/src/services.rs ——
/// 协同层发布的服务；只持有两个领域端口，不解释端口行为。
pub struct AgentCoordinationService {
    /// 子代理端口（见子代理文档）。
    pub subagent: Arc<dyn Subagent>,
    /// 团队端口。
    pub team: Arc<dyn AgentTeam>,
}

impl cordis_rs::Service for AgentCoordinationService {
    /// 服务槽名：不带预留期的 `.v0` 后缀。
    const NAME: &'static str = "codeagent.agent.coordination";
}

// —— 插件 crate：src/team/mod.rs ——
/// 协调器的上游依赖，全部按 trait 注入。
pub struct TeamPorts {
    /// 团队档案层：名册的唯一事实源。
    pub archive: Arc<dyn TeamArchive>,
    /// 成员消息箱：投递成员消息。
    pub mailbox: Arc<dyn Mailbox>,
    /// 身份层：由**成员**会话反查团队身份（投递归属与身份视图；唤醒路径不经过它，裁决 96）。
    pub identity: Arc<dyn IdentityResolver>,
    /// 运行位置适配器：派生成员时解析本期真实可用的后端。
    pub location: Arc<dyn LocationAdapter>,
    /// 成员生命周期层：派生一轮工作、结算与名册状态迁移。
    pub lifecycle: Arc<dyn MemberLifecycle>,
    /// 关闭协调器：协商退出、强制终止与三处收敛。
    pub shutdown: Arc<ShutdownCoordinator>,
    /// 孤儿团队回收器：启动期清理。
    pub sweeper: Arc<OrphanSweeper>,
    /// 上下文附件句柄（可选）：静态段与序列化注册由装配完成，协调器只保留句柄。
    pub attachments: Option<Arc<ContextAttachmentsService>>,
    /// 团队上下文求值端口：把 leader 会话求值成一份名册快照。
    pub team_context: Arc<dyn TeamContextSource>,
    /// 代理运行时服务：成员状态查询与存活巡检。
    pub runtime: Arc<AgentRuntimeService>,
    /// 团队目录布局：解散团队时整目录删除。
    pub paths: TeamPaths,
}

/// 团队协调器：把六层聚合成 [`AgentTeam`] 端口。
///
/// 两种形态共享同一份端口、缓存与色板计数：**无绑定形态**（本类型自己实现端口，调用方身份
/// 来自请求）与**绑定形态**（`with_caller` 返回 `AgentTeamForCaller`，归属校验以绑定身份为准）。
pub struct TeamCoordinator {
    /// 上游依赖。
    ports: TeamPorts,
    /// 名册快照缓存：静态段同步读取它（与 `CoordinatorTeamContext` 共享同一个 `Arc`）。
    cache: Arc<TeamContextCache>,
    /// 团队名 → 下一识别色下标；取色与推进在同一临界区内完成，因此失败的派生也会消耗一个颜色。
    color_index: Mutex<BTreeMap<String, u32>>,
}

// —— 插件 crate：src/team/types.rs ——
/// 团队目录布局：`std::fs` 只允许出现在这里的四个函数里（三处 `ensure_*` + `remove_team_dir`）。
pub struct TeamPaths { /* root: PathBuf */ }

impl TeamPaths {
    pub fn ensure_root(&self) -> std::io::Result<()>;
    pub fn ensure_team_dir(&self, team_name: &str) -> std::io::Result<()>;
    pub fn ensure_mailbox_dir(&self, team_name: &str, recipient: &str) -> std::io::Result<()>;
    /// 第四处 `std::fs`：解散团队时整目录删除。
    pub fn remove_team_dir(&self, team_name: &str) -> std::io::Result<()>;
}

/// 会话级团队状态（进程内、不落盘；进程重启后由档案重新推导）。
pub struct TeamSessionState {
    /// 运行位置是否已降级：显式请求分屏但宿主不支持时置位，同一会话后续请求不再重复尝试。
    pub location_degraded: bool,
    /// 识别色轮转的当前位置；每次派生成员后递增，对固定色板取模。
    pub color_index: u32,
}
```

> **与设计原稿的差异**：原稿的 `TeamService` 把六层端口、会话级 `sessions: Mutex<HashMap<SessionId, TeamSessionState>>`、`ClosureState` 与全部上游 `ServiceRef` 塞进一个结构体，并假定文件存储是可选依赖。实际交付：协调器只持 `TeamPorts` + 名册缓存 + 色板计数；关闭协商的局部状态由 `ShutdownCoordinator` 自己持有；`FileSystemService`/`StorageService` 是 **`inject` 的必需依赖**（缺则 `apply` 失败）——团队持久化是核心能力，可选时团队特性在缺服务时没有退化语义。

#### 2.2 AgentTeam trait（13 个方法，只有一套签名）

```rust
// crates/core/contracts/agent-coordination-contracts/src/team/api.rs
use crate::subagent::BoxFuture;

/// 团队端口：档案、成员派生、消息投递、成员生命周期与查询。
///
/// 入参一律是**请求结构体**（`*Request`）或标识，出参是**领域类型**；签名里不出现
/// `AuthorizedContext`（归属校验由实现按请求里的 `CallerContext`/`session_id` 完成）。
pub trait AgentTeam: Send + Sync {
    /// 建队：一个会话至多一支团队；团队名冲突不报错，实现生成唯一名。
    fn create_team<'a>(&'a self, request: CreateTeamRequest)
        -> BoxFuture<'a, Result<TeamInfo, AgentCoordinationError>>;

    /// 解散：确认成员收场后删除团队目录与档案；仍有活跃成员返回 `MembersStillActive`。
    fn disband_team<'a>(&'a self, team_name: &'a str, session_id: &'a SessionId)
        -> BoxFuture<'a, Result<(), AgentCoordinationError>>;

    /// 派生成员：走普通子代理的派发链路 + 跨轮团队身份；成员的执行形态恒为进程内。
    fn create_member<'a>(&'a self, request: CreateMemberRequest)
        -> BoxFuture<'a, Result<MemberInfo, AgentCoordinationError>>;

    /// 投递消息：只有本团队的 leader 或成员可以投递（否则固定 `Internal`）。
    fn send_message<'a>(&'a self, request: SendMessageRequest)
        -> BoxFuture<'a, Result<SendMessageResult, AgentCoordinationError>>;

    /// 协商关闭：先 CAS 名册置 `ShutdownRequested`，再幂等投递 `close_request`。
    fn shutdown_member<'a>(&'a self, team_name: &'a str, member_name: &'a str)
        -> BoxFuture<'a, Result<MemberOperationResult, AgentCoordinationError>>;

    /// 强制终止：中断当前轮次、结算排队输入、收敛名册（终态 `Terminated`）。
    fn terminate_member<'a>(&'a self, team_name: &'a str, member_name: &'a str)
        -> BoxFuture<'a, Result<MemberOperationResult, AgentCoordinationError>>;

    /// 列出会话可见的团队摘要（计数不含 leader）。
    fn list_teams<'a>(&'a self, session_id: &'a SessionId)
        -> BoxFuture<'a, Result<Vec<TeamSummary>, AgentCoordinationError>>;

    /// 批量切换成员权限模式：全有或全无，已是目标模式的不计入 `updated_count`。
    fn set_member_modes<'a>(&'a self, request: SetMemberModesRequest)
        -> BoxFuture<'a, Result<ModeChangeResult, AgentCoordinationError>>;

    /// 单个成员详情：`running_rounds` 是**当前在飞轮次**，不是历史累计。
    fn get_member_detail<'a>(&'a self, team_name: &'a str, member_name: &'a str)
        -> BoxFuture<'a, Result<MemberDetail, AgentCoordinationError>>;

    /// 按会话反查团队身份；会话不属于任何团队时 `Ok(None)`（不是错误）。
    fn resolve_identity<'a>(&'a self, session_id: &'a SessionId)
        -> BoxFuture<'a, Result<Option<Identity>, AgentCoordinationError>>;

    /// 恢复团队上下文；没有团队时 `Ok(None)`，不做写入、不重建成员会话。
    fn restore_team_context<'a>(&'a self, session_id: &'a SessionId)
        -> BoxFuture<'a, Result<Option<TeamInfo>, AgentCoordinationError>>;

    /// 回收孤儿团队：同时满足四判据才删除，宁可持续残留也不误删。
    fn cleanup_orphan_teams<'a>(&'a self, current_session: &'a SessionId)
        -> BoxFuture<'a, Result<Vec<String>, AgentCoordinationError>>;

    /// 存活观测：只读，不写心跳文件、不因判死而终止成员。
    fn check_heartbeat<'a>(&'a self, team_name: &'a str)
        -> BoxFuture<'a, Result<Vec<LivenessReport>, AgentCoordinationError>>;
}
```

> **归属与降级口径**：`create_member` 的 `caller` 不是该团队 leader → `NotOwner`；`send_message` 的
> `caller` 既不是 leader 也不是在册成员 → 固定 `Internal`（说明文案 `only team members may message this team`）；
> `disband_team` 的 `session_id` 不是 leader 会话 → 固定 `Internal`（`detail = "only the team leader may disband
> the team"`，裁决 93：`NotOwner` 的 `agent_id` 只能点名子代理、表达不了"不是本团队 leader"）。端口**不做隐式降级**：团队特性关闭 →
> `FeatureDisabled`，显式请求分屏 → `UnsupportedRuntime`；任务运行时不可用**不是**错误（成员照常运行，
> 只是不登记任务、`MemberInfo::task_id` 为 `None`）。标识类型统一 `core_contracts::AgentId`/`SessionId`，
> 错误统一 `AgentCoordinationError`（`#[non_exhaustive]`，`code()` 是稳定错误码）。

> **成员状态与 Task 状态相互独立**：`TeamManifest.members[].status` 只暴露 `running`、`idle`、`shutdown_requested` 三值；`TaskRecord`/`TaskAttempt` 的状态是 `Pending → Running → Completed | Failed | Stopped`（`Stalled` 仅后台化工具使用，成员不使用）。成员一个工作轮次结束（run settle）后进入 `idle`，而该成员的 Task 可能仍是 `Running`；反过来 Task 已终态也不代表成员已退出。

#### 2.3 关键数据结构

```rust
// 以下类型全部来自 crates/core/contracts/agent-coordination-contracts/src/team/type.rs。
/// 成员身份（`resolve_identity` 的返回值；只读快照，改名/改色后要重新解析）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Identity {
    /// 团队标识
    pub team_id: String,
    /// 团队名
    pub team_name: String,
    /// 成员标识（leader 身份下是 leader 的成员位标识）
    pub member_id: String,
    /// 成员名
    pub member_name: String,
    /// 识别色；`None` 表示尚未分配
    pub color: Option<String>,
    /// 在团队里的角色（序列化 `leader`/`member`）
    pub role: TeamRole,
    /// 该身份的代理标识，等于持有身份的会话标识
    pub member_agent_id: AgentId,
}

/// 团队内角色
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TeamRole {
    /// 团队负责人
    Leader,
    /// 普通成员
    Member,
}

/// 派生成员之后返回的成员视图（只带定位成员所需的最小字段）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemberInfo {
    /// 成员标识
    pub member_id: String,
    /// 团队实际注册的成员名（规整之后的名字，后续调用必须用它）
    pub name: String,
    /// 成员的代理标识，等于成员会话标识
    pub member_agent_id: AgentId,
    /// 识别色；`None` 表示尚未分配
    pub color: Option<String>,
    /// 成员登记的任务编号；任务运行时不可用时为 `None`
    pub task_id: Option<TaskId>,
}

/// 单个成员的详情视图。
///
/// `running_rounds` 是**当前在途**的运行轮次数（还在后台推进、尚未结算），不是历史累计的
/// 已完成轮数——实现不维护"跑过几轮"的计数器（裁决 80）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemberDetail {
    /// 成员档案快照
    pub member: Member,
    /// 当前观测到的成员状态
    pub status: MemberStatus,
    /// 当前在途的运行轮次数（尚未结算）
    pub running_rounds: u32,
}

/// `send_message` 入参。
///
/// 归属校验看 `caller`（工具执行上下文铸造的可信身份），模型给的 `sender_name` 不能绕过。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendMessageRequest {
    /// 目标团队名
    pub team_name: String,
    /// 收件人名；必须在册，否则不写邮箱并返回 `MemberNotFound`
    pub recipient_name: String,
    /// 消息正文
    pub message: String,
    /// 发送者名；`None` 表示按人类用户（`user`）记名
    pub sender_name: Option<String>,
    /// 发起投递的调用方上下文
    pub caller: CallerContext,
}

/// `send_message` 出参：`success` 只表示邮箱写入已确认，不表示收件人读过。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendMessageResult {
    /// 邮箱写入是否已确认送达（`Ok` 路径恒为 `true`）
    pub success: bool,
    /// 实际收件人名（规整之后）
    pub recipient_name: String,
}

/// 单个成员的权限模式变更项。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemberModeChange {
    /// 目标成员名
    pub member_name: String,
    /// 目标权限模式名
    pub mode: String,
}

/// `set_member_modes` 出参（全有或全无；已是目标模式的不计入 `updated_count`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModeChangeResult {
    /// 整批是否已生效
    pub success: bool,
    /// 团队名
    pub team_name: String,
    /// 实际发生变更的成员数
    pub updated_count: u32,
    /// 实际应用的变更列表，顺序与请求一致
    pub changes: Vec<MemberModeChange>,
}

/// `shutdown_member` / `terminate_member` 出参。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemberOperationResult {
    /// 团队名
    pub team_name: String,
    /// 成员名
    pub member_name: String,
    /// 操作之后的成员状态（四值）
    pub status: MemberOperationStatus,
}

/// 成员操作（关闭、终止）之后报告的成员状态（**四态**）。
///
/// 比 [`MemberStatus`] 多一个终态 `Terminated`：协商关闭成功后成员仍可被唤醒，而强制终止
/// 之后成员已收场，两者必须区分。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemberOperationStatus {
    /// 运行中：操作没有改变成员状态（例如关闭请求被拒绝）
    Running,
    /// 空闲：操作后成员处于空闲，仍可被唤醒
    Idle,
    /// 已请求关闭：协商关闭已送达，等待成员收场
    ShutdownRequested,
    /// 已终止：成员已收场（终态），需要重新派生才能继续协作
    Terminated,
}

/// 团队档案（磁盘事实源；`{config_home}/teams/<team_name>/team.json`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TeamManifest {
    /// 团队标识（档案的稳定标识，与团队名分开）
    pub team_id: String,
    /// 团队名（磁盘目录名与工具入参都用它）
    pub name: String,
    /// 团队描述
    pub description: Option<String>,
    /// 团队创建时间
    pub created_at: DateTime<Utc>,
    /// 档案最后一次写入的时间
    pub updated_at: DateTime<Utc>,
    /// leader 的代理标识（leader 是主会话，本身不登记为成员任务）
    pub leader_id: AgentId,
    /// leader 的会话标识；`None` 表示档案里缺这条记录（旧档案或建队未完成）
    pub leader_session: Option<SessionId>,
    /// 允许成员访问的路径白名单
    pub allowed_paths: Vec<String>,
    /// 在界面上隐藏的终端页标识（**TUI 语义，插件只存不解释**）
    pub hidden_terminal_pages: Vec<String>,
    /// 档案版本号；每次写入递增，用作原子替换的冲突校验
    pub revision: u64,
    /// 成员表；leader 不在其中
    pub members: Vec<Member>,
}

/// 团队档案里的一个成员（档案是"成员是否在册"的唯一事实源）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Member {
    /// 成员标识：档案内的稳定标识，与成员会话标识分开
    pub member_id: String,
    /// 成员名：团队内唯一
    pub name: String,
    /// 成员的代理标识，等于成员会话标识
    pub member_agent_id: AgentId,
    /// 成员的代理类型；`None` 表示按通用代理类型执行
    pub agent_type: Option<String>,
    /// 成员的后端形态；本期恒为 `InProcess`
    pub backend: TeamBackend,
    /// 成员的工作目录；本期成员与 leader 共用同一目录
    pub cwd: PathBuf,
    /// 派生时给出的初始任务说明
    pub initial_task: Option<String>,
    /// 成员使用的模型；`None` 表示按默认规则决定
    pub model: Option<MemberModel>,
    /// 识别色；`None` 表示尚未分配
    pub color: Option<String>,
    /// 是否强制成员先出计划、经 leader 批准后再执行
    pub force_plan: bool,
    /// 成员当前的档案状态
    pub status: MemberStatus,
    /// 成员会话的权限模式名
    pub permission_mode: Option<String>,
    /// 成员加入团队的时间
    pub joined_at: DateTime<Utc>,
    /// 档案里这个成员最后一次更新的时间
    pub updated_at: DateTime<Utc>,
    /// 成员登记的任务编号；任务运行时不可用时为 `None`
    pub task_id: Option<TaskId>,
}

/// 成员使用的模型（以 `kind` 为标签：`inherit` / `specific`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MemberModel {
    /// 继承 leader 的模型选择
    Inherit,
    /// 显式指定成员使用的模型
    Specific {
        /// 模型提供方标识
        provider: String,
        /// 模型标识
        model: String,
        /// 推理强度；`None` 表示使用默认强度
        reasoning_effort: Option<String>,
    },
}

/// 成员运行后端（本期只有同进程；分屏后置）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TeamBackend {
    /// 同进程（本期唯一实现形态）
    InProcess,
    /// tmux 分屏（⛔ 后置，无实现）
    Tmux,
    /// iTerm2 分屏（⛔ 后置，无实现）
    Iterm2,
}

/// 成员档案状态三值（与 Task 执行状态相互独立）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemberStatus {
    /// 运行中
    Running,
    /// 空闲
    Idle,
    /// 已请求关闭
    ShutdownRequested,
}

/// 成员消息箱的结构化协议消息（以 `type` 为标签，6 类）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StructuredMessage {
    /// 成员一轮工作结束后的空闲汇报
    IdleReport {
        reason: IdleReason,
        completion: CompletionStatus,
        failure_reason: Option<String>,
        task_id: Option<TaskId>,
        last_turn_summary: Option<String>,
    },
    /// leader 请求成员协商关闭
    CloseRequest {
        request_id: String,
        expires_at: Option<DateTime<Utc>>,
    },
    /// 成员拒绝关闭并说明原因
    CloseRejection {
        request_id: String,
        reason: String,
    },
    /// leader 派发新任务
    TaskAssignment {
        request_id: String,
        task: String,
    },
    /// 规则更新（整体替换成员手上的旧规则）
    RuleUpdate { rules: Vec<String> },
    /// 请求切换成员权限模式
    ModeSetRequest {
        request_id: String,
        mode: String,
        expires_at: Option<DateTime<Utc>>,
    },
}

/// 存活判定的分级阈值与缓冲（进程内常量，不落盘、不序列化）。
#[derive(Debug, Clone)]
pub struct HeartbeatThresholds {
    /// `Spawning` 阶段：60s
    pub spawning: Duration,
    /// `Querying` 阶段：300s
    pub querying: Duration,
    /// `ToolRunning` 阶段：600s
    pub tool_running: Duration,
    /// `Idle` 阶段：60s
    pub idle: Duration,
    /// `Terminating` 阶段：30s
    pub terminating: Duration,
    /// 超过阈值之后再给的缓冲
    pub grace: Duration,
}
```

> **与设计原稿的差异**：原稿的 `Identity` 带 `task_id`、`MemberInfo.member_id` 是 newtype、`Member` 带
> `page_id`/`worktree`/`subscription`、`MemberOperationResult.status` 是 `MemberStatus`（三值）、
> `SendMessageInput` 没有 `caller`、`ModeChangeResult.updated_count` 是 `f64`。实际交付按契约 crate 对齐：
> 标识统一 `String`、`Member` 只保留档案字段、成员操作状态是**四值** `MemberOperationStatus`（含 `Terminated`）、
> `SendMessageRequest` 带 `caller`、`updated_count` 是 `u32`。

**权限模式（不从本 crate 定义）**：`PermissionMode` 直接复用 `context-management-contracts::PermissionMode`（serde camelCase），本 crate 只 `pub use` 再导出，不自建枚举：

| 变体 | 模式 id | 对 `Ask` 的处理 |
|---|---|---|
| `Default` | `default` | 保持 `Ask`，走审批 |
| `Plan` | `plan` | 只读放行、写拒绝 |
| `AcceptEdits` | `acceptEdits` | 工作目录内非只读放行 |
| `BypassPermissions` | `bypassPermissions` | 放行（受 `CODEAGENT_DISABLE_BYPASS_PERMISSIONS_MODE` 约束） |
| `DontAsk` | `dontAsk` | 拒绝 |
| `Auto` | `auto` | 走分类器（`AutoClassify::{Allow, Deny, Ask}`） |

**成员身份的落点**：成员身份不是"优先级链"，而是三处事实的组合——① `AgentOptions.extras` 的四个键构成**冻结快照**，参与实例复用逐字段比较，因此改身份必须 `dispose` 后重建；② session-meta 指针 `(plugin_name="codeagent.team", name="membership")`，随会话转录恢复、跨进程可读（写要求会话 Active）；③ 团队档案 `team.json` 作为名册与兜底反查。四键为 `codeagent.team.name`、`codeagent.team.member`、`codeagent.team.color`、`codeagent.team.role`；`agent_type = "teammate"`、`source = "team"`。

**写序与校验（B12）**：`IdentityResolver` 的写路径是"**先写档案、后绑指针**"——先 `TeamArchive::save` 落成员的档案行（含 `leader_session`），成功后再 `SessionMetaService::set_session_meta` 绑六键指针；`unbind` 幂等（键不存在也返回 `Ok(())`）。反查侧三条硬约束：

1. **旧档案 fail-closed**：`TeamManifest.leader_session == None` 时无法确证 leader 身份 → 返回 `Internal`（说明 `membership points at an unknown team member`），**不**猜一个身份；
2. **`team_id` 必须与档案一致**：指针里的 `team_id` 与按 `team_name` 读到的档案不符 → `Internal`（同样 fail-closed）；
3. **指针是唯一入口**：没有指针的会话（普通会话、继承型 fork）不是团队成员，即使档案里存在同名成员也不算。

`Identity.member_agent_id` 在 leader 身份下取 `TeamManifest.leader_id`（leader 的**代理**标识），不是 leader 会话标识——两者不相等。

**执行生命周期与工作轮次**：一个成员的执行生命周期（从创建到退出）= 多个工作轮次；每个工作轮次 = 一次 `run_agent` + `wait_submission`。run settle 后成员档案进入 `idle`（实例保留、Task 可能仍在 `Running`）；唤醒 = 对同一会话再次 `run_agent`（`AgentOptions` 逐字段一致，否则 `AgentError::AgentOptionsConflict`）；插话 = `run_agent(steer = Some(true))`，在下一轮 `TurnStart` 的 `context/attachments` waterfall 以 `AttachmentType::Steer` 注入。

**成员空闲处理顺序**（投递由团队侧选择下一条消息；Runtime 队列是 FIFO、无优先级）：

```text
用户插话 → 整体终止 → 成员终止 → 退出请求 → 计划审批结论 → 未读来信（leader 优先，同优先级按顺序）
        → 自主领取任务 → 等待
```

**结构化消息的收敛（13 类 → 6 类）**：原方案 13 类协议消息里，凡是已有专属服务的都改为走服务，不再进消息箱：

| 原协议消息 | v2 归位 |
|---|---|
| `PermissionRequest` / `PermissionResponse` | 交出：`PermissionApprovalService` 的 `CreateAskRequest` + `permission.asked/replied/timeout` 事件 + `POST /api/v{1,2}/permission/{requestID}/reply` |
| `SandboxPermissionRequest` / `SandboxPermissionResponse` | ⛔ 待落地：`team.sandbox.permission.request/response` 事件已定义但无发射方，也无服务承载 |
| `PlanApprovalRequest` / `PlanApprovalResponse` | ⛔ 待落地：`team.plan_approval_request/response` 仅由 leader 审批，当前无服务承载 |
| `ExecEnvPermissionRequest` / `ExecEnvPermissionResponse` | ⛔ 待落地：无服务承载 |
| `ShutdownApproval` | 并入 `CloseRequest` / `CloseRejection`，不再单独存在 |
| `RuleUpdate` / `ModeSetRequest` | 保留为结构化消息；模式变更的实际生效调用 `SessionPermissionModeSwitchService::set_session_permission_mode` |
| `IdleReport` / `TaskAssignment` / `CloseRequest` / `CloseRejection` | 保留（必须交给模型判断） |

审批与退出答复按 `(request_id, 发送者, 目标, 有效期)` 匹配，**首个有效答复生效**；未知类别按非特权纯文本处理。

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

## 3.1.6.5 数据模型设计

**实现状态：✅ Team 侧数据模型已落地**（`crates/core/contracts/agent-coordination-contracts/src/team/type.rs` + 插件 `team/` 的持久化实现）。目录约定已确定（`{config_home}/teams` 已在 `permission` 插件的系统白名单 `SystemWhitelistEntry::TeamsDir` 中放行）；成员任务输出由 Task 服务的 `OutputRef` 承载（🟡 Task 侧未落地，本插件以 `TaskRuntimePort` + `DisabledTaskRuntime` 降级）。

### 1. 存储模型说明

本子模块**不涉及数据库表**（Task 元数据在 Task 侧由 SQLite 承载，团队不碰）。持久化资产由四部分组成：

| 资产 | 位置 | 写入方式 | 事实源与约束 |
|---|---|---|---|
| 团队档案 | `{config_home}/teams/<teamName>/team.json` | 临时文件与目标文件**同目录** → 刷盘 → 校验版本（`revision`）→ 原子替换 | 磁盘唯一事实源；**读失败与"无此团队"必须区分**，读失败或档案损坏时**保留原件**，不得用空档案覆盖 |
| 成员消息箱 | `{config_home}/teams/<teamName>/mailbox/<recipient>/<sender>.jsonl` | 单写者追加（`StorageService::append_jsonl`，或 `FileStore::write_text` 整体替换） | **每个 (发送者, 收件人) 一个文件、只有一个写者**，因此不需要跨进程文件锁；读方按目录扫描 + 每文件只读尾部 |
| 成员归属指针 | session-meta `(plugin_name = "codeagent.team", name = "membership")` | `SessionMetaService::set_session_meta`（要求会话处于 Active，否则 `MetaError::NotActive`） | 随会话转录恢复、跨进程可读；值 `{ team_id, team_name, member_id, member_name, color, role }` |
| 成员任务输出 | 由 Task 服务的 `OutputRef` 承载（内部受控引用，对外经适配器投影为 `output_file`） | 团队不直接写 | 团队只持有 `TaskId`，读取走 `TaskService::read_output(ctx, TaskId, OutputReadOptions)` |

> **主键与最后更新时间适用性说明**：团队档案以 `team_id` 为稳定主键（`name` 作为文件名与检索键，改名不换 ID），并维护 `revision`（每次成功写入自增，用于版本校验与事件去重）与 `updatedAt`；成员记录以 `member_id` 为主键、以 `member_agent_id` 关联运行实例，同样维护 `updatedAt`。消息箱是**追加写日志**而非状态快照，以 `(team, recipient, sender)` 文件内的 `seq` 为序（另有全局唯一 `messageId`），不单独维护 `updatedAt`——文件顺序即时间顺序，跨文件排序用 `timestamp`。

### 2. 内存数据结构

#### 2.1 会话级状态（按 sessionId 隔离）

| 数据结构 | 键 | 值 | 说明 |
|---|---|---|---|
| `TeamPorts` | 字段 | 各层端口 | 协调器的上游依赖（六层 + 运行时 + 目录布局 + 名册求值端口） |
| `TeamCoordinator.cache: Arc<TeamContextCache>` | 团队名 | 名册快照 | 与 `CoordinatorTeamContext` **共享同一个 `Arc`**：求值端口写、静态段读 |
| `TeamCoordinator.color_index: Mutex<BTreeMap<String, u32>>` | 团队名 | u32 | 识别色轮转下标；取色即推进（同一团队按派生顺序取色，不同团队互不影响；派解散时清除该团队条目） |
| `TeamSessionState.location_degraded: bool` | — | bool | 会话级降级标记：请求的运行位置不可用时置位，本会话后续请求直接命中 in-process |
| `TeamSessionState.color_index: u32` | — | u32 | **本会话**的识别色位置（与协调器里按团队的上限配合；进程内、不落盘） |
| `MemberLedger` | `(团队, 成员)` | 在途轮次 | 后台轮次台账：`spawn` 记账、`cancel_all`/`cancel_member`/`drain` 结束轮次、`running_rounds` 读在飞数 |

> 原稿的 `TeamSessionState.team`（档案缓存）、`pending_closures`（`ClosureState`）与 `last_seen` 已删除：档案缓存归 `TeamContextCache`，关闭协商状态归 `ShutdownCoordinator`，存活观测由 `liveness::derive_phase` 按运行时信号推导——三者都不再挂在会话状态上。

#### 2.2 进程级常量与配置

| 名称 | 类型 | 说明 |
|---|---|---|
| `COLOR_PALETTE` | `&'static [&'static str]` | 识别色调色板（8 色轮转，超 8 重复） |
| `HEARTBEAT_INTERVAL` | `Duration` | 成员端阶段记录与迭代进度更新间隔（15s） |
| `HEARTBEAT_THRESHOLDS` | `HeartbeatThresholds` | 分级存活阈值（spawning 60s / querying 300s / tool_running 600s / idle 60s / terminating 30s / crashed 0s + 30s 缓冲） |
| `DISBAND_WAIT_TIMEOUT` | `Duration` | 解散团队等待时限（10s） |
| `DISBAND_POLL_INTERVAL` | `Duration` | 解散轮询间隔（0.5s） |
| `MAILBOX_TAIL_READ_BYTES` | `usize` | 读消息箱时每文件只读尾部的字节上限（避免整文件载入） |
| `MESSAGE_RECORD_LIMIT` | `u32` | 界面消息记录上限（50 条） |
| `WAKEUP_SUMMARY_MAX_CHARS` | `usize` | 唤醒通知摘要上限（约 120 字符） |
| `team.enabled`（feature flag） | `bool` | 团队总开关，经 `FeatureFlagSdk::is_on` 读取；**未配置按开启**（只有显式 `false` 才关闭），开关服务缺席时按开启并记 WARN。合并设计另有 `--agent-teams` / `CODEAGENT3_EXPERIMENTAL_AGENT_TEAMS` 两个启用入口 |
| `teammateMode` / `teammateDefaultModel` / `cleanupPeriodDays` | 强类型字段 | 经 `ConfigSchemaRegistry::register_fields` 注册 + `SettingsProvider::read_config` 读取（不是任意 key/value） |
| `CODEAGENT_CLEANUP_ORPHANED_TEAMS_DAYS` / `..._DISABLED` | 环境变量 | 默认 7 天 / 未禁用，保留天数仅接受正数，禁用值 `1`；**本仓当前未读取，待落地** |

### 3. 文件存储格式——团队档案 JSON

团队档案持久化到 `{config_home}/teams/<teamName>/team.json`：

```json
{
  "teamId": "team_xxxx",
  "name": "refactor-team",
  "description": "并行重构团队",
  "createdAt": "2026-11-24T10:00:00Z",
  "updatedAt": "2026-11-24T10:05:00Z",
  "revision": 7,
  "leaderId": "agent_lead",
  "leaderSession": "sess_xxxx",
  "hiddenTerminalPages": [],
  "allowedPaths": [
    { "path": "/src", "capability": "write", "addedBy": "leader", "addedAt": "2026-11-24T10:00:00Z" }
  ],
  "members": [
    {
      "memberId": "member_yyyy",
      "name": "explorer-1",
      "memberAgentId": "agent_yyyy",
      "agentType": "teammate",
      "backend": "in-process",
      "pageId": null,
      "cwd": "/path/to/cwd",
      "worktree": null,
      "initialTask": "审查 src/team.rs",
      "model": "inherit",
      "color": "blue",
      "subscription": "default",
      "forcePlan": false,
      "status": "running",
      "permissionMode": "default",
      "taskId": "task_zzzz",
      "joinedAt": "2026-11-24T10:01:00Z",
      "updatedAt": "2026-11-24T10:03:00Z"
    }
  ]
}
```

字段约束与解释范围：

- `revision` 是档案版本：每次成功写入自增，写入前校验读到的版本，冲突则重读合并后重试一次（**不做无限重试**）；事件侧用 `revision` 或消息 ID 去重。
- `status` 只是**上次可见快照**，恢复后成员状态一律以 `AgentRuntimeService::status(member_session)` 为准，不信任磁盘值；`status` 与 `taskId` 对应的 Task 状态相互独立。
- `taskId` 记录最近一次 `TaskService::register` 返回的编号，仅用于展示与收尾关联；进程重启后 Task 元数据由 Task 服务对账恢复，旧编号可能失效（失效判定与重关联**待落地**）。没有登记时为 `null`。
- `hiddenTerminalPages`（合并设计称"隐藏页"）、`allowedPaths` 是 **TUI 语义，插件只存不解释**——团队不做权限判定，路径放行仍由 `permission` 插件按规则作用域处理。
- `memberAgentId` 必须与成员会话的 `AgentOptions.agent_id` 一致；`AgentOptions.extras` 与 `source` 参与实例复用逐字段比较，因此改身份只能 `dispose` 重建，不能就地改档案后复用实例。
- `worktree` 字段先保留，但工作树能力本身 ⛔ 桩（`session-worktree` 返回 "not implemented"），本期恒为 `null`。
- 写入一律整体替换（同目录临时文件 → 刷盘 → 版本校验 → 原子替换），不做局部 patch；解析失败或读失败视为**损坏/读失败**，与"文件不存在（无此团队）"分别报错，并**保留原件**等待人工或下次修复。

### 4. 文件存储格式——成员消息箱

**布局**：`{config_home}/teams/<teamName>/mailbox/<recipient>/<sender>.jsonl`——**每 (发送者, 收件人) 一个分片文件，分片只有一个写者（该发送者）**。收件人的已读游标另存（见下方"已读游标"），不写进发送者的分片。

```jsonl
{"seq":1,"messageId":"msg_0001","sender":"leader","recipient":"explorer-1","body":"请审查 src/team.rs 的变更","timestamp":"2026-11-24T10:02:00Z"}
{"seq":2,"messageId":"msg_0002","sender":"explorer-1","recipient":"leader","structured":{"type":"idle_report","reason":"turn_finished","completion":"completed","task_id":"task_zzzz"},"timestamp":"2026-11-24T10:03:00Z"}
{"seq":3,"messageId":"msg_0003","sender":"leader","recipient":"explorer-1","structured":{"type":"close_request","request_id":"req_aaaa"},"requestId":"req_aaaa","expiresAt":"2026-11-24T10:10:00Z","timestamp":"2026-11-24T10:06:00Z"}
```

| 字段 | 必填 | 说明 |
|---|---|---|
| `seq` | 是 | 文件内单调递增序号，写者自增；恢复后从文件尾部最大 `seq` + 1 续写 |
| `messageId` | 是 | 全局唯一消息 ID，用于事件去重与"已读不回放" |
| `sender` / `recipient` | 是 | 发送方 / 接收方名（二者共同决定文件归属） |
| `body` | 否 | 自然语言正文（纯文本消息必填） |
| `structured` | 否 | 结构化协议消息，6 类之一（`idle_report` / `close_request` / `close_rejection` / `task_assignment` / `rule_update` / `mode_set_request`）；`body` 与 `structured` 至少一个存在 |
| `requestId` | 否 | 协议消息的请求关联 ID：审批与退出答复按 `(requestId, 发送者, 目标, 有效期)` 匹配，首个有效答复生效 |
| `expiresAt` | 否 | 协议消息失效时间；过期答复无效并向成员返回拒绝 |
| `timestamp` | 是 | 写入时刻（跨文件排序依据） |
| ~~`readAt`~~ | — | **不存在**：已读是收件人的状态，不是消息的属性（原因见下） |

**已读游标（收件人单写者）**

- **为什么不在消息记录里**：`<sender>.jsonl` 是发送者的文件。如果收件人把自己的"已读"写回去，这个文件立刻变成多写者，单写者模型失效，文件锁 + 重试 + 退避又得回来。所以已读状态必须落在**只有收件人能写**的地方。
- **内容**：`{ revision, cursors: { "<sender>": { last_read_seq, read_at } } }`。`seq <= last_read_seq` 即视为已读；跨 sender 各按自己的游标判断；广播时每个收件人各自推进自己的游标。
- **落点（实现二选一，首选 1）**：
  1. **收件人会话的 session-meta**：`(plugin_name = "codeagent.team", name = "mailbox_cursor")`。随会话转录持久化、随会话恢复重建、跨进程可读；写要求会话 Active，读不要求。
  2. **`<recipient>/_cursor.json`**：同一内容，`FileStore::write_text` + `revision` CAS 原子替换。该文件只有收件人写，与消息分片（发送者写）写者集合不重叠。
- **一致性规则**：先处理成功、再推进游标；处理失败不推进（宁可重复投递一次，也不丢消息）。读失败 ≠ 无新消息：分片损坏报 `MailboxCorrupt`，不得返回空列表。多个读方（例如 TUI 也读同一邮箱）时游标按读方命名空间分开（`lease` / `ui`），或 UI 只读快照、不推进游标——本期**待落地**。

写入与读取约束：

- **单写者**：`<recipient>/<sender>.jsonl` 只有发送方进程/任务写，故无需文件锁；同一发送方对同一接收方的写入必须串行。
- **读方扫描**：收件方读取自己目录下全部 `<sender>.jsonl`，每文件按自己的游标只读增量（尾部窗口 `MAILBOX_TAIL_READ_BYTES`）并按 `seq`/`timestamp` 合并；不跨目录扫描、不写他人文件；**读失败与"无新消息"分开报告**。
- **排空语义**：`context/attachments` waterfall 中的排空处理器读到消息后追加 `AttachmentType::TeammateMailbox` 附件；该附件要写入会话必须已 `register_attachment_serialize_service`，否则报 `SessionWriteError::SerializationFailed`。只有符合规格的普通汇报在 leader 没有运行中工作时才触发唤醒，执行中的来信留到后续处理。
- 消息箱**没有**重试退避与并发写补偿：写失败即报 `mailbox_write_failed`，由调用方决定是否重发。

### 5. SDK HTTP API 契约数据结构

团队列表：`GET /api/v{1,2}/team` 返回 `TeamSummary[]`（**裸数组**，数量字段为 f64，`memberCount` 不含 team-lead，**无 leader 字段**）：

```json
[
  { "name": "refactor-team", "memberCount": 3, "runningCount": 2, "idleCount": 1 }
]
```

模式批量变更：`PUT /api/v{1,2}/team/{teamName}/members/modes`，请求体与响应字段如下（`mode` ∈ `acceptEdits` / `bypassPermissions` / `default` / `dontAsk` / `plan` / `auto`）：

```json
{
  "changes": [
    { "memberName": "explorer-1", "mode": "plan" }
  ]
}
```

```json
{
  "success": true,
  "team_name": "refactor-team",
  "updated_count": 1.0,
  "changes": [ { "member_name": "explorer-1", "mode": "plan" } ]
}
```

单成员操作：`POST /api/v{1,2}/team/{teamName}/members/{memberName}/shutdown` 与 `DELETE /api/v{1,2}/team/{teamName}/members/{memberName}` 同构返回：

```json
{ "team_name": "refactor-team", "member_name": "explorer-1", "status": "shutdown_requested" }
```

发消息：`POST /api/v{1,2}/team/{teamName}/messages`，请求体 `{ "recipientName": "explorer-1", "message": "请审查 src/team.rs 的变更", "senderName": "user" }`（`senderName` 缺省 `"user"`），响应：

```json
{ "success": true, "recipientName": "explorer-1" }
```

> **无 REST 契约**的团队操作：`create_team`、`disband_team`（只经 `TeamCreate` / `TeamDelete` 工具）、`get_member_detail`（仅内部/TUI 查询；若要对外暴露需先补 `core-wire`）。`send_message` 同时有 REST 与 `SendMessage` 工具两个入口，二者写同一份消息箱。上述 5 个路由与 13 类事件当前 ⛔ 均无实现：无路由挂载、无发射方、无 `EventMapping`，SSE 白名单只登记了 4 个 `team.*` 事件。

## 3.1.6.6 接口设计

**实现状态**：✅ 团队端口与服务槽已落地（`AgentCoordinationService` / `codeagent.agent.coordination`，13 个方法）；⛔ 5 个团队 REST 路由与 13 类 `team.*` 事件**未落地**（`core-wire::events::team` 有 DTO 但没有发射方，bootstrap 没有 `EventMapping`，`core-openapi::v2::team` 没有路由注册）；Task 侧 `TaskService` 未落地。本节其余内容描述的是落地后的目标形态。

**Team 侧已落地**（`AgentTeam` 端口 13 方法、六层内部 trait、四个工具、档案/邮箱持久化）；**Task 侧未落地**（`TaskService` 由 `TaskRuntimePort` + `DisabledTaskRuntime` 占位）。不可用时的降级规则：Task 不可用 → 成员工作轮照常后台推进（`MemberLedger` 记账），只是不登记任务、不产出任务通知；团队本身不依赖 Task 即可运行，成员结果取自会话转录与成员台账。

本节分四部分：

| 小节 | 内容 | 契约来源 | 状态 |
|---|---|---|---|
| §1 | 内部 trait（crate 内部端口，六层） | 本设计（无 wire 类型） | ✅ 已落地 |
| §2 | 对外 API（5 个 REST，`/api/v2` 前缀） | `core-openapi::v2::team` + `core-wire` | 🟡 契约已存在，⛔ 无实现 |
| §3 | SSE 事件（13 类） | `core-wire::events::team` | 🟡 契约已存在，⛔ 无发射方 |
| §4 | 与 SSE/HTTP 的对应关系（取代原独立控制通道小节） | — | — |

### 1. 内部 trait 契约（六层）

> 六层都是 **crate 内部端口**，不发布服务槽；跨插件可见的面只有 `AgentTeam`（经 `AgentCoordinationService` 发布，签名见 §2.2）。所有方法返回 `BoxFuture<'a, Result<T, AgentCoordinationError>>`（对象安全），标识一律 `core_contracts::SessionId`/`AgentId`；上游只有服务槽，不使用 `lookup_service`/`try_service`/`peek_service`。

| 层 | 端口 | 实际方法签名 | 上游 |
|---|---|---|---|
| 档案 | `TeamArchive` | `load(team_name) -> TeamManifest`、`list() -> Vec<TeamManifest>`、`scan() -> Vec<TeamScanEntry>`（默认实现转 `list`）、`save(manifest, expected_revision) -> TeamManifest`、`delete(team_name)` | `FileSystemService`（原子写/读）；`TeamPaths::ensure_team_dir` 建目录 |
| 邮箱 | `Mailbox` | `append(team_name, recipient, sender, NewMailboxEntry) -> u64`、`pending(team_name, recipient_session, recipient, limit) -> Vec<MailboxEntry>`、`mark_read(team_name, recipient_session, recipient, sender, seq)` | `StorageService::append_jsonl` + `FileSystemService::list_dir` + `SessionMetaService`（收件人游标） |
| 身份 | `IdentityResolver` | `resolve(session_id) -> Option<Identity>`、`bind(session_id, MembershipPointer)`、`unbind(session_id)` | `SessionMetaService`（六键指针）+ `TeamArchive` |
| 位置 | `LocationAdapter` | `resolve_location(requested: RuntimeLocation, state: &TeamSessionState) -> Result<RuntimeBackend, AgentCoordinationError>`（**同步**：纯本地判定，无 future、无 I/O） | 无 |
| 生命周期 | `MemberLifecycle` | `spawn(SpawnMember) -> MemberInfo`、`mark_idle(team_name, member_name, round_summary)`、`mark_status(team_name, member_name, status: MemberStatus)`、`running_rounds(team_name, member_name) -> u32`、`wake_leader(leader_session, leader_options: AgentOptions, wake_prompt: &str) -> bool` | `SessionService`、`AgentRuntimeService`、`TeamArchive`、`Mailbox`、`MemberLedger` |
| 审批 | `ApprovalBridge` | `resolve_ask_identity(session_id, agent_id) -> AskIdentity`、`reply_ask(request_id, choice: ApprovalChoice)` | `IdentityResolver` + **`ApprovalReplyPort`** |

> **`ApprovalBridge` 的上游改口径**：原稿写上游是 `PermissionApprovalService`（`permission-approval` 插件）。
> 该插件 crate **不可依赖**（跨插件生产依赖被 `check_plugin_boundaries.py` 禁止），因此契约 crate 只声明一个最小端口
> `ApprovalReplyPort::reply(request_id, choice)` + `ApprovalChoice::{Once, Always, Reject}` + `ApprovalReplyError`；
> 宿主把 `permission-approval` 适配到它，缺席时注入 `UnavailableApprovalReply`（一切答复按 `ApprovalUnavailable` 拒绝）。
> `reply_ask` 只做**一次转交**：不重试、不补默认值、不根据历史答复改写选择；`ApprovalReplyError` 是
> `#[non_exhaustive]`，`NotFound`/`Conflict`/`InvalidInput` 都收敛为固定说明的 `Internal`。

> **成员工作轮与任务登记**：成员派生时经 `TaskRuntimePort::register(TaskRegistration { kind: LocalAgent, .. })`
> 登记任务（Task 不可用则不登记，`MemberInfo::task_id` 为 `None`），随后 `mark_running`；停止经
> `TaskRuntimePort::stop(task_id, CancelOrigin)`。**成员状态与 Task 执行状态独立**：成员状态只有
> `running`/`idle`/`shutdown_requested`，Task 状态是 `Pending → Running → Completed | Failed | Stopped`；
> settle 后成员转 `Idle`，而该成员的 Task 可能仍是 `Running`。`task.subagent_idle` 由 Task 在并发计数归零时发出。

### 2. 对外 API 接口设计（5 个 REST）

| 项 | 值 |
|---|---|
| 契约模块 | `core-openapi::v2::team`（5 个接口）；请求/响应类型来自 `core-wire` |
| 路径前缀 | 本文统一写 `/api/v2/...`；**宿主同时挂 `/api/v1/...`**，同一组 handler、同一错误信封，两版行为一致 |
| 实现归属 | 由 Collaboration 插件（包 `agent-collaboration`）在 apply 阶段注册：`HttpServerService::registrar()` 取到 `HttpRegistrar`，再逐个 `HttpRegistrar::register(ctx, Method::GET, "/api/v2/team", handler)`（路径支持 Axum 风格捕获，入参用 `plugin_http::{Path, Query, Json}`）。**Task/Team 契约已合入设计（合并设计 §2.6），代码待落地**：Collaboration 包未创建，也没有任何路由注册 |
| 鉴权 | 宿主/server 统一承担，插件只做资源级校验。合并设计 §2.6 给出的路由授权范围：`GET /team` → `sessions:read`；`POST .../shutdown`、`DELETE .../members/{memberName}` → `sessions:write`；`PUT .../members/modes` → `team:write`；`POST .../messages` → **限 internal** |
| 错误信封 | `plugin-http` 的 `ApiError`：`{"error":{"code":<ApiErrorCode>,"error_code":<reason>,"message":…,"details":{…}}}`。`code` 是固定枚举（`invalid_request` / `not_found` / `server_error` 等，状态码组合受 `allows_status` 约束）；`error_code` 由 `with_error_code` 显式给出，否则按路径域名推导（`/api/v2/team/...` → `team.<code>`） |
| 错误码写法 | 下表的"语义码"是本设计的稳定标签。`plugin-http` 内**没有同名大写枚举变体**，落地时按 `ApiErrorCode` + `error_code` 两层表达。**不使用** 409 `ALREADY_REQUESTED`、`NOT_RUNNING` 这类码：契约没有 |

#### 2.1 `team.list` —— 查询团队列表

| 属性 | 值 |
|---|---|
| API 名称 | 查询团队列表 |
| 契约 id | `team.list` |
| Method + Path | `GET /api/v2/team`（v1：`GET /api/v1/team`） |
| 入参 | 无 |
| 出参 | `TeamSummary[]` —— **裸数组**，不是 `{ teams: [...] }` 包一层 |
| 调用方 | SDK 客户端 / TUI |
| 实现归属 | Collaboration 插件（`agent-collaboration`）用 `HttpRegistrar::register(ctx, Method::GET, "/api/v2/team", handler)` 注册；**契约已合入设计，代码待落地**（当前无实现） |
| 备注 | 数量字段是 **f64**；`memberCount` **不含 team-lead**；**结构里没有 `leader` 字段**（旧稿的 `leader` 是自造字段，已删除） |

出参示例：

```json
[
  { "name": "refactor-team", "memberCount": 3.0, "runningCount": 2.0, "idleCount": 1.0 }
]
```

`TeamSummary` 字段：

| 字段 | 类型 | 必填 | 取值范围 | 含义 |
|---|---|:---:|---|---|
| `name` | string | 是 | 团队名 | 团队标识（即 `{config_home}/teams/` 下的目录名） |
| `memberCount` | number（f64） | 是 | ≥ 0 | 成员总数，**不含 team-lead** |
| `runningCount` | number（f64） | 是 | ≥ 0 | 有活动 Run 的成员数 |
| `idleCount` | number（f64） | 是 | ≥ 0 | 无活动 Run 的成员数 |

错误码：

| HTTP | 语义码 | `ApiErrorCode`（wire） | `error_code` | 触发条件 |
|:---:|---|---|---|---|
| 500 | INTERNAL | `ServerError`（`server_error`） | `team.server_error` / `server.error` | 团队目录不可读、档案解析失败等 |

备注：

- 契约**没有会话维度参数**（无 `sessionID`、无 query），因此返回宿主可见的全部团队；"按会话取团队"若要对外需先改 `core-openapi`（**待落地**）。
- 语义码只列 500：该接口无入参，不存在 400；没有团队时返回 `[]`，不是 404。

#### 2.2 `team.set_member_modes` —— 批量设定成员权限模式

| 属性 | 值 |
|---|---|
| API 名称 | 批量设定成员权限模式 |
| 契约 id | `team.set_member_modes` |
| Method + Path | `PUT /api/v2/team/{teamName}/members/modes`（v1 同构） |
| 入参 | body `{ changes: [ { memberName, mode } ] }` |
| 出参 | `{ success, team_name, updated_count, changes: [ { member_name, mode } ] }` |
| 调用方 | SDK 客户端 / TUI |
| 实现归属 | Collaboration 插件用 `HttpRegistrar::register(ctx, Method::PUT, "/api/v2/team/{teamName}/members/modes", handler)` 注册；**契约已合入设计，代码待落地**（当前无实现） |
| 备注 | **入参 camelCase、出参 snake_case**——这是契约原样，不要"统一风格"。契约没有逐项错误字段，因此只能整批成功或整批失败 |

入参字段：

| 字段 | 类型 | 必填 | 取值范围 | 含义 |
|---|---|:---:|---|---|
| `teamName` | string（path） | 是 | 团队名 | 路径参数 |
| `changes` | array（body） | 是 | 非空 | 要变更的成员与目标档位 |
| `changes[].memberName` | string（body） | 是 | 名册内成员名 | 目标成员 |
| `changes[].mode` | string（body） | 是 | 六档之一 | 目标权限模式 |

入参示例：

```json
{
  "changes": [
    { "memberName": "researcher", "mode": "acceptEdits" },
    { "memberName": "coder", "mode": "plan" }
  ]
}
```

`mode` 六档（`PermissionMode`，serde camelCase；id 字符串与枚举一一对应）：

| 取值 | 枚举 | 对 `Ask` 的处理 |
|---|---|---|
| `default` | `PermissionMode::Default` | 保持 `Ask`，逐次询问 |
| `plan` | `PermissionMode::Plan` | 只读放行，写操作拒绝 |
| `acceptEdits` | `PermissionMode::AcceptEdits` | 工作目录内的非只读操作放行 |
| `bypassPermissions` | `PermissionMode::BypassPermissions` | 放行（受 `CODEAGENT_DISABLE_BYPASS_PERMISSIONS_MODE` 约束） |
| `dontAsk` | `PermissionMode::DontAsk` | 拒绝 |
| `auto` | `PermissionMode::Auto` | 走分类器，`AutoClassify::{Allow, Deny, Ask}` |

出参示例：

```json
{
  "success": true,
  "team_name": "refactor-team",
  "updated_count": 2.0,
  "changes": [
    { "member_name": "researcher", "mode": "acceptEdits" },
    { "member_name": "coder", "mode": "plan" }
  ]
}
```

出参字段：

| 字段 | 类型 | 必填 | 取值范围 | 含义 |
|---|---|:---:|---|---|
| `success` | bool | 是 | `true` | 整体结果；失败一律走错误信封 |
| `team_name` | string | 是 | 团队名 | 回显团队 |
| `updated_count` | number（f64） | 是 | ≥ 0 | **实际发生档位变更**的成员数（同档重复不计） |
| `changes` | array | 是 | `[{member_name, mode}]` | 逐项回执，按 `member_name` 与入参 `changes` 对应（顺序保证**待落地**，契约未声明） |
| `changes[].member_name` | string | 是 | 成员名 | 回显成员名 |
| `changes[].mode` | string | 是 | 六档之一 | 回显生效后的档位 |

错误码：

| HTTP | 语义码 | `ApiErrorCode`（wire） | `error_code` | 触发条件 |
|:---:|---|---|---|---|
| 400 | INVALID_INPUT | `InvalidRequest`（`invalid_request`） | `team.invalid_request` | `changes` 为空、`mode` 不在六档、`memberName` 为空 |
| 404 | TEAM_NOT_FOUND | `NotFound`（`not_found`） | `team.not_found` | `teamName` 不存在 |
| 404 | SESSION_NOT_FOUND | `NotFound`（`not_found`） | `team.not_found` | 成员会话已不存在（细分 reason **待落地**：契约只用 404 一类） |
| 500 | INTERNAL | `ServerError`（`server_error`） | `team.server_error` | session-meta 写入失败等 |

备注：

- 落点：`SessionPermissionModeSwitchService::set_session_permission_mode(ModeSelection)`，持久化到 session-meta `(plugin_name="codeagent.permission", name="permission_mode")`；写要求会话 Active，否则 `MetaError::NotActive`。
- 变更成功 emit `team.member.mode.changed`（`previous_mode` / `current_mode` / `changed_by`）。
- 整批语义（合并设计 §2.3.3 "批量权限变更先校验全部成员和 6 个模式，单档案版本原子提交并发相应变更事件"）：先校验全部 `memberName` 与六档，任一不在册或档位非法即整批失败；REST 契约没有逐项错误字段，部分成功无法表达（若要支持需先补契约，**待落地**）。
- 提交按单个团队档案 `revision` 原子完成，成功后才发 `team.member.mode.changed`。

#### 2.3 `team.member.shutdown` —— 请求成员退出

| 属性 | 值 |
|---|---|
| API 名称 | 请求成员退出 |
| 契约 id | `team.member.shutdown` |
| Method + Path | `POST /api/v2/team/{teamName}/members/{memberName}/shutdown`（v1 同构） |
| 入参 | 只有 path：`teamName`、`memberName` |
| 出参 | `{ team_name, member_name, status }` |
| 调用方 | SDK 客户端 / TUI |
| 实现归属 | Collaboration 插件用 `HttpRegistrar::register(ctx, Method::POST, "/api/v2/team/{teamName}/members/{memberName}/shutdown", handler)` 注册；**契约已合入设计，代码待落地**（当前无实现） |
| 备注 | "已请求退出" ≠ "已退出"；出参**只有** `team_name` / `member_name` / `status` 三个字段——旧稿的 `result`（含"已终止/未终止"两取值）、`reason`、`memberName` 都不在契约里，`member_name` 是 snake_case |

出参示例：

```json
{ "team_name": "refactor-team", "member_name": "researcher", "status": "shutdown_requested" }
```

出参字段：

| 字段 | 类型 | 必填 | 取值范围 | 含义 |
|---|---|:---:|---|---|
| `team_name` | string | 是 | 团队名 | 回显团队 |
| `member_name` | string | 是 | 成员名 | 回显被请求退出的成员 |
| `status` | string | 是 | `running` / `idle` / `shutdown_requested` | 与 `team.member.status.changed` 的 `member_status` 同域；本接口成功返回 `shutdown_requested` |

错误码：

| HTTP | 语义码 | `ApiErrorCode`（wire） | `error_code` | 触发条件 |
|:---:|---|---|---|---|
| 404 | TEAM_NOT_FOUND | `NotFound`（`not_found`） | `team.not_found` | `teamName` 不存在 |
| 404 | SESSION_NOT_FOUND | `NotFound`（`not_found`） | `team.not_found` | 成员会话不存在 |
| 500 | INTERNAL | `ServerError`（`server_error`） | `team.server_error` | 消息箱写入失败等 |

备注：

- 流程：`AgentTeam::shutdown_member` 经 `Mailbox::append` 投递 `close_request` 消息 → 成员模型决策（可拒绝并说明）→ 接受后等当前操作返回（`wait_submission`）→ `abort` → `dispose` → `TaskService::stop(ctx, TaskId, CancelOrigin)`。
- 重复请求返回同一个 `status`（幂等），**不报冲突**：契约没有 409。
- 出参 `status` 的语义就是"已登记的成员状态值"，不代表成员已经结束运行；成员状态与 Task 执行状态互相独立。

#### 2.4 `team.member.terminate` —— 强制终止成员

| 属性 | 值 |
|---|---|
| API 名称 | 强制终止成员 |
| 契约 id | `team.member.terminate` |
| Method + Path | `DELETE /api/v2/team/{teamName}/members/{memberName}`（v1 同构） |
| 入参 | 只有 path：`teamName`、`memberName` |
| 出参 | `{ team_name, member_name, status }`（与 2.3 **同结构**） |
| 调用方 | SDK 客户端 / TUI |
| 实现归属 | Collaboration 插件用 `HttpRegistrar::register(ctx, Method::DELETE, "/api/v2/team/{teamName}/members/{memberName}", handler)` 注册；**契约已合入设计，代码待落地**（当前无实现） |
| 备注 | 出参只有 `team_name` / `member_name` / `status` 三个字段（与 2.3 同结构，没有 `result` / `reason`）；收敛要三处一致（名册、session-meta 成员指针、`TaskRecord`），最后 emit `team.member.terminated` |

出参示例：

```json
{ "team_name": "refactor-team", "member_name": "researcher", "status": "terminated" }
```

出参字段：

| 字段 | 类型 | 必填 | 取值范围 | 含义 |
|---|---|:---:|---|---|
| `team_name` | string | 是 | 团队名 | 回显团队 |
| `member_name` | string | 是 | 成员名 | 回显被终止的成员 |
| `status` | string | 是 | **待落地** | 契约只声明 `String`，未给枚举；实现须在补 schema 时定死取值（示例中的 `terminated` 只是示意） |

错误码：

| HTTP | 语义码 | `ApiErrorCode`（wire） | `error_code` | 触发条件 |
|:---:|---|---|---|---|
| 404 | TEAM_NOT_FOUND | `NotFound`（`not_found`） | `team.not_found` | `teamName` 不存在 |
| 404 | SESSION_NOT_FOUND | `NotFound`（`not_found`） | `team.not_found` | 成员会话已被 dispose，无法收敛 |
| 500 | INTERNAL | `ServerError`（`server_error`） | `team.server_error` | abort/dispose 失败、档案写入失败等 |

备注：

- 顺序固定：`abort(member_session)` → `dispose(member_session)` → `TaskService::stop(ctx, TaskId, CancelOrigin)` → 名册 / session-meta 指针 / `TaskRecord` 三处收敛 → emit `team.member.terminated`。存在待解绑任务时返回部分收尾状态，不宣称所有动作都已完成。
- 对已经完全停止的成员重复终止：契约未定义，建议按幂等返回同一 `{team_name, member_name, status}`，不返回 409（**待落地**确认）。
- `abort` 是 Run 级：只中断活动 Run，不回收实例；实例回收必须显式 `dispose`。成员执行生命周期可以跨多个工作轮次（每次工作轮 = 一次 `run_agent` + `wait_submission`），工作轮结束只把成员置 `idle`，不结束执行生命周期。

#### 2.5 `team.sendMessage` —— 向成员发消息

| 属性 | 值 |
|---|---|
| API 名称 | 向成员发消息 |
| 契约 id | `team.sendMessage` |
| Method + Path | `POST /api/v2/team/{teamName}/messages`（v1 同构） |
| 入参 | body `{ recipientName, message, senderName? }` |
| 出参 | `{ success, recipientName }`，其中 `success` 是 `LiteralBool<true>` |
| 调用方 | SDK 客户端 / TUI |
| 实现归属 | Collaboration 插件用 `HttpRegistrar::register(ctx, Method::POST, "/api/v2/team/{teamName}/messages", handler)` 注册；**契约已合入设计，代码待落地**（当前无实现） |
| 备注 | 契约只支持**单发单个收件人**；没有"全体"广播，也没有 `summary` 必填要求（旧稿两项均已删除） |

入参字段：

| 字段 | 类型 | 必填 | 取值范围 | 含义 |
|---|---|:---:|---|---|
| `teamName` | string（path） | 是 | 团队名 | 路径参数 |
| `recipientName` | string（body） | 是 | 名册内成员名 | 收件成员 |
| `message` | string（body） | 是 | 自由文本 | 消息正文 |
| `senderName` | string（body） | 否 | 默认 `"user"` | 发送者标识；界面/宿主发起时保持默认 |

该请求类型**允许附加属性**（不做未知字段拒绝），附加属性原样透传；响应用 `LiteralBool<true>` 表示成功，因此**不存在 `success: false` 的响应**——失败一律走错误信封。

入参示例：

```json
{ "recipientName": "researcher", "message": "请审查 src/auth 模块的安全性", "senderName": "user" }
```

出参示例：

```json
{ "success": true, "recipientName": "researcher" }
```

出参字段：

| 字段 | 类型 | 必填 | 取值范围 | 含义 |
|---|---|:---:|---|---|
| `success` | bool（`LiteralBool<true>`） | 是 | 只能是 `true` | 投递成功标记 |
| `recipientName` | string | 是 | 成员名 | 回显收件人 |

错误码：

| HTTP | 语义码 | `ApiErrorCode`（wire） | `error_code` | 触发条件 |
|:---:|---|---|---|---|
| 400 | INVALID_INPUT | `InvalidRequest`（`invalid_request`） | `team.invalid_request` | `recipientName` 或 `message` 为空 |
| 404 | TEAM_NOT_FOUND | `NotFound`（`not_found`） | `team.not_found` | `teamName` 不存在，或收件人不在册（契约只有 404 一类，细分 reason **待落地**） |
| 500 | INTERNAL | `ServerError`（`server_error`） | `team.server_error` | 消息箱写入失败 |

备注：

- 写入路径：`Mailbox::append(team_name, recipient, sender, message)`，每 (发送者, 收件人) 一个文件、单写者，写入由 `FileStore::write_text` 保证原子替换。
- 投递成功 emit `team.inbox.message`（`team_name` / `recipient_name` / `sender_name` / `message_text` / `timestamp`）。

#### 2.6 没有 REST 契约的团队操作

下面五个操作**不对外提供 REST**，只经模型面工具或 crate 内部端口（`AgentTeam`）调用：

| 操作 | 现有入口 | 为什么没有 REST |
|---|---|---|
| `create_team` | `TeamCreate` 工具（`ToolDefinition(name="TeamCreate")`（执行体在定义内） → `AgentTeam::create_team`） | 建团队绑定 leader 的当前会话与 cwd，本身就是一次工具调用；REST 契约没有 leader 会话参数，补参数等于改 `core-openapi` |
| `disband_team` | `TeamDelete` 工具 → `AgentTeam::disband_team` | 解散要逐成员收敛（最多等 10 秒、每 500 毫秒检查，仍有活跃成员则返回名单），是长动作；REST 契约没有进度/等待语义，同步返回会挂住连接 |
| `list_teams` | `AgentTeam::list_teams`（`GET /api/v2/team` 只投影摘要） | 界面只需要 `name`/`memberCount`/`runningCount`/`idleCount`；完整档案含允许路径、worktree、订阅、先出计划等内部字段，不对外 |
| `create_member` | `Agent` / `SendMessage` 工具带团队参数 → 执行绑定分流到 `AgentTeam::create_member` | 建成员绑定 leader 会话与 cwd，还要登记 `TaskRecord`；REST 契约没有 leader 会话参数 |
| `get_member_detail` | 内部 trait `AgentTeam::get_member_detail`（模型面查询） | `core-wire` 里没有成员明细 DTO；要对内暴露必须先补 `core-wire` 再补 `core-openapi`（**待落地**） |

模型面入口走 `ToolDefinition`（执行体在定义内），界面入口走 5 个 REST，两者共享同一个内部 `AgentTeam` 实现，不复制业务逻辑。

### 3. SSE 事件设计（13 类）

**实现状态**：🟡 契约已在 `core-wire::events::team` 定义，⛔ 没有发射方、bootstrap 里没有 `EventMapping`；SSE 路由白名单只登记了其中 4 个。

通用约定：

- 所有事件结构都带 `#[serde(deny_unknown_fields)]`。
- 字段名 **snake_case**；**会话 ID 是唯一例外**：字段名是 `sessionID`（v1 出口兼容契约的历史写法），不得"顺手统一"成 `session_id`。
- 标 `required` 的字段在 schema 里必填、但可以省略（类型是 `Option<T>` + `present` 标注）——客户端必须能接受"缺这个键"。
- 事件名不能统一分隔符：`team.permission_request` 用**下划线**，`team.sandbox.permission.request` 用**点号**，照抄。

#### 3.1 事件总览与发射点

| 事件 | 应发射的团队动作（待落地） | `EventMapping` | SSE 白名单 |
|---|---|:---:|:---:|
| `team.member.mode.changed` | `set_member_modes` 按档案 `revision` 原子提交后（逐项）；成员初始档位上报 | ⛔ 无 | ✅ 已登记 |
| `team.member.status.changed` | 成员工作轮起止（`run_agent` 受理 / `wait_submission` 返回 → `idle`）、收到 `close_request`、回到运行态 | ⛔ 无 | ✅ 已登记 |
| `team.member.terminated` | `terminate_member` 收敛完成；`disband_team` 中逐个成员收敛后 | ⛔ 无 | ✅ 已登记 |
| `team.deleted` | `disband_team` 完成（目录与 session-meta 指针已删） | ⛔ 无 | ✅ 已登记 |
| `team.inbox.message` | `send_message` 投递成功（含 `close_request`、计划审批请求等结构化消息） | ⛔ 无 | ⛔ 缺 |
| `team.permission_request` | `ApprovalBridge::resolve_ask_identity` 成功、ask 建立时 | ⛔ 无 | ⛔ 缺 |
| `team.permission_response` | leader 答复落定（审批侧 `ReplyAsk` 生效） | ⛔ 无 | ⛔ 缺 |
| `team.plan_approval_request` | 计划模式成员提交计划 | ⛔ 无 | ⛔ 缺 |
| `team.plan_approval_response` | leader 批准/拒绝计划 | ⛔ 无 | ⛔ 缺 |
| `team.permission_update` | "始终允许"效果处理器（`settings_rule_grant` / `mode_grant`）应用后 | ⛔ 无 | ⛔ 缺 |
| `team.mode_set_request` | leader 下发切档请求（模型面/界面） | ⛔ 无 | ⛔ 缺 |
| `team.sandbox.permission.request` | 成员沙箱拦截非允许主机（该拦截能力**当前无实现**，⛔ 待落地） | ⛔ 无 | ⛔ 缺 |
| `team.sandbox.permission.response` | 答复沙箱主机询问（同上，⛔ 待落地） | ⛔ 无 | ⛔ 缺 |

#### 3.2 事件 properties 字段定义

**—— 成员类（4 类）——**

`team.member.mode.changed`：

| 字段 | 类型 | 必填 | 含义 |
|---|---|:---:|---|
| `sessionID` | `Option<String>` | required（可缺省） | 会话 ID（驼峰例外） |
| `team_name` | `String` | 是 | 团队名 |
| `member_name` | `String` | 是 | 成员名 |
| `member_agent_id` | `Option<String>` | required（可缺省） | 成员 agent id |
| `previous_mode` | `Option<String>` | required（可缺省） | 变更前档位（无历史时缺省，结构上没有"旧值=空串"的写法） |
| `current_mode` | `String` | 是 | 变更后档位 |
| `changed_by` | `String` | 是 | 变更发起方 |

`team.member.status.changed`：

| 字段 | 类型 | 必填 | 含义 |
|---|---|:---:|---|
| `sessionID` | `Option<String>` | required（可缺省） | 会话 ID |
| `team_name` | `String` | 是 | 团队名 |
| `member_name` | `String` | 是 | 成员名 |
| `member_status` | `enum {running, idle, shutdown_requested}` | 是 | 变更后的成员状态（**只有一档状态字段，没有变更前后双字段**） |
| `member_agent_id` | `Option<String>` | required（可缺省） | 成员 agent id |

`team.member.terminated`：

| 字段 | 类型 | 必填 | 含义 |
|---|---|:---:|---|
| `sessionID` | `Option<String>` | required（可缺省） | 会话 ID |
| `team_name` | `String` | 是 | 团队名 |
| `member_name` | `String` | 是 | 成员名 |
| `reason` | `String` | 是 | 退出原因；契约只声明自由字符串，取值约定属实现约定（**待落地**） |

`team.deleted`：

| 字段 | 类型 | 必填 | 含义 |
|---|---|:---:|---|
| `sessionID` | `Option<String>` | required（可缺省） | 会话 ID |
| `team_name` | `Option<String>` | required（可缺省） | 团队名（解散后已无档案，故可缺省） |

**—— 协作类（7 类）——**

`team.inbox.message`：

| 字段 | 类型 | 必填 | 含义 |
|---|---|:---:|---|
| `team_name` | `String` | 是 | 团队名 |
| `recipient_name` | `String` | 是 | 收件人 |
| `sender_name` | `String` | 是 | 发送者 |
| `message_text` | `String` | 是 | 消息正文 |
| `timestamp` | `String` | 是 | 时间戳（字符串，不是数值） |

`team.permission_request`：

| 字段 | 类型 | 必填 | 含义 |
|---|---|:---:|---|
| `team_name` | `String` | 是 | 团队名 |
| `agent_id` | `String` | 是 | 发起询问的成员 agent id |
| `request_id` | `String` | 是 | 审批请求 id（与 `permission.asked` 的 `requestID` 对应） |
| `tool_name` | `String` | 是 | 工具名 |
| `tool_use_id` | `String` | 是 | 工具调用 id |
| `worker_name` | `Option<String>` | required（可缺省） | 成员名 |
| `worker_color` | `Option<String>` | required（可缺省） | 成员识别色 |
| `description` | `Option<String>` | required（可缺省） | 询问说明 |
| `input` | `Option<Map<String, Value>>` | required（可缺省） | 工具入参 |

`team.permission_response`：

| 字段 | 类型 | 必填 | 含义 |
|---|---|:---:|---|
| `team_name` | `String` | 是 | 团队名 |
| `agent_id` | `String` | 是 | 被答复的成员 agent id |
| `request_id` | `String` | 是 | 审批请求 id |
| `decision` | `String` | 是 | 答复结果（与 `ReplyChoice::{Once, Always, Reject}` 对应，取值映射**待落地**） |

`team.plan_approval_request`：

| 字段 | 类型 | 必填 | 含义 |
|---|---|:---:|---|
| `team_name` | `String` | 是 | 团队名 |
| `from` | `String` | 是 | 发起方（字段名就是 `from`） |
| `request_id` | `String` | 是 | 计划审批请求 id |
| `plan_content` | `String` | 是 | 计划内容 |

`team.plan_approval_response`：

| 字段 | 类型 | 必填 | 含义 |
|---|---|:---:|---|
| `team_name` | `String` | 是 | 团队名 |
| `from` | `String` | 是 | 发起方 |
| `request_id` | `String` | 是 | 计划审批请求 id |
| `approved` | `bool` | 是 | 是否批准 |

`team.permission_update`：

| 字段 | 类型 | 必填 | 含义 |
|---|---|:---:|---|
| `team_name` | `String` | 是 | 团队名 |
| `tool_name` | `String` | 是 | 规则作用的工具名 |
| `rules` | `Map<String, Value>` | 是 | 规则内容（**对象，不是数组**） |
| `behavior` | `String` | 是 | 规则行为 |

`team.mode_set_request`：

| 字段 | 类型 | 必填 | 含义 |
|---|---|:---:|---|
| `team_name` | `String` | 是 | 团队名 |
| `mode` | `String` | 是 | 请求切换到的档位（六档之一） |

**—— 执行环境类（2 类）——**

`team.sandbox.permission.request`：

| 字段 | 类型 | 必填 | 含义 |
|---|---|:---:|---|
| `request_id` | `String` | 是 | 询问 id |
| `worker_id` | `String` | 是 | 成员 id（字段名是 `worker_id`，不是 `agent_id`） |
| `worker_name` | `String` | 是 | 成员名（**必填，非 Option**） |
| `worker_color` | `Option<String>` | required（可缺省） | 成员识别色 |
| `host` | `String` | 是 | 请求访问的主机 |
| `sessionID` | `String` | 是 | 会话 ID（此处**必填**，与其它事件的 `Option` 不同） |
| `created_at` | `f64` | 是 | 创建时间（数值，不是字符串） |

`team.sandbox.permission.response`：

| 字段 | 类型 | 必填 | 含义 |
|---|---|:---:|---|
| `request_id` | `String` | 是 | 询问 id |
| `host` | `String` | 是 | 主机 |
| `allow` | `bool` | 是 | 是否允许（字段名是 `allow`） |
| `sessionID` | `String` | 是 | 会话 ID（必填） |
| `timestamp` | `String` | 是 | 时间戳（字符串） |

#### 3.3 落地清单

**① 13 个 `EventMapping` 注册（bootstrap `startup.rs`）**：当前 **0 条**。每个事件需要一条映射，把 `PluginRunContext::emit::<E>()` 的载荷映射成 `ServerEvent`（事件名 + `properties` 原样，不改字段名、不改分隔符）。在补齐之前，即使插件 emit 了事件也到不了 SSE。

**② SSE 路由白名单补齐 9 个**：`sdk-integration` 的 `sse_event_bus/routing.rs` 里 `GLOBAL_EVENT_TYPES: [&str; 29]` 目前只登记 4 个 team 事件，缺 9 个：

| 序号 | 待补事件 | 现状 |
|:---:|---|---|
| 1 | `team.inbox.message` | ⛔ 未登记 |
| 2 | `team.permission_request` | ⛔ 未登记 |
| 3 | `team.permission_response` | ⛔ 未登记 |
| 4 | `team.plan_approval_request` | ⛔ 未登记 |
| 5 | `team.plan_approval_response` | ⛔ 未登记 |
| 6 | `team.permission_update` | ⛔ 未登记 |
| 7 | `team.mode_set_request` | ⛔ 未登记 |
| 8 | `team.sandbox.permission.request` | ⛔ 未登记 |
| 9 | `team.sandbox.permission.response` | ⛔ 未登记 |

补齐后数组长度是 `[&str; 38]`，定长数组的长度与上方注释（"20 个 v1 出口兼容全集"那段说明）必须同步改；漏改会编译失败，这一点反而保证了不会被悄悄漏掉。

#### 3.4 事件通用约束

- **先落事实再发事件**：先写 session-meta / 团队档案 / 消息箱，成功后再 emit；同一状态变化只发一次。事件发布失败只记日志，不阻塞主流程。
- **事件丢失靠查询恢复**：界面用 `GET /api/v2/team` 重建团队总览；成员明细没有 REST（见 §2.6），需要补 `core-wire` 才能完整恢复（**待落地**）。
- **新增字段是破坏性变更**：所有事件结构带 `#[serde(deny_unknown_fields)]`，多一个未知字段即解码失败。因此**不能**写"旧客户端忽略未知字段"——加字段、删字段、改类型都必须走版本化（新增事件名，例如 `team.member.mode.changed.v2`，或与 `core-wire` + SDK 同批升版并在 `GLOBAL_EVENT_TYPES` 同时登记新旧两条）。
- 事件名与字段名不得重命名；`sessionID` 的驼峰例外、`team.permission_request` 的下划线、`team.sandbox.permission.request` 的点号都必须照抄。
- 标 `required` 的可缺省字段必须用"键缺失"表达，不能写 `null`。

### 4. 与 SSE/HTTP 的对应关系

原独立控制通道小节整体删除。团队没有独立控制面：模型面控制走工具（`ToolDefinition`，执行体在定义内），宿主/界面控制走 §2 的 5 个 REST，状态推送走 §3 的 13 类事件。原控制能力与 v2 入口的对应关系如下：

| 原能力 | 现在的控制入口 | 对应事件 | 说明 |
|---|---|---|---|
| 发起/查询权限询问 | 审批侧 `permission.asked` + `POST /api/v{1,2}/permission/{requestID}/reply`（团队不复制这条链路） | `team.permission_request` / `team.permission_response` | `ApprovalBridge` 只填身份（`ToolExecuteAskAgent { id, name, color }`）并桥接答复；判定在 `tool.execute.before` 与 `permission-approval` |
| 设定成员权限模式 | `PUT /api/v2/team/{teamName}/members/modes` | `team.member.mode.changed` | 落 `SessionPermissionModeSwitchService` + session-meta |
| 请求成员协商退出 | `POST /api/v2/team/{teamName}/members/{memberName}/shutdown` | `team.member.status.changed` | 出参只有 `{team_name, member_name, status}` |
| 强制终止成员 | `DELETE /api/v2/team/{teamName}/members/{memberName}` | `team.member.terminated` | 出参同为 `{team_name, member_name, status}` |
| 向成员发消息 | `POST /api/v2/team/{teamName}/messages` | `team.inbox.message` | 旧稿的"是否投递成功 + 实际投递目标"两字段出参、`summary` 必填要求、"全体"广播都不在契约里；出参固定 `{success: true, recipientName}` |

结论：

- **没有独立控制通道**：任何控制都必须落在 HTTP 路由（插件用 `HttpRegistrar::register` 注册）或模型面工具上，否则第三方（SDK/TUI/其他宿主）无法调用。
- 团队自身的状态变化只通过 Cordis 事件表达，落 SSE 依赖 bootstrap 的 `EventMapping` 与 `sse_event_bus` 白名单两处同时就位（见 §3.3），缺一处即为 ⛔。

---

## 3.1.6.7 可观测设计

> **实现状态**：✅ 日志已落地（固定一句话 + 属性，不含提示词/模型响应/工具参数/绝对路径）；span 与指标名是设计口径，指标上报通道 observability-service 预留（见第 6 小节）。Task 侧 `TaskService` 未落地，`task.*` 相关指标暂不产生。

### 1. 记录分工

日志、操作记录、指标、审计、返回错误各有专门用途，不得互相替代（仓库《日志最佳实践》第 1 节）：

| 要记录的内容 | 用什么 | 归属 |
|---|---|---|
| 一次团队操作的开始、结束、耗时、结果 | 操作记录（span） | 团队（见第 4 小节） |
| 团队操作的次数、耗时分布、积压量、槽位与配额 | 指标 | 团队；Task 侧指标由 Task 服务提供（见第 5 小节） |
| 审批答复、成员退出、权限模式变更、持久规则变更 | 审计记录 | 宿主审计（团队与审批链只补事件） |
| 调用方需要处理的失败（建队被拒、派生失败、档案损坏） | 返回结构化错误 | 团队，不再另记日志 |
| 任务生命周期、输出截断、投递与恢复 | `task.register` / `task.mode_changed` / `task.finish` / `task.cleanup`、`task.output_truncated` / `task.delivery`、`subagent.recovery` | Task 服务（`TaskService`，`codeagent.execution.task`），团队不重复记录 |
| 成员这一轮工作的进度与终态 | `task.started` / `task.progress` / `task.notification` / `task.subagent_idle` | Task 服务 |
| 成员会话内的轮次与阶段 | `agent-runtime/loop-stage`、`session.state_changed` / `session.idle` / `session.completed` / `session.error` | agent-runtime |

### 2. 观测点与归属（对齐合并设计 §2.7）

| 观测点 | 归属 | 记录内容 |
|---|---|---|
| `task.register`、`task.mode_changed`、`task.finish`、`task.cleanup` | Task 服务 | 任务 ID、代次、类型、前后状态、原因、耗时、配额与资源回收状态；终态只由提交方写；收尾未完成或后端停止失败记 WARN |
| `task.output_truncated`、`task.delivery`、`subagent.recovery` | Task 服务与子代理 | 字节数、目的通道、重试次数与结果、候选分类与接纳错误；限制重复日志频率；配额拒绝与正常取消按业务结果统计 |
| `subagent.dispatch` | 协作插件（子代理） | 请求与规则版本、工作区、能力、执行方式、理由代码、发起人与目标 |
| `team.approval`、`team.member_exit`、`team.mode_change` | 团队 | 同上字段口径；批准、拒绝、持久规则变更进入宿主审计；审批"确认等待时长"与"实际执行时长"分别计量 |
| `team.spawn_member`、`team.liveness`、`team.orphan_cleanup` | 团队 | 派发受理时延与结果、失联阶段与阈值、回收数量与保留期 |

团队**只写后两行**：前两行分别由 Task 服务与子代理写，团队对成员任务不再记录任何任务级日志、不重复发事件、不重复计数——成员任务的可观测性由 Task 服务的 `task.*` 事件与上述观测点承担。

关联字段统一为 `request_id` / `trace_id` / `session_id` / `task_id` / `attempt`，团队与工作流另附 `member_id` / `run_id`。日志中不记录提示词、消息正文、审批参数、密钥、用户脚本或完整工作区路径；默认不记录空闲轮询。指标标签只用有限枚举（如 `phase`、`outcome`、`mode`），不得把 `session_id`、`team_name` 之类高基数标识放进指标标签。

### 3. 日志

规则（按仓库强制约束执行）：

1. 正文是**固定的一句话**，写好后不随意改；变化的值一律放进属性，不拼进正文。
2. 属性与错误原文**不得**包含：密钥/令牌、提示词、模型响应与消息正文、文件内容、工具参数与工具输出、HTTP URI 与请求/响应体、用户名/主机名/邮箱、本机绝对路径与完整工作区路径。需要区分对象时只写内部标识（`session_id`、`team_name`、`member_name`、`request_id`）。
3. 成功路径最多 DEBUG；只有"发生了不该发生的事且程序还能继续"才用 ERROR，"正常运行中的意外且已降级/推迟"用 WARN。
4. 一个诊断事件只记一次，由最了解它的那一层记；下层把错误返回给上层，返回前不再记日志。
5. 循环与重试不逐项记，结束时汇总成一条带计数的记录；不变的状态不按固定间隔反复记（空闲轮询默认不记）。

| 正文（固定一句话） | 级别 | 属性 | 触发 |
|---|---|---|---|
| `team profile unavailable` | ERROR | `team_name`、`error.type`（io 或 corrupt） | 档案读失败；损坏记录不得按"无此团队"处理，原件保留 |
| `team profile write rejected` | WARN | `team_name`、`error.type`（version_conflict） | 版本校验失败，原子替换未提交 |
| `team mailbox append failed` | ERROR | `team_name`、`recipient_name`、`sender_name`、`error.type` | 邮箱追加失败（不写消息正文） |
| `team member dispatch failed` | ERROR | `team_name`、`member_name`、`session_id`、`error.type` | 登记任务或启动成员失败（不含提示词、不含模型响应） |
| `team member liveness judged` | DEBUG | `team_name`、`member_name`、`phase`、`threshold_ms`、`outcome`（alive / dead / deferred） | 阶段化超时判定，仅在判定时记一次 |
| `team orphan cleanup skipped` | WARN | `retention_days`、`error.type` | 回收前置条件不满足或单个团队失败（逐团队失败汇总计数，不逐条刷屏） |
| `team event not routed` | WARN | `event_name`、`error.type` | 事件无 SSE 路由或 `EventMapping` 缺失；不阻塞主流程 |
| `team switch unreadable` | WARN | `error.type`（invalid_value） | 团队开关非法值，回退默认（与 §3.1.6.10 的"告警一次"共用限频） |

审计不落日志：审批答复（单次允许 / 持久同类规则 / 拒绝 / 无答复）与成员退出、权限模式变更由宿主审计记录，团队只发对应事件（`team.member.mode.changed`、`team.member.terminated`）。

### 4. 遥测（span）

span 名已定稿，共六个；均不携带提示词、消息正文、审批参数、密钥、用户脚本或绝对路径。

| span 名 | 覆盖的一次操作 | 关键属性 | 结果属性 |
|---|---|---|---|
| `team.spawn_member` | 一次成员创建：登记 Task（`local_agent`）+ 建子会话 + 启动 | `team_name`、`member_name`、`session_id`、`member_id`、`task_id`、`attempt`、`mode=in-process`、`model`（模型标识，非响应内容） | `outcome`（started / queued / failed）、`latency_ms`（受理时延） |
| `team.approval` | 一次成员高危操作委托 leader 审批（`tool.execute.ask` → `CreateAskRequest` → 答复） | `team_name`、`member_name`、`request_id`、`tool_name`（仅名称）、`policy_revision` | `outcome`（allowed / rejected / cancelled / unavailable）、`wait_ms`、`exec_ms`（分开计量） |
| `team.member_exit` | 一次成员退出（正常退出 / 协商关闭 / 强制终止 / 团队解散） | `team_name`、`member_name`、`task_id`、`cancel_origin` | `outcome`（settled / forced / partial）、`latency_ms` |
| `team.mode_change` | 一次成员权限模式变更（单成员或批量） | `team_name`、`member_name`、`profile_revision` | `outcome`（applied / rejected）、`changed_count` |
| `team.liveness` | 一次阶段化超时判定（`spawning` / `querying` / `tool_running` / `idle` / `terminating` / `crashed`） | `team_name`、`member_name`、`phase`、`threshold_ms` | `outcome`（alive / dead / deferred） |
| `team.orphan_cleanup` | 一次孤儿回收（启动扫描 / 会话退出 / 主动解散三个时机各一次） | `cleaned_count`、`retention_days` | `outcome`（completed / partial）、`latency_ms` |

span 作用域约定：`team.spawn_member` 只包住"受理"阶段，成员后续多轮工作由 Task 服务的任务观测点与 agent-runtime 的 `loop-stage` 分别承担，团队不嵌套长跨度；`team.approval` 结束点固定在答复落定（含无答复降级为拒绝）时，不在等待期间挂起 span。

### 5. 指标

指标名以 `team.` 前缀登记，最终注册名待 observability-service 指标注册表落地后确定（**待落地**）。阈值是告警门限，不是设计目标。

| 指标 | 类型 | 告警阈值 | 说明 |
|---|---|---|---|
| `team.spawn_member.qps` | 计数/速率（10s 聚合） | > 20/s | 疑似成员派发风暴或重试风暴 |
| `team.spawn_member.latency` | 直方图（P50/P99） | P99 > 100ms | 与 §3.1.6.8 的性能承诺同一口径 |
| `team.approval.pending_count` | 瞬时值 | > 50 | 审批堆积，leader 未消费或界面断连 |
| `team.approval.timeout_count` / `timeout_rate` | 计数/比率 | 5 分钟内 > 0；rate > 10% | 无人值守/无人审批，最终按拒绝处理 |
| `team.liveness.timeout_count` | 计数 | 5 分钟内 > 3 | 成员频繁判死，需对照阶段阈值表排查 |
| `team.orphan_cleanup.count` | 计数 | 连续 3 次启动 > 0 | 崩溃残留堆积 |
| `team.profile.write_failure_rate` | 比率 | > 1% | 档案写入失败（版本冲突、权限、磁盘） |
| `team.mailbox.write_failure_rate` | 比率 | > 1% | 邮箱追加失败 |

以下指标**不属于团队**，由 Task 服务提供，团队不重复上报：槽位占用与排队时长（`QuotaReservation`）、通知延迟、终态冲突次数、清理超时、失联阶段分布、输出文件截断次数。

### 6. 上报通道与"不重复上报"

1. **通道**：复用 `tracing` 与宿主请求链路做关联；span 与指标经 observability-service 上报（**预留**）。现状是该插件只提供工具与存储两类遥测后端，没有团队/子代理/Task 的操作类型与指标注册入口；需先在 `observability-service-contracts` 登记 `OperationKind` 与指标名，才能接入本节内容（待落地）。团队不引入独立 APM 客户端，不自行落上报文件。
2. **成员任务的可观测性由 Task 服务承担，团队不重复上报**：任务生命周期、输出截断、投递重试、恢复候选全部落在 `task.register` / `task.mode_changed` / `task.finish` / `task.cleanup`、`task.output_truncated` / `task.delivery`、`subagent.recovery` 与 `task.*` 事件上；团队不另发任务事件、不另记任务日志、不另计成员计数。
3. **团队只发团队语义事件**：13 类 `team.*`（成员模式/状态/终止、团队解散、消息投递、权限与计划审批、规则与模式变更、沙箱权限）经 `context.emit::<E>()` 发出，由 bootstrap 的 `EventMapping` 映射为 SSE。发布失败只记 `team event not routed`（WARN）并继续，不阻塞主流程；事件丢失时界面靠 5 个 REST 查询恢复。
4. **失败不重投**：事件与指标都不是可靠队列，没有本地落盘重投；投递重试语义属于 Task 服务的 outbox 与 SSE 重连，团队不复用。

---

## 3.1.6.8 DFX 设计

> **实现状态**：✅ 团队侧已落地；性能数字是按新实现形态给出的**预算与验收口径**，不是实测结果。

| DFX 维度 | 设计要点 | 实现方式与取舍 |
|---|---|---|
| 性能 | 成员派发热路径 < 100ms | 热路径 = 校验（成员名、初始任务、模型三态、cwd、先出计划、工具范围）→ 档案内存更新 → 任务登记 → 建子会话与启动；不含模型推理。档案落盘是一次 KB 级单文件原子替换，其余预算留给会话创建与实例装配。不做同步网络等待（F-TC 性能规格） |
| 性能 | 团队档案读多写少 | 进程内用 `std::sync::RwLock`：读（名册、识别色、身份反查）走共享读，写（派生、退出、模式变更）走独占写。不引入第三方锁库 |
| 性能 | 档案落盘不排队重试 | 临时文件与目标同目录、刷盘、校验 `revision` 后原子替换；版本冲突时"重读 → 合并 → 重写"一次，仍冲突则返回错误交由调用方决定；读失败或损坏保留原件。不做多次退避重试——单写者语义下长重试只放大延迟 |
| 性能 | 邮箱写入无锁 | 每 (发送者, 收件人) 一个追加式分片（`seq` 单调）、单写者；收件人读游标与消息分片分离（游标只有收件人写），因此两侧都不需要文件锁，追加是顺序 I/O。读取按收件人目录 + 各分片游标增量进行，已读项不再出现 |
| 性能 | 成员创建只做轻量工作 | 同进程成员只做身份、命名、配色（按团队 8 色轮转）、任务登记与初始任务消息；分屏形态本期不做 |
| 性能 | 存活判定不产生额外开销 | 无活动 Run 不轮询；阶段由运行时状态与事件推导（`AgentRuntimeService::status`、`session.*`、`agent-runtime/loop-stage`），每 15 秒更新心跳与迭代进度、按阈值巡检，阈值判定使用单调时钟，只在阶段切换与超时到期时动作 |
| 性能 | 事件发布零阻塞 | Cordis 事件 `context.emit::<E>()` 是 fire-and-forget；发布失败只记 WARN，不阻塞、不重试、不落盘 |
| 可靠性 | panic 不传染调用方 | panic 在 worker 边界收敛为 `AgentError::WorkerFaulted` / `InstanceFaulted`，由团队映射为成员强制终止收尾（名册置终态、`stop(ctx, task_id, cancel_origin)`、发 `team.member.terminated`）；不使用 panic 捕获做兜底，也不使用 `unsafe` |
| 可靠性 | 终态唯一 | 成员任务终态只由提交方写，按 `task_id + attempt + revision` 比较更新；停止与完成并发时只有成功写入的终态能产生事件；取消意图建立后晚到的完成回调不得把同一代次改为成功 |
| 可靠性 | 邮箱不丢消息 | 追加写 + `seq` 单调；收件人不在场时下次工作时读到；读失败与"无新消息"必须区分；解析失败按"读失败"处理，不当作没有新消息（F-TC-09） |
| 可靠性 | 协商关闭不丢工作 | 成员接受关闭请求后不立即中断，等当前操作返回才终止；解散最多等 10 秒（每 500ms 检查），仍有活跃成员时返回名单（F-TC-14） |
| 可靠性 | 强制终止状态收敛 | 确认后端停止后四处一致：名册、上下文附件（`context/attachments`）、工作项绑定与任务、界面投影；存在待解绑任务时给出"部分收尾"状态，不宣称全部完成（F-TC-18） |
| 可靠性 | 孤儿回收不误删 | 只回收"能解析 + 非当前会话 + 无活跃分屏成员 + 超默认 7 天"的档案；无法确认时记录待处理；单个团队失败不影响其它（F-TC-19） |
| 可靠性 | 会话收尾与恢复 | 关闭会话撤销该会话的派发并使迟到结果失效；回退按父会话与分支边界取消；恢复时从档案重建身份、后端、权限与邮箱游标，存活后端先核验再重连（F-TC-19 / UC-TC-11） |
| 可靠性 | 事件丢失可恢复 | 事件不是事实源，档案与任务记录才是；界面可随时用 5 个 REST 接口重建视图（F-TC-21） |
| 安全 | 鉴权不在插件层 | 所有对外接口由 server 路由层统一鉴权，插件不做鉴权也不自建令牌校验 |
| 安全 | 权限判定不自建 | 成员每次工具调用走 `tool.execute.before` waterfall（`Allow` / `Deny` / `Ask`）；`Ask` 由 `permission-approval` 转成 `CreateAskRequest` 回流 leader，成员侧不存在"自动批准"（命令类安全分类器除外）（F-TC-15） |
| 安全 | 强制计划 | 强制计划时只授予规划能力，批准与计划版本绑定，批准后按真实权限模式重新装配 |
| 安全 | "始终允许"不改 leader 权限模式 | 通过 `AlwaysAuthorizationPlan` + 效果处理器（`settings_rule_grant` 写规则、`mode_grant` 切会话模式）实现；个人模式不被成员操作改写（F-TC-15） |
| 安全 | 团队级路径白名单 | 建队时把允许路径写成会话内允许规则；绝对/相对路径按"该目录下全量匹配"展开；成员能力按 leader 模式、路径白名单与团队授权裁剪 |
| 安全 | 身份来源可信 | 身份来自 `AgentOptions.extras`（冻结快照）+ session-meta 指针 + 团队档案；仅在可信宿主已证实会话拥有 leader 绑定时允许兼容补齐缺失身份，明确的未知成员返回身份未解析（F-TC-05） |
| 安全 | 审计留痕 | 单次允许、持久同类规则、拒绝、无答复四类分别记录；成员退出与模式变更由宿主审计记录，团队只发事件 |
| 安全 | 审批答复幂等 | 按请求 ID、发送者、目标与有效期匹配，首个有效答复生效；重复答复返回已有结果，不产生二次授权 |
| 安全 | 写接口不做幂等键 | 4 个写接口（`PUT` 模式、`POST` shutdown、`DELETE` 成员、`POST` 消息）是状态机迁移或追加语义：重复请求返回当前态或"已请求过"；消息允许同内容重复投递，由收件方按 FIFO 消费（F-TC-21） |
| 可维护性 | 服务槽与所有权 | `AgentCoordinationService`（`Service::NAME = "codeagent.agent.coordination"`）在 `src/plugin.rs` 的 `apply` 中 `context.provide`，注销走 `context.defer`；上游只经 `ServiceRef::call` / `call_async` 使用 |
| 可维护性 | 接口命名对齐 | 团队服务方法以契约 crate 的 `AgentTeam` 为准：`create_team` / `disband_team` / `list_teams` / `get_member_detail` / `create_member` / `send_message` / `set_member_modes` / `shutdown_member` / `terminate_member` |
| 可维护性 | 结构化错误 | `thiserror` 派生团队错误枚举，变体映射到 HTTP 三类（找不到 / 参数错误 / 服务端错误）与 `AgentError` 的 `WorkerFaulted` / `InstanceFaulted` / `AgentOptionsConflict` |
| 可维护性 | 测试覆盖与组织 | `tests/plugin.rs` 覆盖生命周期（`prepare` / `inject` / `apply` / 注销）；`tests/contract.rs` 覆盖 `Factory` 与所有权/服务槽代次；`tests/<snake_case>.rs` 覆盖端到端集成（必测场景见 §3.1.6.9 第 4 小节）；单元测试放 `tests/unit/team/<module>/tests.rs`，与 `src/team/<module>/` 同构，需访问私有项时在源模块用 `#[cfg(test)]` + `#[path]` 声明入口；共享夹具放 `tests/support/`、`tests/fixtures/`；`src/` 内不放测试，`python -B scripts/check_test_layout.py` 校验布局 |
| 可维护性 | 覆盖重点 | 档案并发读写与版本冲突、邮箱追加与已读 CAS、身份 `extras` 变更导致的 `AgentOptionsConflict`、阶段化超时与缓冲续命、审批状态机（含无答复降级为拒绝）、孤儿回收四条件、事件发射失败降级、任务终态与停止并发 |
| 可移植性 | 路径统一走文件抽象 | 所有路径经 `FileStore::resolve` / `stat` / `write_text` 处理，不自行拼分隔符、不做 UNC 特判；团队目录 `{config_home}/teams` 已在权限插件的系统白名单内 |
| 可移植性 | 平台分支只有一个 | `cfg(target_os)` 只用于分屏能力探测（tmux / iTerm2，**后置**）；in-process 路径无平台条件编译，Windows/Linux 行为一致 |
| 可移植性 | 依赖版本一致 | 全部依赖走工作区 `workspace = true` 与 `Cargo.lock` 锁定，不自建版本清单、不引入独立工作区 |
| 停机与退役 | 四种终止路径分别验收 | 根会话轮次取消、分支回退、会话关闭、插件退役分别测试；最长清理时间受各后端限制，未回收资源进入持久清单（合并设计 §2.8）；团队残留按单项失败隔离，不因一个团队失败中断整体清理 |

---

## 3.1.6.9 资产兼容

> **实现状态**：✅ Team 侧的持久化/档案/邮箱/身份/生命周期已落地，兼容性结论为实测口径；⛔ 未落地项（13 类事件、5 个 REST、Task 服务集成、fork、分屏、工作副本隔离、附件瀑布 Mapper）的兼容性需在其落地后按第 4 小节的必测场景回归。

本节按"会话持久化 / 文件写入 / 接口规格 / 内部逻辑 / TUI 影响"五个维度逐项核实，**结论按维度分档给出**，不用一句"兼容"概括：`新增（加性）` / `格式微增` / `布局变更` / `契约对齐但无实现` / `行为等价但实现路径不同` / `不适用`。

### 1. 会话持久化兼容 —— **新增（加性）**

| 新增项 | 形态 | 说明 |
|---|---|---|
| 团队档案 | `{config_home}/teams/<teamName>/team.json` | 每团队一个文件，含 `team_id`、名称、描述、创建时间、`leader_id`、leader 会话、允许路径、隐藏页、`revision`、成员表（`TeamManifest`） |
| 成员邮箱 | `{config_home}/teams/<teamName>/mailbox/<recipient>/<sender>.jsonl` + 收件人游标 | 每 (发送者, 收件人) 一个追加式分片，带 `seq`/消息 ID/发送者/时间/正文/摘要/颜色；已读状态在收件人游标（session-meta 或 `_cursor.json`） |
| 会话级指针 | session-meta `(plugin_name="codeagent.team", name="membership")`，值 `{ team_id, team_name, member_id, member_name, color, role }` | 随会话转录恢复，跨进程可读；写要求会话处于 Active（否则 `MetaError::NotActive`） |

成员执行**复用现有会话体系**：每个成员是一个子会话——`create_session(session_id = member_agent_id, parent_session_id = leader_session)`，然后对同一会话 `run_agent`。转录仍落在既有布局 `{session_dir}/subagents/agent-{agent_id}.jsonl`，不新增转录类型；`EntryInput` 是封闭枚举，团队**不得**往转录追加自定义条目，确实需要的字段只能走 `Message.meta`。

旧资产读路径不变：既有 `{config_home}/projects/{sanitize(cwd)}/{session_id}.jsonl` 与既有 session-meta 键不受影响；团队不迁移、不改写旧转录。任务侧元数据存 SQLite（`TaskRecord` / `TaskAttempt`），输出走 `OutputRef`，同样不落在团队目录里。

### 2. 文件写入兼容 —— **格式微增 + 邮箱布局变更**

| 项 | 旧稿 | v2 | 消费方影响 |
|---|---|---|---|
| 档案写入方式 | 直接覆写 | 临时文件与目标同目录、刷盘、校验 `revision` 后原子替换；版本冲突重读-合并-重写一次；读失败或损坏保留原件 | 透明（安全性增强，写到一半中断不再留半截 JSON） |
| 档案字段 | 旧字段集合 | 旧字段名不变；档案级新增 `team_id` / `revision` / `leader_id`，成员级新增 `member_id` / `memberAgentId` / `updatedAt` / `taskId` | 旧读方忽略未知字段即可；新读方容忍缺失字段并取默认值（兼容缺省） |
| `taskId` 是否落盘 | 不落盘（运行时内存字段） | **落盘** | 任务归属已迁到 Task 服务，`TaskRecord` 用 `task_id` 全局唯一编号、`TaskAttempt` 以 `(task_id, attempt)` 为主键；团队档案只存指针，用于跨进程与会话恢复后定位任务。这是与旧稿相反的结论 |
| 邮箱布局 | 每成员一个文件、多写者、加锁 + 重试退避 | 每 (发送者, 收件人) 一个分片、单写者；已读游标由收件人单独维护（CAS），已读项不重新出现 | **不透明**：读方必须改为按收件人目录 + 游标增量读取；旧格式文件的迁移策略**待落地** |
| 消息字段 | 旧字段集合 | 新增 `seq` / `messageId`，协议消息另加 `requestId`（请求关联 ID）/ `expiresAt`（失效时间）；`readAt` 从消息记录移到收件人游标 | 旧读方忽略未知字段；新读方对缺失 `seq` 按到达顺序兼容赋值 |
| 写入失败处理 | 有限次重试 + 退避 | 单写者下不重试；失败即返回结构化错误并记 `team mailbox append failed` | 调用方需处理失败返回 |

### 3. 接口规格兼容 —— **URL/Method 一致、字段以 core-wire 为准、当前无实现**

| 项 | 结论 |
|---|---|
| 5 个 REST | URL 与 Method 与 `core-openapi::v2::team` **一致（已核对）**：`GET /team`、`PUT /team/{teamName}/members/modes`、`POST /team/{teamName}/members/{memberName}/shutdown`、`DELETE /team/{teamName}/members/{memberName}`、`POST /team/{teamName}/messages`。**字段一律以 `core-wire` 为准**——旧稿字段有误，已按 `core-wire` 校正，例如 `GET /team` 返回**裸数组**、数量字段是 f64、`memberCount` 不含 team-lead 且**没有** leader 字段；`PUT modes` 返回 `updated_count`；`POST messages` 入参 `senderName` 默认 `"user"` |
| 13 类 SSE 事件 | 事件名与 `core-wire::events::team` **一致**，payload 字段已按 `core-wire` 校正：会话 ID 字段是 `sessionID`（命名例外），标"required"的字段在 schema 中必填但类型为 `Option` + `present`；`team.permission_request` 用下划线、`team.sandbox.permission.request` 用点号 |
| 内部服务方法 | 以契约 crate 的 `AgentTeam`（13 方法）为准：`create_team` / `disband_team` / `create_member` / `send_message` / `shutdown_member` / `terminate_member` / `list_teams` / `set_member_modes` / `get_member_detail` / `resolve_identity` / `restore_team_context` / `cleanup_orphan_teams` / `check_heartbeat`（合并设计的 `disband_team`/`create_member`/`get_member_detail`/`shutdown_member` 旧命名不再使用）。成员状态仍是 `running` / `idle` / `shutdown_requested`，**Task 执行状态与成员状态独立** |
| 无 REST 契约的操作 | `create_team`、`disband_team`、`get_member_detail` 不对外暴露 REST，只经 `TeamCreate` / `TeamDelete` 工具或内部服务调用；`get_member_detail` 若要对外必须先补 `core-wire` |
| 落地前置 | 13 类事件**当前没有发射方**、bootstrap 没有 `EventMapping`；SSE 路由白名单目前只登记了 `team.member.status.changed`、`team.member.mode.changed`、`team.member.terminated`、`team.deleted` 四个，其余 9 个**待落地** |
| 旧稿中被删除的对外面 | 4 个"通道"方法（权限询问、模式切换、关闭请求、强制终止）在本期不存在：in-process 成员经服务调用与上述 REST 完成；跨进程分屏属后置形态，不再预留该通道 |

### 4. 内部逻辑变化 —— **行为等价但实现路径不同，需端到端验证**

三处变更必须端到端验证，不能靠单元测试替代：

| 变更 | 旧稿 | v2 | 验证要点 |
|---|---|---|---|
| 调用链 | 直接调用工具插件与事件设施 | 工具管线经 `ToolRuntimeService`（`prepare` / `invoke` + `execution_mode`）；审批经 `tool.execute.before` waterfall + `tool.execute.ask` + `PermissionApprovalService`；上下文经 `ContextAttachmentsService` 的 `context/attachments` waterfall 与 `register_static_section` | 工具经服务槽调用后权限语义不变；成员工具调用能被 leader 审批；附件注入与排空时机正确 |
| 任务归属 | 团队内联持有成员任务 | 成员 run 期间经 Task 服务登记：`TaskService::register(ctx, TaskRegistration{ kind: local_agent, 归属/类型/描述/配额… }, QuotaReservation?)` → `mark_running(handle, RunningResources)`；元数据落 SQLite 的 `TaskRecord`（`task_id` / `kind` / `root_session_id` / `owner_session_id` / `parent_session_id` / `branch_id` / `latest_attempt` / `retention_policy`）与 `TaskAttempt`（`status` / `revision` / `mode` / `quota_held` / `counted_background` / `cancel_origin` / `output_ref` / `usage`），输出用 `OutputRef` 引用；终止 `stop(ctx, TaskId, CancelOrigin)`、读取 `read_output(ctx, TaskId, OutputReadOptions)` | 任务状态机为 `Pending → Running → Completed、Failed 或 Stopped`（`Stalled` 仅后台化工具使用，成员不用）；配额按根会话原子预留（默认 10，深度默认 5）；团队只用 `task_id` 作指针，不缓存任务状态、不自建并发计数 |
| 身份落点 | 身份优先级链（进程内 > 会话级 > 启动参数 > 环境变量） | `AgentOptions.extras`（冻结快照）+ session-meta `membership` 指针 + 团队档案；`extras` 参与实例复用比较，改身份必须 `dispose` 重建，否则 `AgentOptionsConflict` | 身份只来自服务侧事实；不存在第四个来源；改身份路径不会静默复用旧实例 |
| 存活判定 | 心跳文件 + 扫描 + 文件锁 | 运行时事实：`status()` + `session.*` + `agent-runtime/loop-stage` 推导六阶段；每 15 秒更新心跳与迭代进度，阈值 60/300/600/60/30 秒，超阈值再给 30 秒缓冲，收到新响应或有进展即取消处置，计时用单调时钟；重启首次观测先记基线 | 不存在第二个事实源；判死后四处收敛一致；`crashed` 立即收场 |
| 错误形态 | 旧错误对象（message/stack） | 结构化错误枚举 + `AgentError::WorkerFaulted` / `InstanceFaulted`；HTTP 映射三类 | 消费方不依赖 message/stack |

必测场景（`tests/<snake_case>.rs` 集成层）：

| 场景 | 断言 |
|---|---|
| 创建 → 一轮工作 → Idle → 唤醒 → 再次 Idle | 成员执行生命周期跨多个工作轮次；唤醒时 `AgentOptions` 逐字段一致；run settle 后成员 `idle` 而 Task 仍可在 `Running`，两者独立 |
| 空闲处理顺序 | 用户插话 → 整体终止 → 成员终止 → 退出请求 → 计划审批结论 → 未读来信（leader 优先，同优先级按顺序）→ 自主领任务 → 等待；投递由团队侧选择下一条消息，Runtime 队列仍是 FIFO、无优先级 |
| 运行中插话 | `run_agent(steer = Some(true))` 在下一轮 `TurnStart` 的 `context/attachments` 注入，只注入 `prompt.text` |
| 审批三态 | 成员高危操作 → leader 收到请求 → 单次允许 / 持久同类规则 / 拒绝均落定；无答复按拒绝（`Unavailable` → `Deny`）；确认等待时长与执行时长分别计量 |
| 协商关闭 | `shutdown_member` → 成员接受 → 当前操作返回 → 终止与解绑 → `task` 收敛 → `team.member.terminated`；拒绝须给原因 |
| 强杀收敛 | 名册、上下文附件、工作项绑定与任务、事件投影四处一致；存在待解绑任务时给出"部分收尾"而非全部完成 |
| 阶段化超时 | 六阶段阈值 + 30 秒缓冲；缓冲期内新事件或有进展即取消判死；`crashed` 立即收场 |
| 孤儿回收 | 四条件同时成立才清理；损坏档案不动；无法确认时记录待处理；单团队失败隔离 |
| 会话收尾与恢复 | 会话结束撤销派发并使迟到结果失效；恢复后按 `membership` 重建身份、后端、权限与邮箱游标 |
| 任务终态与配额 | 超过会话派发配额直接拒绝；停止与完成并发只有一个终态；取消意图建立后晚到回调不改成功；回退按父会话/分支取消 |
| 事件与查询一致性 | 事件丢失后 5 个 REST 能重建视图；无 SSE 路由的事件只记 WARN 不阻塞 |
| 身份冲突 | 改 `extras` 未 `dispose` 时返回 `AgentOptionsConflict` |

### 5. TUI 影响 —— **不适用（当前无实现）**

TUI 侧目前没有 Agent Team 实现，因此不存在需要迁移或适配的代码：既没有团队面板，也没有权限询问/计划审批的呈现，也没有事件订阅。SSE 消费面收敛为 `core-wire` 的 13 类事件，未来接入按 `core-wire` schema 生成，不再按旧稿字段手写。

### 6. 兼容性总结

| 维度 | 结论 | 兼容性分档 | 风险等级 | 待办 |
|---|---|---|---|---|
| 会话持久化 | 新增团队目录与 session-meta 指针，成员复用会话；任务元数据进 SQLite | 新增（加性） | 低 | 无迁移；只需确认 `{config_home}/teams` 白名单已生效 |
| 文件写入 | 档案新增 `team_id`/`revision`/`leader_id`/`member_id`/`memberAgentId`/`updatedAt`/`taskId`；邮箱改为每收件人追加式 | 格式微增 + 布局变更 | 中 | 旧邮箱文件的迁移/共存策略**待落地** |
| 接口规格 | URL/Method 与 core-openapi 一致，字段以 core-wire 为准；13 类事件名一致、payload 已校正 | 契约对齐但**无实现** | 中 | 发射方、bootstrap `EventMapping`、9 个 SSE 路由白名单**待落地** |
| 内部逻辑 | 调用链、任务归属（Task 服务）、身份落点三处变更 | 行为等价、实现路径不同 | 中-高 | 第 4 小节 12 个场景端到端验证 |
| TUI 影响 | 无实现，无迁移 | 不适用 | 无 | 无 |

**整体结论**：本次不是"零变化"兼容，而是"对外规格对齐 `core-wire` + 新增持久化面 + 内部实现路径替换（任务归属迁到 Task 服务）"。风险集中在两处：一是内部逻辑的调用链与任务归属替换（需端到端回归），二是 13 类事件与 5 个接口目前只有契约没有实现（发射方、事件映射、路由白名单均待补）。

---

## 3.1.6.10 配置设计

> **实现状态**：🟡 本节按合并设计 §2.9 口径定稿；兼容环境变量由宿主统一解析，团队不自行解析、不另设读取点。Task / Collaboration 两个包的代码均待落地。

配置分三类，**不混用**：能力开关（兼容启动参数/环境变量，任一开启即启用）、团队侧 settings 强类型字段（行为参数）、Task 侧配额与通知预算变量（团队只消费结果，不读取）。

### 1. 三类配置总览

| 类别 | 载体 | 解析方 | 团队侧用法 |
|---|---|---|---|
| ① 能力开关 | `--agent-teams`（启动参数）、`CODEAGENT3_EXPERIMENTAL_AGENT_TEAMS`（环境变量） | 宿主统一解析 | 决定团队工具是否注册、建队是否受理；创建成员时把开关传给成员会话 |
| ② 团队行为参数 | settings 强类型字段 | `ConfigSchemaRegistry::register_fields` + `SettingsProvider::read_config` | 成员运行方式、默认模型、先出计划默认、保留期 |
| ③ 配额与通知预算 | 兼容环境变量 | 宿主与 Task 服务 | 深度/并发门控由 Task 服务与子代理执行；通知预算由 Task 服务读取，团队不重复读取 |

### 2. 能力开关

| 项 | 约定 |
|---|---|
| 键 | `--agent-teams`（启动参数）、`CODEAGENT3_EXPERIMENTAL_AGENT_TEAMS`（环境变量）；**任一开启即启用** |
| 默认 | 关闭 |
| 生效 | 建队与成员创建时读取；**创建成员时把该开关传给成员会话**（成员会话继承团队能力标记，用于恢复与身份补齐） |
| 关闭时行为 | 团队工具（建队/解散/成员管理/发消息）**不注册**到 `ToolCatalog`；即便工具清单已随会话恢复带入，建队与成员派发也直接拒绝并返回"功能未开启"；`team.*` 事件不发射；已有档案仍可只读查看，但不提供任何写接口 |
| 冲突口径 | 两个来源只要有一个开启即为启用；不存在"环境变量优先于启动参数"的二次判定，避免出现第二个开关事实源 |
| 不做的事 | 本期不新增独立的 feature flag 键；是否把总开关迁到特性开关接口（`FeatureFlagSdk::is_on`）由配置插件确认后另行登记（**待落地**） |

### 3. 团队行为参数（settings 强类型字段）

全部字段经 `ConfigSchemaRegistry::register_fields(Registration)` 注册为强类型字段（**不是**任意 key/value），并在绑定工作区后用 `SettingsProvider::read_config(&BoundWorkspace, Option<ConfigSource>)` 读取；工作区绑定用 `SettingsProvider::bind_workspace(WorkspaceBinding)`。

| 字段 | 类型 | 取值 | 默认 | 生效时机 | 说明 |
|---|---|---|---|---|---|
| `teammateMode` | 枚举 | 本期只接受 `in-process` | `in-process` | 建队时读取并缓存在会话级团队状态 | `auto` / `tmux` / `iTerm2` 属分屏形态（**后置**）：合并设计 §2.3.3-2 的 `auto` 分支顺序（已有降级标记 → 非交互 → tmux → iTerm2 → 外部 tmux → 缺分屏则记本会话降级并通知）在跨进程后端落地后启用；本期配置这些值返回参数错误并给出可操作说明，不做静默降级 |
| `teammateDefaultModel` | 三态枚举 | `Specific{ provider, model, reasoning_effort, max_tokens }` / `Inherit` / `None` | `None` | 成员创建时 | `Specific` → 填进 `AgentOptions.model`；`Inherit` → 不填 `AgentOptions.model`，由 agent-runtime 继承 leader 模型；`None` → 回退硬编码默认模型（F-TC-11 三态语义）。成员模型的有效值按"调用指定 → 定义指定 → 父级 → 成员默认"取首个命中 |
| `planModeRequired` | bool | true / false | 由 `CODEAGENT3_PLAN_MODE_REQUIRED` 决定（环境默认值） | 成员创建时 | 先出计划要求：派生时的显式设置优先于会话默认和环境默认；为 true 时只授予规划能力，批准与计划版本绑定，批准后按真实权限模式重新装配 |
| `cleanupPeriodDays` | u32 | ≥ 0 | 30 | 启动时读一次 | 任务记录保留期：超期归档或删除；`0` 表示不按保留期自动清理 |
| `team.orphanRetentionDays` | u32 | ≥ 1 | 7 | 启动时读一次 | 孤儿团队保留期，与 `CODEAGENT_CLEANUP_ORPHANED_TEAMS_DAYS` 同义；见第 5 节的优先级口径 |

读取与冻结约定：

1. 建队时读一次并缓存在会话级团队状态；运行期改配置不回溯生效，需要生效须新建团队。
2. 字段缺失或类型不合法时取上表默认值并记一次 WARN（`error.type = invalid_value`），不因单个字段坏值导致建队失败。
3. 保留期只由团队读取；Task 记录保留期由 Task 服务按自身字段处理，两者不互相借用。

### 4. 派生、配额与启动（宿主解析，团队与子代理消费结果）

| 变量 | 默认与作用 |
|---|---|
| `CODEAGENT_MAX_NESTED_AGENT_DEPTH` | `5`。深度从 0 计，超过上限拒绝派生 |
| `CODEAGENT_MAX_RUNNING_SUBAGENTS_PER_SESSION` | `10`。单会话派发上限，按根会话原子预留，已预留槽位计入；会话满直接拒绝。同一次工具响应中超过 10 个并行调用的部分在工具调度器内排队，单批工具并发 10 由宿主有效配置控制 |
| `CODEAGENT3_TEAMMATE_COMMAND` | 可选的受信任启动程序路径，供成员后端启动外部执行体时使用；未设置时 in-process 成员直接经 `run_agent` 启动，不做任何外部程序调用。派生时显式设置优先于会话默认和环境默认 |

团队不自行计数、不另建槽位登记：配额由 `QuotaReservation` 在 Task 服务侧预留与释放，团队只把拒绝原因原样返回给调用方。

### 5. 清理与保留

| 变量 | 默认与作用 |
|---|---|
| `CODEAGENT_CLEANUP_ORPHANED_TEAMS_DAYS` | `7` 天。保留天数仅接受正整数，非法值回退默认并告警一次 |
| `CODEAGENT_CLEANUP_ORPHANED_TEAMS_DISABLED` | 默认**未禁用**；禁用值为 `1`。置位后整体关闭孤儿团队清理，不做保留期判定 |
| 优先级口径 | 两者与 `team.orphanRetentionDays` 指向同一语义，以宿主解析后的有效值为准；团队侧只读一处有效值，避免两个默认值打架（**待落地**：最终由谁持有权威值需与 Task/配置负责人确认） |

回收动作：只清理"能解析 + 非当前会话 + 无活跃分屏成员 + 超保留期"的档案；先处理已登记工作树，再清团队目录；任务记录按 `cleanupPeriodDays`（默认 30 天）归档或删除；无法确认时记待处理，其它团队继续。

### 6. 通知预算（Task 服务读取，团队不重复读取）

| 变量 | 默认 | 封顶 | 说明 |
|---|---|---|---|
| `TASK_NOTIFICATION_RESULT_MAX_CHARS` | 8,000 字符 | 32,000 | 通知结果摘要长度；成员一轮汇报摘要约 120 字符，远低于该预算 |
| `TASK_NOTIFICATION_MAX_PER_TURN` | 5 条 | 200 条 | 每轮通知条数；默认值存在规格冲突（子代理规格约 5 条、环境审计表默认 10 条），本期取 5 条并保留变量覆写与硬上限，由接口/客户端负责人确认（见合并设计 §2.10） |
| `TASK_NOTIFICATION_MAX_CHARS_PER_TURN` | 32,000 字符 | 160,000 | 每轮通知总字符预算，超预算留到下一轮 |

团队只影响"成员汇报摘要"这一项（约 120 字符），不读取上述三个变量、不做二次截断。

### 7. 解析规则与非法值

1. **兼容环境变量由宿主统一解析**：团队侧不调用环境变量读取、不缓存原始字符串，只消费解析后的有效值。
2. 配额取有效正整数；非法值（负数、非数字、空串）**回退默认并对该配置项记录一次告警**——同一次进程生命周期内同一配置项只告警一次，不逐次刷屏。
3. 硬上限按规格有效（如通知预算封顶 32,000 / 200 / 160,000），配置试图超过上限时按上限生效并告警一次。
4. 团队总开关缺失或非法时按"关闭"处理，并记 `team switch unreadable`（WARN，与第 2 条第 2 点共用限频）。
5. 后台总开关优先于自动切换（`CODEAGENT3_DISABLE_BACKGROUND_TASKS` / `CODEAGENT3_AUTO_BACKGROUND_TASKS` 等 Task 侧开关）：这些开关只影响 Task 服务，团队不参与判定；后台不可用时团队按"同步执行 + 不登记任务则仅会话转录可查"降级。

### 8. 待落地清单

| 项 | 状态 | 说明 |
|---|---|---|
| 总开关是否迁到特性开关接口 | ⛔ 待落地 | 本期按 `--agent-teams` / `CODEAGENT3_EXPERIMENTAL_AGENT_TEAMS` 执行；`FeatureFlagSdk::is_on` 的键与注册时机需配置插件确认 |
| `teammateMode` 的 `auto` / 分屏枚举值 | ⛔ 后置 | 依赖跨进程成员形态与分屏探测，本期只接受 `in-process` |
| 保留期三处来源的权威值 | ⛔ 待落地 | `CODEAGENT_CLEANUP_ORPHANED_TEAMS_DAYS`、`..._DISABLED` 与 `team.orphanRetentionDays` 需与 Task/配置负责人定唯一权威 |
| `TASK_NOTIFICATION_MAX_PER_TURN` 默认值冲突 | ⛔ 待落地 | 5 条与 10 条取一，需接口/客户端负责人确认 |
| settings 字段注册的 schema 版本与迁移 | ⛔ 待落地 | 注册单元与命名空间需与配置插件确认后再定 |

## 3.1.6.11 外部依赖

> **实现状态**：✅ 部分落地。本模块消费的上游服务槽——`ToolRuntimeService`、`AgentRuntimeService`、`TaskService`（🟡 契约已合入设计、代码待落地，本仓以 `TaskRuntimePort` + `DisabledTaskRuntime` 占位）、`SessionService`、`SessionMetaService`、`ContextAttachmentsService`、`SessionPermissionModeSwitchService`/`SessionPermissionModeQueryService`、`ApprovalReplyPort`、`FeatureFlagSdk`、`SettingsProvider`、`ConfigSchemaRegistry`、`FileSystemService`、`StorageService`——其中除 `TaskService` 外均已落地；`SessionForkService` 与 `session-worktree` 为 ⛔ 桩，本期不得作为依赖使用。团队能力由本仓单 crate `agent_coordination` 承载（catalog `delivery: "mvp"`、`package: "codeagent-plugin-agent-coordination"`、服务槽 `codeagent.agent.coordination`）；合并设计的两包形态（`agent-task` / `agent-collaboration`）是目标态，本轮不采用，因此**没有** `ReservedPortContract`。

> **调用约定**：所有上游能力只经 Cordis 服务槽获取——`context.get::<S>()` 得 `ServiceRef<S>`，再用 `service.call(|s, _| ...)` 或 `service.call_async(|s, _| async { ... })` 调用。本 crate 不引入任何上游插件的 Rust 依赖，只依赖本仓契约 crate（`crates/core/contracts/agent-coordination-contracts`、`agent-runtime-contracts`、`core-contracts` 等）与 `cordis-plugin-sdk`；插件之间不得有生产依赖（`scripts/check_plugin_boundaries.py` 门禁）。

### 1. 依赖总览（服务槽总表）

| 依赖服务 | `Service::NAME` | 契约 crate | 用途 | 落地状态 |
|---|---|---|---|---|
| `ToolRuntimeService` | `codeagent.tool.runtime` | `tool-execution-contracts` | 注册团队工具（`TeamCreate`/`TeamDelete`/`SendMessage`）与 `Agent` 工具的 executor；成员每次工具调用走统一管线与权限前置 | ✅ 已落地 |
| `AgentRuntimeService` | `agent_runtime` | `agent-runtime-contracts` | 成员一轮工作：`run_agent` + `wait_submission`，以及 `status`/`list`/`abort`/`dispose`/`lifecycle` | ✅ 已落地 |
| `TaskService`（Task 插件） | `codeagent.execution.task` | `kernel/agent-contracts::task`（拟新增；包 `agent-task`） | 成员任务登记、运行、进度、终态、终止、输出读取与配额预留 | 🟡 契约已合入设计、代码待落地 |
| `SessionService` | `codeagent.context.session` | `context-management-contracts` | 成员会话创建/打开/关闭/删除、转录消息读写 | ✅ 已落地 |
| `SessionMetaService` | `codeagent.context.session-meta` | `context-management-contracts` | 成员归属指针 KV（`plugin_name="codeagent.team"`、`name="membership"`） | ✅ 已落地 |
| `SessionForkService` | `codeagent.context.session-fork` | `context-management-contracts`（本地 crate） | 继承型子代理（本期不用） | ⛔ 桩（且未在 bootstrap 挂载） |
| `ContextAttachmentsService`（插件 `context_assembly`） | `context-attachments` | `context-management-contracts::context` | leader 每轮注入团队上下文/成员邮箱/存活状态，并排空消息箱 | ✅ 已落地（三类 `AttachmentType` 已存在；团队侧静态段与序列化服务在 `apply` 里注册） |
| `SessionPermissionModeSwitchService` / `SessionPermissionModeQueryService` | `codeagent.permission.session_mode` / `codeagent.permission.session_mode.query` | `permission-contracts` | 成员权限模式设置/查询/恢复/移除 | ✅ 已落地 |
| `PermissionApprovalService` | `permission_approval`（见 `permission-approval` 契约 `services/permission_approval/service.rs`） | `authorization-and-approval-contracts` + `permission-approval` 契约 | 把 `tool.execute.ask` 转成人可答复的审批请求 | ✅ 已落地（成员身份字段缺口见 §3.1.6.11-2.5） |
| `FeatureFlagSdk` | `codeagent.feature-flags` | `configuration-and-feature-flags-contracts` | 团队能力总开关（建议 key `team.enabled`） | ✅ 已落地 |
| `SettingsProvider` | `codeagent.settings.provider` | `configuration-and-feature-flags-contracts` | 读取强类型团队配置 | ✅ 已落地 |
| `ConfigSchemaRegistry` | `codeagent.settings.registry` | `configuration-and-feature-flags-contracts` | 注册 `teammateMode`/`teammateDefaultModel`/`cleanupPeriodDays` 强类型字段 | ✅ 已落地 |
| `FileStore`（插件 `fs`） | `codeagent.fs` | `fs-contracts` | 团队档案/消息箱原子写（临时文件 + fsync + rename） | ✅ 已落地 |
| `StorageService`（插件 `storage`） | `codeagent.storage` | `storage-contracts` | 消息箱 JSONL 追加与读取、团队目录内其它资产 | ✅ 已落地 |
| `Subagent` 模块（本 crate 内，属 Collaboration 插件） | —（不发布服务槽） | 本仓 `subagent` 子模块；对外方法以契约 crate 的 `Subagent`（8 方法）为准 | 成员派发的唯一入口 `dispatch(DispatchInput)` 与终止/恢复 | ✅ 同 crate 内模块 |
| Hook 事件 `SubagentStart` / `SubagentStop` / `TeammateIdle` | —（事件名，非服务槽） | `hook-management-contracts`（`SubagentStartHook`/`SubagentStopHook`/`TeammateIdleHook`） | 成员启停与"一轮工作结束转 idle"的外部钩子 | ✅ 已注册且插件已挂载（`TeammateIdle` 目前无生产者） |

**依赖方向**：本 crate → 契约 crate + `cordis-plugin-sdk`，单向；上游插件不反向依赖团队模块。表内"落地状态"只描述上游能力是否可用，不代表团队侧接线完成——团队侧的工具注册、附件注册、hook 发射全部待落地。

> **任务契约以合并设计为准**：任务能力不再由独立的"后台任务插件"承担，而是 Task 插件的 `TaskService`（《详细设计-内核-执行与调度-Agent协同与Task插件》§2.3.1/§2.5/§2.6/§2.9）。`crates/core/plugins/execution-and-scheduling/background-jobs` 只是后台工作监督适配层（`FileMaintenanceService`/`CredentialJobsService`/`DesktopDeliveryService`/`WorkerSupervisionService`/`WasiHealthService`/`SchedulerService`），**不是** Task 服务，团队不得依赖它登记成员任务。

### 2. 详细依赖说明

#### 2.1 Task 服务：`TaskService`（`codeagent.execution.task`）🟡

**实现状态**：🟡 契约已合入设计（合并设计 §2.3.1 Task 生命周期/输出/通知、§2.5 数据模型、§2.6 接口、§2.9 配置），**代码待落地**。本节按"契约先行"编写；运行时若服务槽不可用，按本节末尾降级规则执行。

**插件形态与交付状态**：

| 插件 | 包 | 服务名 | 职责 | 现状 |
|---|---|---|---|---|
| Task | `agent-task` | `codeagent.execution.task` | 任务登记、运行、进度、转后台、终态提交、终止、输出读取、配额与监督 | ⛔ 包未落地 |
| Collaboration | `codeagent-plugin-agent-coordination` | `codeagent.agent.coordination` | 本仓单 crate：`subagent` + `team` 两个领域端口 | ✅ 已落地（catalog `delivery: "mvp"`）；合并设计的两包形态未采用 |

团队只经 `TaskService` 服务槽消费任务能力：团队**不**实现任务运行时，也**不**持有任务状态机；执行体通过注册的 `ExecutionHandle` 多态终止。

**依赖的对外方法**：

| 方法 | 入参 | 返回值 | 调用时机 | 说明 |
|---|---|---|---|---|
| `register` | `ctx: AuthorizedContext`、`reg: TaskRegistration`、`quota: Option<QuotaReservation>` | `TaskHandle`（含 `task_id`/`attempt`/`revision`） | 成员一轮工作登记 | 校验主体与会话归属、类型支持、会话状态及所需配额；事务登记 `TaskRecord` + `TaskAttempt` + `TaskOutbox` 并发布 `task.started`；命令类执行体用**预生成标识**启动，绝不把宿主进程句柄当持久恢复信息 |
| `mark_running` | `handle: TaskHandle`、`resources: RunningResources` | `TaskSnapshot` | 成员子会话/资源就绪、执行循环启动 | `Pending → Running`；隔离资源尚待启动的成员保留待运行态 |
| `promote_to_background` | `ctx`、`handle` | `PromotionReceipt` | 前台转后台（团队成员一般不走） | 保留 `TaskId`、代次与运行句柄；仅未终态可成功；原调用收到后台回执，若完成先提交则收到终态结果 |
| `progress` | `handle`、`progress: TaskProgress` | `TaskSnapshot` | 每轮 `TurnEnd`、用量或工具活动变化 | 发布 `task.progress`，可合并；只做展示与统计，不改终态 |
| `finish` | `handle`、`result: TaskTerminalResult` | `TerminalReceipt` | 成员 Run 终态（`wait_submission` 返回后） | 按 `TaskId + attempt + revision` 比较更新，固定一个终态与 `OutputRef` 并写 outbox；完成/停止/失败走同一路径；晚到的完成回调不得把同一代次改为成功 |
| `stop` | `ctx`、`task_id: TaskId`、`origin: CancelOrigin` | `StopReceipt` | 强制终止、判定失联、团队解散 | 先按授权范围查任务、检查当前形态与类型，再为该代次 CAS 写取消意图；命令类按平台终止进程树，子代理终止执行循环及附属前台工作 |
| `get` | `ctx`、`task_id: TaskId` | `TaskSnapshot` | 名册对账、界面展示 | 只读；成员状态（`running`/`idle`/`shutdown_requested`）与 Task 执行状态**独立** |
| `read_output` | `ctx`、`task_id: TaskId`、`opts: OutputReadOptions` | `OutputSlice` | 模型面 `TaskOutput` 读取成员输出 | 默认等待 30 秒、上限 600 秒、允许 0；运行中非阻塞返回 `not_ready`；停滞非阻塞返回当前输出；单次读取不超过 8 MB |
| `ExecutionHandle::request_stop` | `origin: CancelOrigin` | `StopRequested` | 终止第一步 | 由执行适配器提供；子代理的适配器终止其执行循环及附属前台工作 |
| `ExecutionHandle::wait_stopped` | `deadline: Deadline` | `StopOutcome` | 等执行体静止 | 等待登记的句柄确认静止 |
| `ExecutionHandle::force_stop` | `deadline: Deadline` | `StopOutcome` | 静止超时 | 必要时调用持有者的强制终止能力；仍未静止时保留占用与回收记录，隔离旧回调交给宿主继续回收 |

**团队动作用例 → Task 调用映射**：

| 团队动作用例 | 调用 | 说明 |
|---|---|---|
| 成员派生（登记） | `register(ctx, TaskRegistration{ kind: local_agent, root_session_id: leader_root, owner_session_id: member_session, parent_session_id: Some(leader_session), branch_id, description: member_name, retention_policy }, Some(QuotaReservation{..}))` → `TaskHandle` | 子代理槽位按**根会话**原子预留并计入待运行与运行中；子代理等同于 `AgentId` |
| 成员开始工作 | `mark_running(handle, RunningResources{..})` | 子会话、工作树等隔离资源就绪后才算 `Running` |
| 每轮工作进度 | `progress(handle, TaskProgress{..})` | 仅在状态、用量或工具活动变化时产生 |
| 一轮工作终态 | `finish(handle, TaskTerminalResult{..})` | `Completed`/`Failed`/`Stopped` 三选一；`Stopped` 保留主动终止、系统清理、回退等来源 |
| 强制终止成员 | `stop(ctx, task_id, CancelOrigin)`，再 `ExecutionHandle::request_stop` → `wait_stopped` → `force_stop` | 先写取消意图、再等静止、最后强杀；终态与名册/上下文/界面三处收敛 |
| 协商退出后的收尾 | `finish(handle, TaskTerminalResult{..})` | 成员接受关闭请求后等当前操作返回才终止，再由 `finish` 固定终态 |
| 成员输出查看 | `read_output(ctx, task_id, OutputReadOptions{..})` → `OutputSlice` | 与模型面 `TaskOutput`、leader 侧输出接口同源 |
| 成员状态展示 | `get(ctx, task_id)` → `TaskSnapshot` | 成员轮次结束只改档案状态为 `idle`，Task 仍可为 `Running`；两者独立 |
| 会话关闭 | 宿主 `TaskSupervisor` 撤销该会话派发 + `stop` | 取消后台 MCP/工作流并使迟到结果失效；团队**不**实现清理 |
| 回退 | 按父会话/分支 `stop` | 终态事件带取消语义，父代理收件条目被抑制 |
| 崩溃恢复 | `Subagent::query_recovery_candidates(parent_session)` / `batch_recover(parent_session, agent_ids)`（Collaboration 插件） | 恢复候选只从**进程内派发台账**里 `Failed` 且失败类型已知的记录算出，不来自父会话转录、也不来自任务表 |
| 并发/深度门控 | `QuotaReservation`（按根会话原子预留） | 会话派发默认 10、深度默认 5；同一次工具响应超过 10 个并行调用先在工具调度器内排队 |

**成员执行生命周期**：同进程成员把**多个工作轮次维持在同一个成员执行生命周期**中。成员执行生命周期（创建到退出）= 多个工作轮次；每个工作轮次 = 一次 `run_agent` + `wait_submission`。run settle 后成员档案进入 `idle`，若该成员仍有活动 Task 则 Task 仍为 `Running`——**Task 执行状态与成员状态独立**。唤醒 = 同一会话再次 `run_agent`（`AgentOptions` 逐字段一致）；插话 = `run_agent(steer = Some(true))`。成员空闲处理顺序（合并设计 §2.3.3-4）：用户插话 → 整体终止 → 成员终止 → 退出请求 → 计划审批结论 → 未读来信（leader 优先，同优先级按顺序）→ 自主领任务 → 等待；**投递哪一条由团队侧选择，Runtime 队列是 FIFO、无优先级**。

**事件、输出与计数**：`task.started` 在登记事务成功后发布；`task.progress` 仅在运行时状态/用量/工具活动变化时产生；`task.notification` 表示终态，对外发送 `completed`/`failed`/`stopped`（读取端兼容已有 `aborted`），投给当前会话与经校验的直接父会话订阅方各投影一次。兼容字段 `sessionID`、`task_id`、`output_file`、`foreground`、`cancelled` 由适配器投影，内部 `OutputRef` 与工作树引用独立存储。`task.subagent_idle` 由直接父级活动计数归零发布，按计数版本去重。outbox 去重键 `(task_id, attempt, event_kind, destination)`；每轮通知按 5 条及约 32,000 字符取，硬封顶 200 条及 160,000 字符，超预算留到下一轮；摘要默认保尾 8,000 字符、上限 32,000，空内容标记为"无输出"。输出文件上限 5 GB，受控目录句柄打开并检查实际文件身份，拒绝 Unix 符号链接、Windows 重解析点与越界路径。

**清理由宿主/`TaskSupervisor` 承担**：父代理执行结束清理其命令与前台子代理（后台直接子代理可继续，完成时只有仍可寻址的直接父级接收模型通知）；会话关闭撤销该会话派发；回退按父会话及分支边界取消所放弃的执行并撤销待注入通知；进程退役按类型移交或回收已登记资源；终态且已送达或无需送达的任务按宽限期从活动投影移除，保留恢复及审计索引。

**降级/边界（服务槽不可用时）**：

1. **不登记任务**：只 `run_agent` + `wait_submission` 驱动；成员状态以 `AgentRuntimeService::status` 为唯一事实源，输出以会话转录 `{session_dir}/subagents/agent-{agent_id}.jsonl` 为唯一可查通道。
2. **无 `task.*` 事件**：leader 侧任务面板、`TaskOutput`/`TaskStop` 不可用，界面退化为"成员名册 + 会话转录"；`team.member.status.changed` 仍由团队自己发（该事件当前亦无发射方，见 §3.1.6.6 落地前置）。
3. **无并发计数**：主会话"子代理全空闲"判定改为轮询 `status()` 或订阅 `session.idle`/`session.completed`，**不得**伪造 `task.subagent_idle`。
4. **无恢复候选**：崩溃恢复退化为"会话恢复后按名册重建成员上下文"，不做任务级恢复。
5. **无配额门控**：并发/深度上限由团队按根会话自行计数（需要状态，放不下无状态 guard），超限直接拒绝派生。
6. **后台不可用时一律同步**：普通派发的后台意图降级为同步执行；`fork` 返回明确的不可用原因，不得静默改路径。
7. **禁止**：不得在团队侧维护第二份任务状态机；不得由团队直接写任务输出文件（单写者、`OutputRef` 由宿主分配）；不得把宿主进程句柄当持久恢复信息；不得依赖 `background-jobs` 适配层登记成员任务。

#### 2.2 工具运行时：`ToolRuntimeService`（`codeagent.tool.runtime`）✅

**实现状态**：✅ 已落地（`tool-execution-contracts`）。

**依赖的对外方法**：

| 方法 | 入参 | 返回值 | 调用时机 | 说明 |
|---|---|---|---|---|
| `register`（`ToolCatalog`，**唯一注册入口**） | `scope: &ScopeKey`、`definition: ToolDefinition`、`options: ToolRegistrationOptions` | `ToolRegistration` | `apply` 阶段 | 注册四个工具；**执行体写在 `ToolDefinition.executor` 内**，不另注册执行绑定 |
| `unregister` | `registration: &ToolRegistration` | `bool` | `context.defer` 关闭时 | 注销；配合 `drain_registration` 排空在途调用 |
| `drain_registration` | `registration: &ToolRegistration` | `ToolRuntimeFuture<()>` | `context.defer` 关闭时 | 排空已受理的在途调用（**没有** `register_execution`/`ToolExecutionBinding`；`drain_execution` 只用于 around/delegate 绑定） |
| `schemas` | `scope` | 工具 schema 集 | 派生成员时裁剪工具面 | 为 `AgentOptions.tool_policy` 提供可用工具清单 |
| `lookup` | `scope: &ScopeKey`、`name: &ToolName` | `Option<ToolDefinition>` | 诊断、契约测试 | 只用于确认注册结果 |
| `prepare`（`ToolGateway`） | `call: ToolCall`、`ctx: ToolCallContext` | `ToolPreparedCall` | Loop 每次工具调用 | resolve → rewrite → schema → validate → mode |
| `execution_mode` | `prepared: &ToolPreparedCall` | `ToolExecutionMode` | `prepare` 之后、`invoke` 之前 | `Parallel` / `Exclusive`（缺省 `Exclusive`） |
| `invoke` | `prepared: ToolPreparedCall` | `ToolBodyOutput` | 调用方决定并发后 | before waterfall → ask watermark → guards → admit → execute → describe output → after waterfall |
| `reject` | 拒绝原因 | 收敛为拒绝结果 | `before`/`guard` 判定 `Deny` 时 | 把调用收敛为模型可见的拒绝输出 |
| `register_before` / `register_guard` / `register_after` / `register_ask` / `register_rewrite` | 处理器 | 注销句柄（随插件关闭回收） | `prepare` 阶段 | 团队**不**注册 `before`/`guard`（权限由 `permission` 插件承担）；仅在需要观测时注册 `after` |

**工具定义与绑定**：`ToolDefinition` **没有**权限字段——权限不由工具定义声明，而由 `tool.execute.before` waterfall（`permission` 插件注册）、`tool.execute.guard`（仅 Allow/Deny）与 `tool.execute.ask` waterfall（single-claim）承担。团队工具的 `executor` 只做参数校验与业务动作，`required_capabilities` 用于能力声明。执行器类型为 `ToolExecutor = Arc<dyn Fn(ToolExecution) -> ToolRuntimeFuture<'static, ToolBodyOutput> + Send + Sync>`。

**工具注册时序（真实方法名）**：

```mermaid
sequenceDiagram
    participant PL as 插件加载器
    participant ACS as ACS AgentCoordinationService
    participant TRT as TRT ToolRuntimeService
    participant TC as ToolCatalog

    Note over PL,ACS: prepare 阶段
    PL->>ACS: prepare(context)
    ACS->>ACS: 构造 ToolDefinition（TeamCreate / TeamDelete / SendMessage）
    ACS->>TRT: register(&ScopeKey, ToolDefinition, ToolRegistrationOptions)
    TRT->>TC: 写入作用域目录
    TC-->>TRT: ToolRegistration
    TRT-->>ACS: ToolRegistration
    Note over ACS: 句柄登记到 context.defer 清理列表
    ACS->>ACS: 四个 ToolDefinition 各自带 executor（无独立执行绑定）

    Note over TRT: 运行时（每次工具调用）
    TRT->>TRT: prepare(ToolCall, ToolCallContext)，产出 ToolPreparedCall
    TRT->>TRT: execution_mode(&ToolPreparedCall)
    TRT->>TRT: invoke(ToolPreparedCall)

    Note over PL,ACS: 关闭阶段（context.defer）
    PL->>ACS: 插件关闭
    ACS->>TRT: unregister(&ToolRegistration)
    TRT->>TC: drain_registration（排空在途调用）
    TRT-->>ACS: bool
```

**执行管线（`invoke` 内部）**：

```mermaid
flowchart LR
    A["prepare(ToolCall, ToolCallContext)"] --> B["ToolPreparedCall"]
    B --> C["execution_mode → Parallel / Exclusive"]
    C --> D["invoke(ToolPreparedCall)"]
    D --> E["tool.execute.before waterfall<br/>PreToolDecision::Allow / Deny / Ask"]
    E -- Deny --> R["reject → 模型可见拒绝输出"]
    E -- Ask --> F["tool.execute.ask single-claim<br/>AskResolution::Allow / Rejected / Cancelled / Unavailable"]
    E -- Allow --> G["tool.execute.guard<br/>ToolGuardDecision（仅 Allow / Deny）"]
    F -- Allow --> G
    F -- "Rejected / Unavailable / Cancelled" --> R
    G -- Deny --> R
    G -- Allow --> H["admit → execute → describe output"]
    H --> I["tool.execute.after waterfall"]
```

**协作关系**：`Agent` 工具的团队参数分流 → `Subagent::dispatch(input, caller)` → `create_session` + `run_agent`；团队工具（`TeamCreate`/`TeamDelete`/`SendMessage`）是团队服务的薄封装，不经团队内部 trait。

**降级/边界**：注册失败（`ScopeKey` 冲突、能力不足）→ `prepare` 直接失败，插件不得进入 `apply`；`drain_registration` 未排空时不得注销（在途调用会拿到已卸载定义）；`invoke` 的拒绝输出对模型可见，团队**不得**在 `executor` 内吞掉拒绝；`execution_mode` 缺省 `Exclusive`，团队不得假设并发。

#### 2.3 Agent 运行时：`AgentRuntimeService`（`agent_runtime`）✅

**实现状态**：✅ 已落地（`agent-runtime-contracts`）。

**依赖的对外方法**：

| 方法 | 入参 | 返回值 | 调用时机 | 说明 |
|---|---|---|---|---|
| `run_agent` | `req: RunAgentRequest` | `RunAgentReceipt` | 成员一轮工作开始 | 成员固定 `agent_type = "teammate"`、`source = "team"`、`extras` 带 `codeagent.team.*` 四键 |
| `wait_submission` | `session_id: SessionId`、`submission_id: SubmissionId` | `SubmissionReport` | 每轮工作结束 | 成员"一轮工作"的完成点；`AbortReceipt`/`SubmissionOutcome` 由此判定终态 |
| `status` | `&SessionId` | `AgentSnapshot` | 存活判定、界面状态 | 成员 `running`/`idle` 的唯一事实源 |
| `list` | — | 实例快照集 | 名册对账 | 对账"名册里有、运行时没有"的残留 |
| `abort` | `&SessionId` | `AbortReceipt` | 强制终止、判定失联 | 只中断活动 Run，排队输入不受影响 |
| `dispose` | `&SessionId` | — | 成员收敛 | 终态后必须显式调用；排队输入结算为 `NotProcessed(Closing)` |
| `lifecycle` | — | 生命周期句柄 | `prepare`/`apply` | 插件启停与排空 |

**协作关系**：团队不实现模型-工具循环。成员一次"干活"= `run_agent` + `wait_submission`；轮内工具调用走 `ToolRuntimeService` 管线，权限走 `permission` 插件；成员存活与阶段由 `status` 与 `agent-runtime/loop-stage` 事件推导（阶段化超时策略见 §3.1.6.9）。

**降级/边界**：

1. **实例复用**：同一 `session_id` 再次 `run_agent` 必须 `AgentOptions` 逐字段相等（含 `extras`、`source`），否则 `AgentError::AgentOptionsConflict`；改身份必须 `dispose` 重建。
2. **取消是 Run 级**：`abort` 只中断活动 Run，排队输入不受影响；**没有**"停当前轮保留 agent"的能力。
3. **实例不自动回收**：不 `dispose` 会占用 `RuntimeConfig.max_instances = 128` 名额。
4. **没有心跳/活动上报 API**，也没有"等下一次输入"接口；`wait_idle()` 只在插件具体类型 `AgentHandle` 上，不在契约里，其它插件拿不到。
5. **没有 per-run 预算注入**：`LoopLimits` 生产装配不设置（默认不限）；"继承型最多 200 轮"需按 `agent-runtime/loop-stage` 计数后 `abort`（弱约束）。
6. **结果保留期**：`outcome_retention = 3600s`、`outcome_capacity = 1024`，超期读取报 `AgentError::ReportExpired`。

#### 2.4 权限决策与模式：`permission` + `SessionPermissionModeSwitchService` / `SessionPermissionModeQueryService` ✅

**实现状态**：✅ 已落地（`permission` 插件 + `permission-contracts` + `context-management-contracts` 的 `PermissionMode`）。

**决策 4 层**（`permission` 插件；团队**不得**自建判定链）：

| 层 | 输入 | 输出 | 说明 |
|---|---|---|---|
| 1. 系统白名单 | 目标路径 | 放行 / 继续 | `SystemWhitelistEntry::TeamsDir` 已放行 `{config_home}/teams` |
| 2. 规则 | 工具名 + 入参 | `Allow{reasons}` / `Deny{reasons}` / 继续 | process / workspace / session 三级作用域，命中即短路 |
| 3. 权限模式 | 会话模式 | `Allow` / `Deny` / `Ask(AskDetails)` | 六档模式，见下表 |
| 4. 路径安全 | 路径 | `Allow` / `Deny` | 越界即拒绝 |

**权限模式六档与对 `Ask` 的处理**：

| 模式 | 模式 id 字符串 | 对 `Ask` 的处理 |
|---|---|---|
| `AcceptEdits` | `acceptEdits` | 工作目录内非只读操作放行，其余保持 `Ask` |
| `BypassPermissions` | `bypassPermissions` | 放行（受 `CODEAGENT_DISABLE_BYPASS_PERMISSIONS_MODE` 约束） |
| `Default` | `default` | 保持 `Ask`（回到人确认） |
| `DontAsk` | `dontAsk` | 拒绝 |
| `Plan` | `plan` | 只读操作放行、写操作拒绝 |
| `Auto` | `auto` | 走分类器 `AutoClassify::{Allow, Deny, Ask}` |

**依赖的对外方法**：

| 方法 | 入参 | 返回值 | 调用时机 | 说明 |
|---|---|---|---|---|
| `set_session_permission_mode` | `selection: ModeSelection` | `Result<()>` | leader 改成员模式（`PUT /team/{teamName}/members/modes`） | 按 `sessionId` 存，变更发 `permission.mode_changed`；批量变更先校验全部成员与 6 个模式，单档案版本原子提交 |
| `get_session_permission_mode` | `session_id` | `Option<PermissionMode>` | 成员派生、界面展示 | 未设置即回落全局默认 |
| `restore_session_permission_mode` | `session_id` | `Result<()>` | 会话恢复 | 从 session-meta 恢复 |
| `remove_session_permission_modes` | `session_id` | — | 成员销毁、团队解散 | 清 session-meta `(plugin_name="codeagent.permission", name="permission_mode")` |

**协作关系**：成员每次工具调用的权限结论来自 `tool.execute.before`（`PreToolDecision::Allow` / `Deny{reason}` / `Ask{reason}`）→ `tool.execute.guard`（仅 Allow/Deny）→ `tool.execute.ask`（single-claim，`AskResolution::Allow` / `Rejected{reason}` / `Cancelled` / `Unavailable`）。团队只在"成员身份 + 团队上下文"上做门控（嵌套深度、并发、模型选择），**不声明**权限规则。

**降级/边界**：

1. **调用者身份**：`TrustedCaller` 由 Loop 用 `(agent_context.agent_id, session_id)` 铸造（`agent_id()`/`session_id()`/`has_capability`）；`ToolAccessPolicy::new(caller, scope, allow, deny)` 的白/黑名单来自 `AgentOptions.tool_policy`——团队成员的工具面裁剪必须在派生时落进 `tool_policy`，运行期不可改。
2. **`guard` 不能 `Ask`**：需要人确认的只能走 `tool.execute.ask`。
3. **无人认领**：`AskResolution::Unavailable` → 按拒绝收敛（见 §3.1.6.11-2.5），不得视为放行。
4. **不改 leader 自身模式**：`mode_grant` 只切被审批会话的模式；"始终允许"只写规则。
5. **强制计划模式**：强制计划时只授予规划能力，批准与计划版本绑定，批准后按真实权限模式重新装配。
6. **沙箱相关事件**（`team.sandbox.permission.request`/`team.sandbox.permission.response`）无发射方，待落地。

#### 2.5 审批代理：`PermissionApprovalService`（`permission_approval`）✅

**实现状态**：✅ 已落地（`authorization-and-approval-contracts` + `permission-approval` 契约 `services/permission_approval/service.rs`）；成员身份字段缺口 🟡。

**依赖的对外方法**：

| 方法 | 入参 | 返回值 | 调用时机 | 说明 |
|---|---|---|---|---|
| 提交 ask（`CreateAskRequest`） | `AskScope{subject, workspace, session}`、`AskCorrelation{category, operation_id, binding_digest}`、`AskPresentation{title, message, details}`、`timeout`、`always_plan` | `PermissionApproval` | `tool.execute.ask` 处理器内 | 把"需要人确认"的成员工具调用转成审批请求；请求经 leader 路由，用户可见成员名与颜色 |
| 查询（`AskRequestView`） | `request_id` | `AskRequestView` | 界面拉取、断线重放 | 与 `permission.asked` 事件同源 |
| 答复（`ReplyAsk`） | `request_id`、`command_id`、`choice`（`Once`/`Always`/`Reject`）、`message` | `Result<()>` | leader 审批后 | `POST /api/v{1,2}/permission/{requestID}/reply`；按请求 ID、发送者、目标与有效期匹配，首个有效答复生效 |

**状态机与事件**：`AskState::{Pending, Approved, Rejected, Cancelled, Expired}`；事件 `permission.asked` / `permission.replied`（另有 `permission.timeout`）；默认不过期，`max_timeout = 86400s`；**无应答 → 按拒绝**（`Pending → Unavailable → Deny`）。

**"始终允许"**：`AlwaysAuthorizationPlan{handler_id, plan_schema, parameters, authorization_summary}` + 效果处理器 `settings_rule_grant`（写 `LocalSettings/{tool}` 规则并热刷新）/ `mode_grant`（切会话模式）；`AlwaysEffectState::{NotRequested, Pending, Applied, NotApplied, OutcomeUnknown}`。团队**不得**自建"始终允许"存储。

**成员身份字段缺口（🟡）**：链路上字段已存在——`ToolExecuteAskAgent { id, name, color }`（`id` 约定 `workerName@teamName`）→ `PendingPermission.agent_id`/`agent_name`/`agent_color` → `PermissionAskedProperties.agent_id`/`agent_name`/`agent_color`；但 `handle_tool_execute_ask` 的 `tool_request()` 当前**写死** `agent: None`，需由 ask 发起侧用 `TrustedCaller.agent_id` 解析填充。因此团队必须在提出 ask 时自行由团队档案补齐成员名与识别色，否则 leader 审批界面拿不到"谁在申请"。这是当前唯一需要团队补偿的审批链缺口。

**协作关系**：成员侧 `tool.execute.ask` → `CreateAskRequest` → `permission.asked`（SSE）→ leader 审批 → `ReplyAsk` → `permission.replied` → `AskResolution` 回到 `invoke`；审批结论同时留审计（§3.1.6.7）。单次允许、持久同类规则、拒绝、无答复各自记录审计，后两类向成员返回拒绝，取消后作废。

**降级/边界**：

1. 审批链不可用（无订阅方、无 `EventMapping`）→ `Ask` 一律收敛为 `Unavailable` → 拒绝；**不得**降级为自动放行。后台无直接交互弹窗：走自动决策，无决定即拒绝。
2. 团队自有事件 `team.permission_request`/`team.permission_response`/`team.plan_approval_request`/`team.plan_approval_response`/`team.permission_update`/`team.mode_set_request` 当前**无发射方**，且不在 SSE 路由白名单（仅 4 个 team 事件在白名单），属待落地；审批走 `permission.*` 通道时不依赖它们。
3. `binding_digest` 必须随 `AskCorrelation` 携带，避免"答复串到另一次调用"。
4. 超时由 `timeout` 控制，最长 `max_timeout = 86400s`；超时等价于拒绝，界面必须能收到 `Expired`。
5. 批准绑定会话、执行代次、工具、参数摘要、权限与有效期；历史批准只有成为显式持久规则时才影响之后的调用。

#### 2.6 上下文附件：`ContextAttachmentsService`（`context-attachments`）✅

**实现状态**：✅ 已落地（`context-management-contracts::context`）；团队三个 `AttachmentType` 枚举已存在，团队侧静态 section 与序列化服务均在 `apply` 中注册（`team/attachments.rs`）。

**依赖的对外方法**：

| 方法 | 入参 | 返回值 | 调用时机 | 说明 |
|---|---|---|---|---|
| `register_static_section` | `name: &str`、`provider: Arc<StaticAttachmentProvider>` | 注销句柄 | `prepare` 阶段 | 每次请求按当前 `AttachmentContext` 求值、不落转录、有 token 预算；承载 `TeamContext` 与 `TeammateHeartbeatStatus` |
| `unregister_static_section` | `handle` | — | `context.defer` 关闭时 | 注销静态 section |
| `register_attachment_serialize_service` | `attachment_type: AttachmentType`、`service: Box<dyn AttachmentSerializeService>` | — | `prepare` 阶段 | 未注册的类型写会话报 `SessionWriteError::SerializationFailed` |
| `static_attachments` | `&AttachmentContext` | 附件集 | 诊断、契约测试 | 只读求值 |
| `attachment_message` | `&Attachment` | `Message` | 需要把附件写进转录时 | 走已注册的序列化服务 |

**注入面与累加语义**：`AttachmentsCollectEvent`，`Event::NAME = "context/attachments"`，**累加式 waterfall**——订阅方以 Mapper 收到 `AttachmentsCollectPayload`，把附件追加到 `payload.attachments` 后返回，终端返回最终列表；`CollectType::{SessionCreate, SessionRestore, TurnStart, TurnEnd}`。团队用 Mapper 做**有副作用的排空**（读成员消息箱并标记已读），用静态 section 做**无副作用求值**。

**团队相关 `AttachmentType`**：`TeamContext`（团队名册/角色）、`TeammateMailbox`（待处理消息）、`TeammateHeartbeatStatus`（阶段化存活状态）。**没有** shutdown_batch 类型——"关闭请求批量"若要作为独立附件，需先给 `AttachmentType` 追加变体（契约追加，待落地）。

**边界**：`AttachmentContext { session_id, collect_type, messages, context_window, model }`——处理器只拿到会话，**拿不到 agent_id**，成员身份必须由 session-meta 指针（`codeagent.team`/`membership`）或团队档案反查。

**降级/边界**：静态 section 求值失败不得让整轮组装失败（记日志 + 返回空附件）；Mapper 排空失败时**不得**标记已读（消息保留，宁可重复投递）；未注册序列化服务的类型不能写转录；`Steer` 输入的注入点固定在下一轮 `TurnStart`，团队不得在别处补注入。

#### 2.7 会话：`SessionService`（`codeagent.context.session`）✅

**实现状态**：✅ 已落地（`context-management-contracts`）。

**依赖的对外方法**：

| 方法 | 入参 | 返回值 | 调用时机 | 说明 |
|---|---|---|---|---|
| `create_session` | `params: CreateSessionParams` | `SessionHandle` | 派生成员时 | 成员 `session_id = member_agent_id`（必须 UUID 形状）、`parent_session_id = leader_session`、`permission_mode` 取当前模式 |
| `open_session` | `session_id` | `SessionHandle` | 唤醒、恢复 | 已存在返回 `SessionError::AlreadyExists` |
| `close_session` | `session_id` | — | 成员收敛 | 关闭后转录仍可查；同时撤销该会话派发 |
| `delete_session` | `session_id` | — | 团队解散、成员移除 | 不可恢复；删除前必须先收敛任务与名册 |
| `get_session_messages` | `session_id`、分页 | 消息集 | 成员输出回看 | 与转录文件同源 |
| `append_message` | `session_id`、`message` | — | 消息箱投递需要落转录时 | 自定义字段只能经 `Message.meta` |
| `list_sessions` | 过滤条件 | 会话集 | 名册对账 | **不能**替代 `SessionForkService::list_children` |
| `get_session` | `session_id` | 会话快照 | 存在性判定 | — |

**协作关系**：`Subagent::dispatch(input, caller)` → `create_session(session_id = member_agent_id, parent_session_id = leader_session)` → `run_agent`；成员身份落在 `AgentOptions`（`extras` 四键），会话只是承载。

**降级/边界**：

1. **转录布局固定**：`{config_home}/projects/{sanitize(cwd)}/{session_id}.jsonl`，会话目录 `{project_dir}/{session_id}/`，子代理转录 `{session_dir}/subagents/agent-{agent_id}.jsonl`——团队**不得**自建转录文件或改布局。
2. **`EntryInput` 是封闭枚举**（无自定义类型），不能追加任意记录；团队自定义元数据只能走 `Message.meta`（扁平化到条目顶层）。
3. **成员会话 ID 用成员 `agent_id`**，因此"成员身份"与"会话身份"一一对应；改身份必须新建会话。
4. `delete_session` 前必须先收敛任务与名册，避免"会话没了但任务还在跑"。

#### 2.8 会话元数据：`SessionMetaService`（`codeagent.context.session-meta`）✅

**实现状态**：✅ 已落地（`context-management-contracts`）。

**依赖的对外方法**：

| 方法 | 入参 | 返回值 | 调用时机 | 说明 |
|---|---|---|---|---|
| `set_session_meta` | `params: SetSessionMetaParams` | — | 成员派生、归属变更 | 值 `{ team_id, team_name, member_id, member_name, color, role }`；写入产生 `MetadataChanged` 事实；**写要求会话 Active**（否则 `MetaError::NotActive`） |
| `get_session_meta` | `session`、`plugin_name`、`name` | `Option<MetaValue>` | 成员身份反查（附件处理器拿不到 agent_id 时） | 本模块固定 `plugin_name = "codeagent.team"`、`name = "membership"` |
| `get_session_metas` | `session`、`plugin_name` | 键值映射 | 名册重建 | 一次取全量键 |
| `delete_session_meta_key` | `session`、`plugin_name`、`name` | — | 成员移除 | 只删一个键 |
| `delete_session_meta` | `session`、`plugin_name` | — | 团队解散 | 整插件命名空间清理 |

**协作关系**：session-meta 是**唯一跨进程可读的成员归属事实**（随会话转录恢复）；团队档案是团队级事实源，两者必须能互相校验，不得只用内存缓存。

**降级/边界**：`MetaError::NotActive` → 会话已关闭，团队只能"记录待补写"并在下次 `open_session` 后重试；写入失败不得回滚已在内存里生效的身份（但要记日志并告警）；成员身份缺失但持有团队上下文者的兼容口径见 §3.1.6.8。

#### 2.9 会话派生：`SessionForkService`（`codeagent.context.session-fork`）⛔ 桩

**实现状态**：⛔ 桩——`fork_session` 返回 `ForkError::Persistence("session forking is not implemented")`，`list_children` 返回空；且**未在 bootstrap 挂载**。

| 方法 | 入参 | 返回值 | 调用时机 | 说明 |
|---|---|---|---|---|
| `fork_session` | 源会话、目标参数 | `ForkError::Persistence` | —（⛔ 不可用，团队不得调用） | 恒失败：`"session forking is not implemented"` |
| `list_children` | `session_id` | 空 | —（⛔ 不可用） | 返回空不等于"没有子会话"，不可作为"扫子会话"的依据 |

**边界**：本期成员一律是"新建会话 + 继承身份"，**不是** fork；名册必须来自团队档案 + `SessionMetaService` 指针。"继承型最多 200 轮"的约束因此没有实现载体（见 §3.1.6.11-2.3）。

#### 2.10 特性开关与配置：`FeatureFlagSdk` / `SettingsProvider` / `ConfigSchemaRegistry` ✅

**实现状态**：✅ 已落地（`configuration-and-feature-flags-contracts`）。

**依赖的对外方法**：

| 方法 | 入参 | 返回值 | 调用时机 | 说明 |
|---|---|---|---|---|
| `FeatureFlagSdk::is_on` | `key: &str` | `bool` | `prepare`、每次派生 | 团队能力总开关（建议 key `team.enabled`，key 名待落地确认） |
| `FeatureFlagSdk::get_feature_value` | `key`、`default` | 值 | 需要灰度参数时 | 不做隐式类型转换 |
| `FeatureFlagSdk::eval_feature` | `key` | 求值结果（带原因） | 诊断 | 只读 |
| `FeatureFlagSdk::subscribe` | 处理器 | 订阅句柄 | `prepare` | 开关热切换：关闭时**不**销毁既有成员，只拒绝新建 |
| `SettingsProvider::bind_workspace` | `WorkspaceBinding` | 绑定句柄 | `prepare` | 绑定后才能读配置 |
| `SettingsProvider::read_config` | `&BoundWorkspace`、`Option<ConfigSource>` | 强类型配置 | 启动时快照 | 会话启动时快照捕获，运行期改动不影响本会话 |
| `ConfigSchemaRegistry::register_fields` | `Registration` | — | `prepare` | 注册强类型字段（**不是**任意 key/value） |

**强类型字段**：

| 字段 | 类型/取值 | 默认值 | 说明 |
|---|---|---|---|
| `teammateMode` | `auto` / `tmux` / `in-process` | `auto` | 本期只有 `in-process` 可跑；`tmux`/`iTerm2` 分屏成员 ⛔ 后置（需要独立进程 + IPC 桥 + 跨进程租约） |
| `teammateDefaultModel` | 三态：具体模型 / `inherit`(null) / 未配置 | 未配置 | 未配置回落硬编码默认模型；`inherit` 跟随 leader 模型 |
| `cleanupPeriodDays` | 非负整数 | 30 | `0` 表示禁用会话持久化 |

**环境变量兼容清单**：

| 变量 | 语义 | 状态 |
|---|---|---|
| `CODEAGENT_CLEANUP_ORPHANED_TEAMS_DAYS` | 孤儿团队保留期（天，默认 7；仅接受正数） | 保留为兼容契约，**当前未读取**（无扫描器实现，待落地） |
| `CODEAGENT_CLEANUP_ORPHANED_TEAMS_DISABLED` | 孤儿清理总开关（禁用值 `1`） | 保留为兼容契约，**当前未读取**（待落地） |
| `CODEAGENT_DISABLE_BYPASS_PERMISSIONS_MODE` | 禁用 `bypassPermissions` 模式 | 由 `permission` 插件读取，团队只透传模式选择，不自行判定 |
| `CODEAGENT_MAX_NESTED_AGENT_DEPTH` | 派生深度上限（默认 5） | 由 Task/Subagent 侧读取，团队只透传配额 |
| `CODEAGENT_MAX_RUNNING_SUBAGENTS_PER_SESSION` | 单会话派发上限（默认 10） | 同上；团队不得自建第二份计数 |
| `CODEAGENT3_DISABLE_BACKGROUND_TASKS` / `CODEAGENT3_AUTO_BACKGROUND_TASKS` | 后台总开关 / 自动转后台（约 120 秒） | 由 Task 侧读取；关闭时团队成员一律同步派发 |

**降级/边界**：`FeatureFlagSdk` 不可用或 `team.enabled` 未定义 → 团队能力**默认开启**（只有显式 `false` 才关闭），另记一条 WARN；`read_config` 缺字段 → 用上表默认值，**不**报错；`register_fields` 与 `read_config` 必须成对（注册了才读得到强类型值），团队不得绕过 schema 读任意键；配额类配置取有效正整数，非法值回退默认并记一次告警。

#### 2.11 文件与对象存储：`FileStore`（`codeagent.fs`）/ `StorageService`（`codeagent.storage`）✅

**实现状态**：✅ 已落地（`fs-contracts` + `storage-contracts`）。

**依赖的对外方法**：

| 方法 | 入参 | 返回值 | 调用时机 | 说明 |
|---|---|---|---|---|
| `FileStore::write_text` | `target`、`content`、`intent: FsWriteIntent`、`signal` | `FsWriteOutcome` | 团队档案 `team.json` 写 | `FsWriteIntent::ReplaceIfVersion` 内部即"临时文件 + fsync + rename"；建队首写用 `CreateIfAbsent` |
| `FileStore::read_text` | `target`、`signal` | 内容 + 版本 | 读团队档案 | "读取失败"与"无此团队"必须区分 |
| `FileStore::stat` / `resolve` | 路径 | 元数据 / 规范路径 | 存在性判定、路径归一 | 规范路径用 `resolve`，不自行拼接 |
| `StorageService::append_jsonl` | `path`、`record` | — | 成员消息箱追加 | 单写者文件，追加即原子 |
| `StorageService::read_jsonl` / `flush_jsonl` / `close_jsonl` | `path`、分页 | 记录 / — | 读消息箱、落盘、收尾 | 按需 flush，不每条 fsync |
| `StorageService::save_file` / `read_file` / `delete_file` / `file_exists` | 路径 | — | 团队目录内其它资产 | — |
| `StorageService::open_database` | 路径 | 句柄 | **不用于团队** | 团队数据是 JSON/JSONL，不用数据库 |

**文件布局与"为什么不需要文件锁"**：

- **团队档案** `{config_home}/teams/<teamName>/team.json`：每团队一个文件、**单写者**（只有团队服务写），写走 `ReplaceIfVersion` 原子替换；并发写由版本 CAS 拒绝，而非加锁。临时文件与目标同目录、刷盘、校验版本后原子替换；读失败或档案损坏时保留原件。档案含 `team_id`、`revision`、`leader_id` 与成员表（成员含 `member_id`/`member_agent_id`）。
- **成员消息箱** `{config_home}/teams/<teamName>/mailbox/<recipient>/<sender>.jsonl`：**每 (发送者, 收件人) 一个文件、单写者**——一个成员只写自己的发出文件，任何文件都不存在两个写者；读方按目录扫描 + 每文件只读尾部，消息含 `seq`/`message_id`/`request_id?`/`expires_at?`；已读状态在收件人游标（session-meta `(codeagent.team, mailbox_cursor)` 或 `<recipient>/_cursor.json`），不在消息记录里。
- **心跳不落文件**：本期成员是同进程的，心跳由 `MemberSupervisor`/`TeamBackend` 以**内存阶段记录**维护，数据来源是 `AgentRuntimeService::status()`、`agent-runtime/loop-stage` 与 `session.*` 事件；`15 秒` 更新心跳与迭代进度，失联阈值生成/查询/工具/空闲/退出 = 60/300/600/60/30 秒，超阈值后再给 30 秒缓冲，收到新响应或有进展即取消处置，计时用单调时钟。因此**不存在**"跨进程只能靠共享文件判活"的前提（口径见 §3.1.6.9），**不需要**文件锁，也**不得**引入锁文件或锁机制。
- 结论：单写者 + 原子替换 + 版本 CAS 已覆盖竞态；分屏成员（⛔ 后置）届时才引入"每成员一个租约文件、单写者、原子替换、含 `seq`/TTL/`pid`"，leader 只读。

**降级/边界**：版本冲突 → 重读 + 重放本次变更（有限次），冲突持续则报错给调用方，**不得**覆盖写；读失败（IO/解析）→ 报错并保留原文件，损坏记录不得被"修复"覆盖；团队目录已在 `permission` 插件的系统白名单（`SystemWhitelistEntry::TeamsDir`）内放行，团队**不得**自行扩白名单；`write_text` 的 `signal` 必须透传，便于插件关闭时取消写。

#### 2.12 本 crate 内 `Subagent` 模块（不发布服务槽）✅

**实现状态**：✅ 同 crate 内模块（`subagent` 子模块，归属 Collaboration 插件），不对外发布服务槽。

| 方法 | 入参 | 返回值 | 调用时机 | 说明 |
|---|---|---|---|---|
| `dispatch` | `input: DispatchInput`（带团队参数时含 `team_name`/`member_name`/`color`/`role`） | 派发结果 | `Agent` 工具 executor 内部分流 | 团队参数存在即走团队成员路径：`create_session` + `run_agent` |
| `terminate` | 子代理标识、原因 | — | 成员强制终止 | 团队先 `stop(task_id, cancel_origin)` 再 `terminate`，最后清名册 |
| `resume_stopped` | 子代理标识 | — | 恢复 | 只在 `Stalled` 语义下使用（`Stalled` 仅后台化工具，成员不使用；Task 服务 🟡） |
| 查询类方法 | 子代理标识 | 快照 | 名册对账 | 只读 |

**协作关系**：`Agent` 工具（`ToolDefinition(name="Agent")`，执行体在定义内，由 subagent 子模块注册）是**唯一**的成员派生入口；团队不另建派生工具，也不得重复注册同名工具。团队/子代理的对外方法名以合并设计 §2.6 为准：`AgentTeam::{create_team, disband_team, create_member, send_message, shutdown_member, terminate_member, list_teams, set_member_modes, get_member_detail, resolve_identity, restore_team_context, cleanup_orphan_teams, check_heartbeat}`，`Subagent::{dispatch, terminate, resume_stopped, query_recovery_candidates, batch_recover, get_subagent_result, wait_subagents, list_subagents}`；本模块只在 `dispatch` 内部分流。

**降级/边界**：`dispatch` 是同步受理、异步执行——受理成功不等于成员开始工作，团队必须结合 `run_agent` 的受理回执（`RunAgentReceipt.disposition`）与 `wait_submission` 才能对外报"running"；团队成员**不得**再派生成员（花名册扁平约束）。

#### 2.13 Hook 事件：`SubagentStart` / `SubagentStop` / `TeammateIdle` ✅

**实现状态**：✅ 契约已注册（`hook-management-contracts` 的 `SubagentStartHook`/`SubagentStopHook`/`TeammateIdleHook`）、`hook-management` 插件已挂载；`TeammateIdle` **目前无生产者**，需团队补。

| 钩子 | 契约类型 | 团队 emit 时机 | 说明 |
|---|---|---|---|
| `SubagentStart` | `SubagentStartHook` | 成员 `run_agent` 受理后 | 只对"一轮工作开始"发一次；排队输入重放不重复发 |
| `SubagentStop` | `SubagentStopHook` | 成员 Run 终态（`finish` 之前） | 与任务终态一一对应，保证外部看到"任务终结即成员停止" |
| `TeammateIdle` | `TeammateIdleHook` | 一轮工作结束转 idle 时 | 当前无生产者，属待落地；补齐前外部只能靠 `team.member.status.changed`（该事件当前亦无发射方） |

**降级/边界**：hook 处理器失败只记日志，不阻塞成员流程；hook 事件**不得**携带提示词、模型响应、工具参数与输出、本机绝对路径（§3.1.6.7 日志约束）；`TeammateIdle` 不得依赖 `task.subagent_idle` 作为替代（Task 服务 🟡）。

#### 2.14 工作副本：`session-worktree` ⛔ 桩

**实现状态**：⛔ 桩（"not implemented"）。成员**没有**隔离工作副本，`CreateSessionParams.cwd` 与 leader 相同（或取 `additional_directories`）。

**边界**：并发写同一工作区的冲突由 leader 侧约定规避（同一文件不并行派发；需要隔离时改用普通子代理 + 手工目录）。`session-worktree` 的工作副本能力当前不可用，团队**不得**在文档或代码中假设"成员有独立工作副本"。成员工作副本属后置项。

### 3. 上游依赖方法返回值引用的数据结构（消费视图）

> 以下类型均为上游契约定义、本模块消费的"消费视图"：只列出本模块实际读取/写入的字段，权威定义在对应契约 crate（Task 侧见合并设计 §2.5/§2.6）。未给出具体类型的字段以注释说明，实现时以上游为准。

#### 3.1 Task 服务（🟡 契约已合入设计、代码待落地）

```rust
/// 任务编号：全局唯一，按类型前缀 + 随机标识生成（不透明，本模块只做关联键）
pub struct TaskId(/* 不透明 */);

/// 任务登记句柄（`register` 的返回）
pub struct TaskHandle {
    /// 任务编号
    pub task_id: TaskId,
    /// 执行代次（同任务可多次尝试，恢复/续接复用原 `task_id`）
    pub attempt,
    /// 版本号（终态提交按此 CAS）
    pub revision,
}

/// 任务登记（`register` 的入参；团队成员用 `kind = local_agent`）
pub struct TaskRegistration {
    /// 任务类型；子代理/队友为 `local_agent`，工作流为 `local_workflow`，其余按既有类型映射
    pub kind,
    /// 根会话（配额按它原子预留）
    pub root_session_id,
    /// 任务归属会话（成员会话）
    pub owner_session_id,
    /// 父会话（leader 会话），用于事件双路路由
    pub parent_session_id: Option<SessionId>,
    /// 分支标识（回退按分支取消）
    pub branch_id,
    /// 描述（团队成员用 `member_name`）
    pub description,
    /// 保留策略（默认 30 天归档）
    pub retention_policy,
}

/// 配额预留（按根会话原子预留；会话派发默认 10、深度默认 5）
pub struct QuotaReservation { /* 字段以契约为准 */ }

/// 运行资源（`mark_running` 的入参；子会话/工作树等隔离资源）
pub struct RunningResources { /* 字段以契约为准 */ }

/// 任务快照（`mark_running`/`progress`/`get` 的返回）
pub struct TaskSnapshot {
    /// 任务编号
    pub task_id: TaskId,
    /// 当前代次
    pub attempt,
    /// 执行状态（与团队成员档案状态独立）
    pub status: TaskStatus,
    // 其余字段（mode/quota/lease/起止时间/用量等）以上游契约为准
}

/// 任务执行状态（`Stalled` 仅后台化工具使用，成员不进入）
pub enum TaskStatus {
    /// 已登记未启动（隔离资源尚待启动的子代理）
    Pending,
    /// 运行中
    Running,
    /// 停滞（仅后台化工具：约 30 分钟无活动进入，恢复活动回到 `Running`）
    Stalled,
    /// 正常完成（终态）
    Completed,
    /// 执行失败（终态）
    Failed,
    /// 被停止（终态；原因保留主动终止、系统清理、回退等来源）
    Stopped,
}

/// 任务进度（`progress` 的入参）
pub struct TaskProgress {
    /// 累计用量
    pub usage,
    /// 最近工具
    pub last_tool,
    // 其余字段以契约为准
}

/// 终态结果（`finish` 的入参）
pub struct TaskTerminalResult {
    /// 终态（`Completed`/`Failed`/`Stopped` 三选一）
    pub status: TaskStatus,
    /// 终态原因（`Stopped` 必填）
    pub reason,
    /// 输出引用（宿主任命）
    pub output_ref: OutputRef,
    /// 用量
    pub usage,
}

/// 终态回执（`finish` 的返回）
pub struct TerminalReceipt { /* 已成功写入的终态与事件序号 */ }

/// 停止回执（`stop` 的返回；同一已停止任务保持幂等）
pub struct StopReceipt { /* 字段以契约为准 */ }

/// 取消来源（主动终止 / 系统清理 / 回退等）
pub struct CancelOrigin { /* 字段以契约为准 */ }

/// 停止请求回执（`ExecutionHandle::request_stop` 的返回）
pub struct StopRequested { /* 字段以契约为准 */ }

/// 停止结果（`wait_stopped`/`force_stop` 的返回）
pub struct StopOutcome { /* 静止与否、残留资源 */ }

/// 输出引用（`OutputRef` 由宿主分配；`TaskFile`/`SessionTranscript`/`WorkflowArtifact` 等受控引用）
pub struct OutputRef { /* 不透明；对外经适配器投影为 `output_file` */ }

/// 输出读取选项（`read_output` 的入参）
pub struct OutputReadOptions {
    /// 是否阻塞等待
    pub block: bool,
    /// 阻塞超时（默认 30 秒，上限 600 秒，允许 0）
    pub timeout: Duration,
    /// 起始偏移
    pub offset: u64,
    /// 读取上限（单次不超过 8 MB）
    pub limit: u64,
}

/// 输出切片（`read_output` 的返回）
pub struct OutputSlice {
    /// 内容
    pub content,
    /// 已读字节
    pub bytes_read: u64,
    /// 下次读取偏移（`None` 表示无更多）
    pub next_offset: Option<u64>,
    /// 摘要（保尾 8,000 字符、上限 32,000；空内容标记"无输出"）
    pub summary: Option<String>,
    /// 是否截断
    pub truncated: bool,
    /// 读取时的任务状态
    pub status: TaskStatus,
}

/// 恢复候选（来自本插件 `Subagent::query_recovery_candidates(parent_session)`；
/// 只从**进程内派发台账**里 `Failed` 且失败类型已知的记录算出，本模块只消费展示字段）
pub struct RecoveryCandidate { /* task_id/agent_id/label/status/summary 等以契约为准 */ }
```

#### 3.2 工具运行时（✅）

```rust
/// 工具定义（团队注册 `TeamCreate`/`TeamDelete`/`SendMessage` 时构造；`Agent` 工具由 subagent 子模块构造）
pub struct ToolDefinition {
    /// 工具名
    pub name: ToolName,
    /// 用途说明（供模型理解）
    pub description: String,
    /// 入参 JSON Schema
    pub input_schema: Value,
    /// 执行模式推导（可选）：按入参决定 `Parallel`/`Exclusive`
    pub mode: Option<Arc<dyn Fn(&Value) -> Result<ToolExecutionMode, _>>>,
    /// 执行器
    pub executor: ToolExecutor,
    // 其余字段（如 required_capabilities、output_descriptor）本模块不读取，类型以上游契约为准
    // 注意：工具定义**没有**权限字段，权限由 before/guard/ask 三处承担
}

/// 执行器类型
pub type ToolExecutor = Arc<dyn Fn(ToolExecution) -> ToolRuntimeFuture<'static, ToolBodyOutput> + Send + Sync>;

/// 注册句柄（`register` 的返回；本模块只透传给 `unregister`）
pub struct ToolRegistration { /* 字段由 tool-execution-contracts 定义 */ }

/// 预备调用（`prepare` 的产出，`invoke` 的唯一入参；本模块只透传）
pub struct ToolPreparedCall { /* 字段由 tool-execution-contracts 定义 */ }

/// 执行模式（缺省 `Exclusive`）
pub enum ToolExecutionMode {
    /// 可并行
    Parallel,
    /// 独占
    Exclusive,
}

/// `tool.execute.before` 的决策
pub enum PreToolDecision {
    /// 允许
    Allow,
    /// 拒绝
    Deny { reason: String },
    /// 需要人确认
    Ask { reason: String },
}

/// `tool.execute.guard` 的决策（不能 `Ask`）
pub enum ToolGuardDecision {
    /// 允许
    Allow,
    /// 拒绝
    Deny { reason: String },
}

/// `tool.execute.ask` 的收敛结果（single-claim）
pub enum AskResolution {
    /// 已获批准
    Allow,
    /// 被拒绝
    Rejected { reason: String },
    /// 被取消
    Cancelled,
    /// 无人认领（按拒绝处理）
    Unavailable,
}

/// 工具访问策略（白/黑名单来自 `AgentOptions.tool_policy`）
pub struct ToolAccessPolicy { /* 由 ToolAccessPolicy::new(caller, scope, allow, deny) 构造 */ }

/// 可信调用者（Loop 用 `(agent_context.agent_id, session_id)` 铸造）
pub struct TrustedCaller { /* 提供 agent_id() / session_id() / has_capability */ }
```

#### 3.3 权限与审批（✅）

```rust
/// 审批请求视图（`permission.asked` 的载荷同源）
pub struct AskRequestView {
    /// 请求编号（`POST /api/v{1,2}/permission/{requestID}/reply` 的路径参数）
    pub request_id: String,
    /// 当前状态
    pub state: AskState,
    // 其余展示字段（scope/correlation/presentation）以上游契约为准
}

/// 审批答复（leader 侧提交）
pub struct ReplyAsk {
    /// 请求编号
    pub request_id: String,
    /// 命令编号（同一次交互的关联键）
    pub command_id: String,
    /// 答复选择
    pub choice: ReplyChoice,
    /// 附言
    pub message: Option<String>,
}

/// 答复选择
pub enum ReplyChoice {
    /// 本次允许
    Once,
    /// 始终允许（写规则或切模式）
    Always,
    /// 拒绝
    Reject,
}

/// 审批状态
pub enum AskState {
    /// 待答复
    Pending,
    /// 已批准
    Approved,
    /// 已拒绝
    Rejected,
    /// 已取消
    Cancelled,
    /// 已过期（等价于拒绝）
    Expired,
}

/// "始终允许"计划
pub struct AlwaysAuthorizationPlan {
    /// 效果处理器 id（`settings_rule_grant` / `mode_grant`）
    pub handler_id: String,
    /// 计划入参 schema
    pub plan_schema: Value,
    /// 计划参数
    pub parameters: Value,
    /// 授权摘要（给用户看的一句话）
    pub authorization_summary: String,
}

/// "始终允许"效果状态
pub enum AlwaysEffectState {
    /// 未请求
    NotRequested,
    /// 处理中
    Pending,
    /// 已生效
    Applied,
    /// 未生效
    NotApplied,
    /// 结果未知（需查询兜底）
    OutcomeUnknown,
}
```

#### 3.4 上下文附件（✅）

```rust
/// 附件类型；团队相关变体只有三个（**没有** shutdown_batch）
pub enum AttachmentType {
    /// 团队上下文（名册/角色）
    TeamContext,
    /// 成员消息箱
    TeammateMailbox,
    /// 成员存活状态
    TeammateHeartbeatStatus,
    // 其余变体（含 Steer 等）由上游定义
}

/// 附件（本模块只产出上述三类）
pub struct Attachment {
    /// 附件类型（决定用哪个序列化服务写转录）
    pub attachment_type: AttachmentType,
    // 载荷字段以上游契约为准
}

/// 组装求值上下文（静态 section 的入参）
pub struct AttachmentContext {
    /// 会话标识（**只有会话，没有 agent_id**）
    pub session_id,
    /// 组装类型
    pub collect_type: CollectType,
    /// 已组装消息
    pub messages,
    /// 上下文窗口
    pub context_window,
    /// 模型
    pub model,
}

/// 组装类型
pub enum CollectType {
    /// 会话创建
    SessionCreate,
    /// 会话恢复
    SessionRestore,
    /// 轮次开始
    TurnStart,
    /// 轮次结束
    TurnEnd,
}

/// `context/attachments` 事件的载荷；**累加式**：订阅方 append 后原样返回
pub struct AttachmentsCollectPayload {
    /// 会话
    pub session_id,
    /// 作用域
    pub scope,
    /// 组装类型
    pub collect_type: CollectType,
    /// 已组装消息
    pub messages,
    /// 查询来源
    pub query_source,
    /// 工具调用上下文
    pub tool_use_context,
    /// 本轮输入
    pub input,
    /// IDE 选区
    pub ide_selection,
    /// 附件累加结果
    pub attachments,
}
```

#### 3.5 会话与元数据（✅）

```rust
/// 建会话参数（派生成员时构造）
pub struct CreateSessionParams {
    /// 成员会话 ID（= `member_agent_id`，必须 UUID 形状）
    pub session_id: Option<SessionId>,
    /// 工作目录（本期与 leader 相同）
    pub cwd,
    /// 工作区标识
    pub workspace_id,
    /// 父会话（= leader 会话）
    pub parent_session_id,
    /// 代理标识
    pub agent,
    /// 模型
    pub model,
    /// 权限策略
    pub permission,
    /// 权限模式（成员派生时取当前会话模式）
    pub permission_mode,
    /// 是否把当前会话设为父会话
    pub set_current_as_parent,
    /// 关闭时先销毁的会话
    pub dispose_session_id,
    /// 附加目录
    pub additional_directories,
    /// 是否禁用持久化
    pub disable_persistence,
    /// 透传参数
    pub params: BTreeMap<String, Value>,
}

/// 会话句柄（`create_session`/`open_session` 的返回）
pub struct SessionHandle {
    /// 会话上下文
    pub context: SessionContext,
    /// 代次（用于判别句柄是否失效）
    pub generation,
}

/// 会话上下文
pub struct SessionContext {
    /// 会话 ID
    pub session_id: SessionId,
    /// 当前工作目录
    pub cwd: PathBuf,
    /// 原始工作目录
    pub original_cwd: PathBuf,
    /// 会话项目目录
    pub session_project_dir: PathBuf,
    /// 父会话
    pub parent_session_id: Option<SessionId>,
}

/// session-meta 值（JSON 形状；本模块写入成员归属指针 `{ team_id, team_name, member_id, member_name, color, role }`）
pub type MetaValue = Value;

/// session-meta 写入参数
pub struct SetSessionMetaParams {
    /// 目标会话
    pub session_id: SessionId,
    /// 归属插件名（本模块固定 `codeagent.team`）
    pub plugin_name: String,
    /// 键名（本模块固定 `membership`）
    pub name: String,
    /// 值（成员归属指针）
    pub value: MetaValue,
}
```

#### 3.6 权限模式（✅）

```rust
/// 权限模式（`context-management-contracts`，serde camelCase）
pub enum PermissionMode {
    /// 工作目录内编辑自动放行
    AcceptEdits,
    /// 全部放行（受 `CODEAGENT_DISABLE_BYPASS_PERMISSIONS_MODE` 约束）
    BypassPermissions,
    /// 默认：需要确认时 `Ask`
    Default,
    /// 不问：`Ask` 直接拒绝
    DontAsk,
    /// 计划模式：只读放行、写拒绝
    Plan,
    /// 自动：交分类器
    Auto,
}

/// 模式选择（`set_session_permission_mode` 的入参；字段以上游契约为准）
pub struct ModeSelection { /* session + 目标模式 */ }

/// 自动模式分类器输出
pub enum AutoClassify {
    /// 允许
    Allow,
    /// 拒绝
    Deny,
    /// 仍需人确认
    Ask,
}
```

#### 3.7 成员运行（✅ 逐字）

```rust
/// 成员一轮工作的受理请求
pub struct RunAgentRequest {
    /// 成员会话
    pub session_id: SessionId,
    /// 输入（`{ text, parts }`）
    pub prompt: Prompt,
    /// 代理选项（团队成员用团队身份）
    pub agent_options: AgentOptions,
    /// `None`/`Some(true)` = 插队；`Some(false)` = 排队等当前 Run 结束
    pub steer: Option<bool>,
    /// `None`/`Some(true)` = 交互式；`Some(false)` = CLI/headless；受理时冻结进快照
    pub interactive: Option<bool>,
}

/// 代理选项（团队成员固定 `agent_type = "teammate"`、`source = "team"`）
pub struct AgentOptions {
    /// 成员标识（= 成员会话 ID）
    pub agent_id: AgentId,
    /// 父代理（leader），不得等于 `agent_id`
    pub parent_agent_id: Option<AgentId>,
    /// 成员名
    pub agent_name: String,
    /// 自由标签，Runtime 不解释
    pub agent_type: String,
    /// 系统提示
    pub system_prompt: String,
    /// 团队身份四键：`codeagent.team.name`/`.member`/`.color`/`.role`；参与实例复用比较
    pub extras: AgentExtras,
    /// 工具白/黑名单（团队成员的工具面裁剪落在这里）
    pub tool_policy: Option<ToolPolicy>,
    /// 模型
    pub model: Option<ModelRef>,
    /// 来源（团队成员为 `"team"`）
    pub source: String,
}

/// 受理回执
pub struct RunAgentReceipt {
    /// 提交编号（`wait_submission` 的入参之一）
    pub submission_id: SubmissionId,
    /// 实例编号
    pub instance_id: AgentInstanceId,
    /// 受理结果
    pub disposition: RunDisposition,
}

/// 受理结果
pub enum RunDisposition {
    /// 已开始
    Started { run_id: RunId },
    /// 已排队
    Queued { position: usize },
}
```

---

