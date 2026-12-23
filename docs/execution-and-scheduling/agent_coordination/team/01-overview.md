# 3.1.6 详细设计 — Agent协同插件 · Agent Team（团队）子模块

> 本文是 [Agent协同 · Agent Team（团队）设计](../team.md) 的一部分，包含原设计文档的第 3.1.6.1 节，另含文档元信息与实现状态。各章内容原样保留，章节编号沿用拆分前的设计文档。

> **v2 修订**：本节按仓库当前事实重写。任务契约以《详细设计-内核-执行与调度-Agent协同与Task插件》§2.3.1 / §2.5 / §2.6 / §2.9 为准（早期"后台任务插件"的任务命名不再使用）；团队契约以需求规格 F-TC-01~21 语义为准。旧版中"运行位置探测（tmux/iTerm2 分屏）、心跳文件 + 跨进程文件锁 + 重试退避、身份优先级链（进程内 > 会话级 > 启动参数 > 环境变量）、自建任务运行时、panic 捕获兜底"等表述在 v2 中全部替换：成员存活改为运行时信号 + 内存阶段记录，任务登记改走 `TaskService`，身份改为 `AgentOptions.extras` + session-meta 指针，成员执行形态本期只有 in-process。

> **变更类型**：架构重构 + v2 事实校订——Agent协同插件 Agent Team 子模块 Rust 设计，使用 Rust 语言开发
> **创建日期**：2026-11-24
> **v2 修订日期**：2026-12-07
> **关联文档**：需求规格 `system_spec/内核/执行与调度/Agent协同/系统设计-内核-执行与调度-Agent协同-团队.md`、总体设计（`详细设计-内核-执行与调度-Agent协同插件-总体设计.md`）、任务与协同契约（`function_spec/按分组/Core-Execution/详细设计-内核-执行与调度-Agent协同与Task插件.md`）、工具运行时（`详细设计-内核-工具与扩展-ToolExecutor工具插件.md`）
> **约束**：重构后保持当前已提供的 Agent Team 相关功能语义不变（F-TC-01~21 语义保留，见 §3.1.6.1「2. 实现要点」第 1 条），对外暴露面与需求规格一致
> **文档定位**：本文档是 Agent协同插件 Agent Team 子模块的详细设计，覆盖插件与工程形态、团队档案、成员消息箱、成员身份、成员执行形态、生命周期、存活判定、孤儿回收、审批回流、事件与任务契约；插件总体架构与服务槽清单见总体设计文档。
> **实现状态**：✅ **已交付**（口径见下方「实现状态（2026-12-08）」）。本文 v2 修订期的"⛔ 代码待落地"已过时：团队档案/邮箱/身份/生命周期/关闭/回收/存活判定/审批桥接与四个工具都在本仓落地。任务侧已落地为任务注册表 `TaskJobsService`（服务名 `codeagent.execution.task-jobs`，槽在契约仓 `task-jobs-contracts::services`），插件内以 `TaskRuntimePort` + `TaskJobsRuntime` 适配；它是协同插件的必需依赖（2026-12-14 起），`DisabledTaskRuntime` 桩已删除。

---

> **2026-12-16 修订横幅**：`agent_coordination` 已拆分为 `subagent` + `agent_team` 两个 L2 插件
> （拆分设计见 [docs/superpowers/specs/2026-12-16-agent-coordination-split-design.md](../../../superpowers/specs/2026-12-16-agent-coordination-split-design.md)）。
> 本目录历史章节中的旧名（`agent-coordination` crate、`agent-coordination-contracts`、
> `codeagent.agent.coordination`、「二者共用同一个 `Agent` 工具」的表述）按存档保留：现状以
> 新契约为准——团队插件注册 `TeamCreate`/`Teammate`/`TeamMessage`/`TeamDelete` 四个工具，
> 子代理插件持有 `Agent` 与 `SendMessage`；单 crate「不拆」的裁决被拆分设计取代
> （拆分后 `team/` 不再需要反向调用 `subagent/`，原裁决的前提已消失）。

## 实现状态（2026-12-08）

> **已交付**：契约 crate 在本仓 `crates/core/contracts/agent-coordination-contracts`（`team/{type,api}.rs`），
> 插件 crate 在 `crates/core/plugins/execution-and-scheduling/agent-coordination`（`src/team/` 覆盖 archive/mailbox/identity/location/lifecycle/members/liveness/shutdown/approval/recovery/attachments）；
> catalog/SSOT/边界/测试布局/workspace 门禁全绿。
> **成员形态**：成员是**非阻塞后台轮次 + `MemberLedger` 台账**——`run_agent` 受理后由插件持有的监控任务 `wait_submission`，结算时写档案 `idle`、写邮箱、按需唤醒 leader；leader 不阻塞在成员第一轮上。
> **唤醒链路已在生产装配里接通**：协调器在 `create_team` 与 `restore_team_context` 之后按团队登记 leader 的冻结 `AgentOptions`（`MemberLifecycle::set_leader_options`，裁决 95），结算因此能真的走到 `run_agent(leader_session, steer = Some(true))`；登记缺失时只记 WARN 并跳过唤醒，汇报留在邮箱里等下一轮。
> 唤醒的**团队与 leader 会话都由档案回答**（裁决 96）：`wake_leader` 拿团队名读 `TeamArchive → leader_session`，档案没记录 leader 会话时跳过并记一条 WARN。`codeagent.team`/`membership` 指针**只服务成员身份**（成员会话反查、投递归属与审批绑定），唤醒路径不读它——leader 是主会话本身，宿主不需要先写一条本不必要的身份事实，集成用例只依赖档案。
> **未落地**（保留原文设计，只加状态标注）：tmux/iTerm2 分屏、团队派生成员的工作副本隔离；13 类 `team.*` 事件已声明、其中 5 类已发射（见 [SSE 事件与映射](13-events-and-sse.md)）。逐项见 §3.1.6.10「8. 待落地清单」与实现设计 `docs/superpowers/specs/2026-12-07-agent-coordination-plugin-design.md` §3。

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
| `SessionForkService` | `codeagent.context.session-fork` | `fork_session`、`list_children` | ✅ 已实现（`SessionForkPlugin` 由 bootstrap 挂载）；团队不依赖它 |
| `ContextAttachmentsService`（插件 `context_assembly`） | `context-attachments` | `register_static_section` / `unregister_static_section`、`register_attachment_serialize_service`、`static_attachments`、`serialize_attachment` | ✅ |
| `SessionPermissionModeSwitchService` / `…QueryService` | `codeagent.permission.session_mode` / `codeagent.permission.session_mode.query` | `set_session_permission_mode(ModeSelection)`、`get_session_permission_mode(session_id)`、`restore_session_permission_mode`、`remove_session_permission_modes` | ✅ |
| `PermissionApprovalService` | `permission_approval` | `CreateAskRequest`、`AskRequestView`、`ReplyAsk{request_id, command_id, choice}` | ✅ |
| `FeatureFlagSdk` | `codeagent.feature-flags` | `is_on(key)`、`get_feature_value(key, default)`、`eval_feature(key)`、`subscribe()` | ✅ |
| `SettingsProvider` | `codeagent.settings.provider` | `bind_workspace(WorkspaceBinding)`、`read_config(&BoundWorkspace, Option<ConfigSource>)` | ✅ |
| `ConfigSchemaRegistry` | `codeagent.settings.registry` | `register_fields(Registration)`（强类型字段注册） | ✅ |
| `FileStore`（插件 `fs`） | `codeagent.fs` | `write_text(target, content, FsWriteIntent, signal)`、`read_text`、`stat`、`resolve` | ✅ |
| `StorageService`（插件 `storage`） | `codeagent.storage` | `save_file` / `read_file` / `delete_file` / `file_exists`、`append_jsonl` / `read_jsonl` / `flush_jsonl` / `close_jsonl`、`open_database` | ✅ |

### 1. 整体实现策略

> **实现状态**：✅ 本节描述的能力已在 `agent_coordination` 插件的 `team/` 子模块落地（档案/邮箱/身份/位置/生命周期/成员台账/存活/关闭/审批/回收/附件静态段）。13 类 `team.*` 事件已声明、其中 5 类已发射。**未落地**的只有：tmux/iTerm2 分屏、团队派生成员的工作副本隔离。

本子模块负责内核执行与调度层中"有身份的长期多智能体协作"能力——团队档案（磁盘事实源）+ 成员消息箱（通信）+ 成员身份（隔离）+ 成员生命周期/存活判定/回收 + 协商关闭与强制终止 + 高危操作委托审批。落点是 `agent_coordination` 插件 crate 内的 `team/` 子模块，与 `subagent/` 子模块并列；对齐合并设计时该 crate 归入 Collaboration 插件（`codeagent.execution.collaboration`，包 `agent-collaboration`）承载 Team 部分，任务侧由 Task 插件（`codeagent.execution.task`，包 `agent-task`）独立发布 `TaskService`。

1. **插件目录与包名**：交付形态是**单个 crate**——`crates/core/plugins/execution-and-scheduling/agent-coordination/`（目录名用**连字符**），包名 `codeagent-plugin-agent-coordination`，`package.metadata.codeagent` 声明 `domain = "execution-and-scheduling"`、`plugin_id = "agent_coordination"`、`logical_plugins = ["agent_coordination"]`；`contracts/core-plugins.json` 已从预留改为 `delivery: "mvp"`、`package: "codeagent-plugin-agent-coordination"`，**不再**生成 `ReservedPortContract`（预留期的 `codeagent.agent.coordination.v0` 已作废）。入口固定为 `src/plugin.rs`（Cordis 适配：`Factory`/`Activation`、`prepare`/`inject`/`apply`、`context.provide`、`context.defer` 注销），另有 `src/plugin/factory.rs`、`src/descriptor.rs`（`core_plugin_catalog::find("agent_coordination")`）与 `src/lib.rs` 重新导出。**不拆成 `agent-task` / `agent-collaboration` 两个包**：单 crate 由"一个 plugin 一个 directory"的 catalog 规则、边界门禁与 SSOT 门禁共同决定；合并设计的两包形态是目标态，本轮不采用。
2. **发布服务槽**：本插件发布两个服务槽。`AgentCoordinationService`（`Service::NAME = "codeagent.agent.coordination"`，**没有 `.v0` 后缀**）持两个领域端口 `subagent: Arc<dyn Subagent>` 与 `team: Arc<dyn AgentTeam>`；`SubagentMetadataService`（`codeagent.agent.subagent-metadata`）只持 `metadata_store: Arc<dyn SubagentMetadataStore>`，供 `session.children` 等只读消费方按标识读 `agent-<id>.meta.json`，不必依赖整个协同服务。`TaskService`（`codeagent.execution.task`）不在本插件，仍归 Task 插件（未落地）。团队端口的方法名以契约 crate 为准（13 个，见 §3.1.6.4 §2.2）：`create_team` / `disband_team` / `create_member` / `send_message` / `shutdown_member` / `terminate_member` / `list_teams` / `set_member_modes` / `get_member_detail` / `resolve_identity` / `restore_team_context` / `cleanup_orphan_teams` / `check_heartbeat`（合并设计的 `disband_team`/`create_member`/`get_member_detail`/`shutdown_member` 旧命名不再使用）。`team/` 与 `subagent/` 在**同一个 crate** 内：成员 = 普通子代理 + 跨轮团队身份，二者共用同一个 **`Agent` 工具**（`ToolDefinition(name="Agent")`，执行体在插件内），带团队参数时在执行体内分流为成员派发——拆成两个 crate 会迫使 `team/` 通过服务槽反向调用同插件的 `subagent/`，既违反"插件内不得自建服务回环"也丢失类型化 `DispatchInput`。
3. **任务登记走 `TaskService`**：成员派发时 `register(ctx, TaskRegistration, QuotaReservation?) -> TaskHandle`，登记内容含归属（`root_session_id` / `owner_session_id` / `parent_session_id` / `branch_id`）、`kind = local_agent`（队友与子代理同型，工作流为 `local_workflow`）、描述与保留策略；`TaskHandle` 携带 `TaskId` 与 `attempt`，`TaskId` 全局唯一（按类型前缀 + 随机标识生成），子代理的 `TaskId` 等同于 `AgentId`。登记成功后立刻 `mark_running(handle, RunningResources)`（隔离资源尚待启动的成员允许短暂停在 `Pending`），运行中 `progress(handle, TaskProgress)`，终态 `finish(handle, TaskTerminalResult)`，读输出 `read_output(ctx, TaskId, OutputReadOptions)`。**状态机为 `Pending → Running → Completed | Failed | Stopped`**；`Stalled` 仅用于后台化工具（无活动约 30 分钟进入、恢复活动回 `Running`），成员不使用。配额用 `QuotaReservation` 按根会话原子预留（会话派发默认 10、嵌套深度默认 5），不再由团队自建槽位计数。清理交给宿主与 `TaskSupervisor`：父代理执行结束清理其命令与前台子代理、会话关闭撤销派发、回退按父会话/分支取消、进程退役按类型移交或回收；团队不自己扫描或重建任务，恢复候选只经 `Subagent::query_recovery_candidates` / `recover` 取得。降级规则（代码待落地期间）：任务不可用 → 成员按同步方式执行；不登记任务 → 只保留会话转录可查，不产生 `task.*` 事件与并发计数。
4. **依赖只能经服务槽**：任何跨插件能力都只能经 §3.1.6.1 上游服务槽表取得，通过 `ServiceRef` 的 `call` / `call_async` 调用；不持有上游插件的具体类型，不 import 上游插件 crate，不做全局单例。`TaskService` 与本模块是单向依赖：`TaskService` 不反向依赖团队；终止走 `ExecutionHandle`（`request_stop` / `wait_stopped` / `force_stop`）多态分发。
5. **隔离三层**：① 会话级——按 `session_id` 隔离内存态（档案缓存、邮箱视图、成员身份反查、审批等待、识别色分配），单会话至多一支队伍，多团队按会话命名空间互不可见、不支持跨团队通信；团队档案按工作区与会话隔离（`TeamManifest` 带 `team_id` 与 `leader_id`）。② 团队级（磁盘目录级）——`{config_home}/teams/<teamName>/` 是硬隔离边界，团队与成员名先规整、冲突时生成唯一名；该目录已在 `permission` 插件的系统白名单 `SystemWhitelistEntry::TeamsDir` 中放行。成员工作副本（worktree）尚未接入：会话级的 `session-worktree` 已实现，但团队派生成员时仍不建立副本，因此本期没有项目级工作副本隔离，成员与 leader 共用同一 cwd。③ 进程级——8 色调色板常量、失联阈值表、feature flag 快照只读；不跨进程共享可变状态，也不依赖进程内全局锁。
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
| 5 个 V2 接口、13 类 SSE 事件 | REST 已在插件内注册；13 类事件已声明，其中 5 类已发射并登记进事件目录，其余 8 类缺事实来源（见 [SSE 事件与映射](13-events-and-sse.md)） |
| 高危操作委托 leader 审批 | 复用 `tool.execute.before` / `tool.execute.ask` + `PermissionApprovalService`，不自建判定链（见第 9 条） |
| 团队成员不得再创建成员（花名册扁平） | 成员的工具策略 `tool_policy` 不授予 `Agent` 工具的团队参数分支（即不进 `Subagent::dispatch` 的团队分流）；普通子代理不受限 |

2. **实现状态总表**（Team 侧已交付，Task 侧仍待落地；逐条状态见下表，服务槽状态列见 §3.1.6.11）：

| 能力 | 状态 |
|---|---|
| 任务注册表 `TaskJobsService`（`codeagent.execution.task-jobs`）+ 任务运行时端口 | ✅ 已落地；本插件按 `TaskRuntimePort` + `TaskJobsRuntime` 适配，服务槽是必需依赖（2026-12-14 起） |
| Team 子模块（含 in-process 成员、成员台账） | ✅ 已落地（catalog `delivery: "mvp"`，服务槽 `codeagent.agent.coordination`） |
| tmux / iTerm2 分屏成员 | 🟡 设计见[分屏成员后端](20-split-pane-backend.md)：后端枚举、探测与 `auto` 决策、启动器命令构造、租约判定与降级状态跨派生保留已落地（S1）；成员宿主进程、巡检结算与端到端执行 ⛔ 未落地（S2/S3） |
| `fork_session`（继承型子代理） | ✅ 已实现；团队不使用 |
| `list_children` | ✅ 已实现；团队不据此扫子会话 |
| `session-worktree`（成员工作副本） | 会话级已实现；团队派生未接入，成员与 leader 共用 cwd |
| 工具运行时、agent-runtime v2、会话、权限、审批、附件、特性开关 | ✅ 已落地 |
| 团队 13 类事件、5 个 REST、`task.*` 事件投影 | ✅ REST 已注册；13 类事件已声明、5 类已发射（状态/档位/终止、收件箱消息、团队删除）并登记进事件目录，其余 8 类待事实来源 |

3. **成员执行形态**：本期唯一形态是 in-process——成员是同进程内由 `AgentRuntimeService::run_agent` 驱动的实例。派生链路固定为：模型调用 **`Agent` 工具** → 其执行体（`ToolDefinition.executor`）内识别团队参数 → `Subagent::dispatch` → `TaskService.register` + `create_session` + `run_agent`。**成员的执行生命周期（创建到退出）= 多个工作轮次**，每个工作轮次 = 一次 `run_agent` + `wait_submission`；run settle 后成员进入 `idle`（档案状态），若该成员仍有活动 Task，`Task` 仍处 `Running`——两者独立。会话 ID 就是成员的 `agent_id`（`create_session(session_id=member_agent_id, parent_session_id=leader_session)`），`AgentOptions` 必须与首次逐字段一致（含 `extras`、`source`），否则 `AgentError::AgentOptionsConflict`，因此改身份必须先 `dispose` 再重建；唤醒 = 对同一会话再次 `run_agent`；运行中插话 = `run_agent(steer = Some(true))`，在下一轮 `TurnStart` 的 `context/attachments` waterfall 以 `steer` 文本附件注入（只注入 `prompt.text`）。取消是 Run 级，`abort(session_id)` 不结算排队输入；`dispose(session_id)` 把排队输入结算为 `NotProcessed(Closing)`。实例不自动回收，终态后必须显式 `dispose`。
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
6. **auto / tmux / in-process 降级**：决策链与显式请求的可操作拒绝已按[分屏成员后端](20-split-pane-backend.md) §5 落地（S1）：探测只读一份启动期快照，`auto` 按"已降级 → 宿主未配置 → 非交互 → tmux → iTerm2 → 外部 tmux → 降级"顺序解析，降级原因写到会话状态并在下一次派生短路。成员宿主（独立进程 + 控制通道 + 租约）尚未接通，装配以 `host_configured = false` 解析：`auto` 仍恒命 in-process 并记录降级原因，显式 `tmux` / `iterm2` 返回带 `hint` 的 `UnsupportedRuntime`，**绝不**静默改走 in-process。`--agent-teams` / `CODEAGENT3_EXPERIMENTAL_AGENT_TEAMS` 任一开启即启用团队能力（默认开启；显式 `team.enabled=false` 时关闭）。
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
8. **孤儿回收（四条件 Rust 化）**：三时机——会话退出（宿主清理收尾本会话登记团队）、用户主动解散（`disband_team`）、下次启动（扫 `{config_home}/teams`）。四条**同时**成立才回收：① 档案可解析（`serde_json::from_str` 成功；解析失败只记录，不删、不覆盖）；② 不属于当前会话；③ 无活跃成员——in-process 下为 `AgentRuntimeService::status(member_agent_id)` 不为 `Busy`/`Running` 且该成员无活动 Task（分屏形态为"无活跃分屏成员"）；④ 超保留期（默认 7 天，`CODEAGENT_CLEANUP_ORPHANED_TEAMS_DAYS` 只接受正数）。回收顺序：先处理已登记工作树（团队派生尚未建副本，跳过并记录待处理）→ 清团队目录 → 任务记录默认按 30 天保留策略归档或删除；回收须核验目录归属、后端存活与有效变更，无法确认时记录待处理并独立处理其他队伍。**宁可留下残留，也不得误删仍在使用的团队**。`CODEAGENT_CLEANUP_ORPHANED_TEAMS_DISABLED`（禁用值 `1`）保留为兼容契约，标注"当前未读取"。
9. **权限逐次判定**：成员**每个**工具调用都走 `ToolRuntimeService` 管线，不做成员级缓存、不自建判定链。判定入口是 `tool.execute.before` waterfall（`PreToolDecision::{Allow, Deny{reason}, Ask{reason}}`），guard 走 `tool.execute.guard`（只有 `Allow`/`Deny`，不能 `Ask`），`Ask` 经 `tool.execute.ask` single-claim waterfall 转 `PermissionApprovalService`；`PermissionApproval` 发 `permission.asked` SSE，回填走 `POST /api/v{1,2}/permission/{requestID}/reply`，choice 为 `Once | Always | Reject`，**无应答按拒绝**（`Pending → Unavailable → Deny`）。成员按 leader 模式、路径白名单与团队授权裁剪能力；强制计划时只授予规划能力，批准与计划版本绑定，批准后按真实权限模式重新装配。请求经 leader 路由，界面可见成员名与颜色；单次允许、持久同类规则、拒绝、无答复各自记审计，后两类向成员返回拒绝。调用者身份由 Loop 用 `(agent_context.agent_id, session_id)` 铸造的 `TrustedCaller` 提供，白/黑名单来自 `AgentOptions.tool_policy`。已知缺口：`handle_tool_execute_ask` 的 `tool_request()` 当前写死 `agent: None`，需由 ask 发起侧用 `TrustedCaller.agent_id` 解析填充（待修），否则 `PendingPermission.agent_id/agent_name/agent_color` 为空，界面无法标注成员。
10. **事件、REST 与任务契约**：Task 与子代理维持 `task.started`、`task.progress`、`task.notification`、`task.subagent_idle`、`message.part.delta` 的原字段与触发语义；`task.notification` 对外发送 `completed/failed/stopped`，读取端兼容已有 `aborted`，`sessionID` / `task_id` / `output_file` / `foreground` / `cancelled` 由兼容映射生成。终态事件与给模型的收件分开投递，outbox 用 `(task_id, attempt, event_kind, destination)` 去重并按目标顺序发送；父会话收件在同一键上原子写入，注入前再确认父级存在、分支有效且未被回退或同步消费；每轮按 5 条及约 32,000 字符取通知，硬封顶 200 条及 160,000 字符；通知摘要默认保尾 8,000 字符、上限 32,000，空内容标"无输出"。事件投影标记（前台同步完成／是否计数／是否主动取消／是否恢复）由 Task 事件投影生成，**不是一个可构造的结构体**。后台普通子代理计入直接父级活动数，首个归零变化发布 `task.subagent_idle`。团队事件共 13 类（`core-wire::events::team`）：`team.member.mode.changed`、`team.member.status.changed`、`team.member.terminated`、`team.deleted`、`team.inbox.message`、`team.permission_request`、`team.permission_response`、`team.plan_approval_request`、`team.plan_approval_response`、`team.permission_update`、`team.mode_set_request`、`team.sandbox.permission.request`、`team.sandbox.permission.response`（注意 `team.permission_request` 用下划线、`team.sandbox.permission.request` 用点号），以档案 `revision` 或 `messageId` 关联去重，事件缺失时从档案或邮箱重读；退出原因保持正常退出／被强制终止／团队解散三种。发射路径是 Cordis 事件 `PluginRunContext::emit::<E>()`（插件内唯一出口 `team::events::TeamEventSink`）+ 插件自己的 `EventMapping` 公开投影，**不引入事件总线 trait**，也不再经 bootstrap 组合根。当前已发射 5 类（成员状态 / 档位 / 终止、收件箱消息、团队删除）并经映射登记进事件目录；其余 8 类在事实来源落地前不发射、不登记，逐类条件见 [SSE 事件与映射](13-events-and-sse.md)。REST 共 5 个（`team.list`、`team.set_member_modes`、`team.member.shutdown`、`team.member.terminate`、`team.sendMessage`），其中退出请求确认与真正退出结果分别返回；`create_team`、`disband_team`、`get_member_detail` **没有 REST 契约**，只经工具（`TeamCreate` / `TeamDelete`）或 `AgentTeam` 端口内部调用；`team.list` 返回裸数组且无 leader 字段。Hook 侧：`SubagentStart` / `SubagentStop` 在成员启动与终止时 emit，一轮工作结束转 idle 时 emit `TeammateIdle`（该 Hook 已注册但 ⛔ 目前无生产者）。附件侧：提供方类型 `teammate_mailbox`、`team_context`、`teammate_heartbeat_status` 已存在（**没有** shutdown_batch），邮箱排空走 `context/attachments` waterfall，常驻上下文走 `register_static_section`；未 `register_attachment_serialize_service` 的附件不进入模型请求。

---

