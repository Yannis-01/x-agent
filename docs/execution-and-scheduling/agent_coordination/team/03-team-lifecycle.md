# Agent协同 · Agent Team 设计：团队创建、审批委托与优雅关闭

> 本文是 [Agent协同 · Agent Team（团队）设计](../team.md) 的一部分，包含原设计文档的第 3.1.6.3 节的「1. 团队创建与成员派生」至「3. 成员优雅关闭与强制终止」。各章内容原样保留，章节编号沿用拆分前的设计文档。

## 3.1.6.3 关键实现逻辑

### 1. 核心流程图——团队创建与成员派生流程（成员登记为后台任务）

> **实现状态**：✅ 建队与成员派生的编排链已落地（`ToolRuntimeService`、`Subagent` 端口、`SessionService`、`SessionMetaService`、`AgentRuntimeService` 均 ✅）；团队侧（档案/邮箱/身份/生命周期/成员台账/关闭/回收/存活/审批桥接）同样 ✅。**未落地**只有：13 类事件、5 个 REST、fork、分屏、工作副本隔离、附件瀑布 Mapper。任务登记一侧已由任务注册表 `TaskJobsService`（服务名 `codeagent.execution.task-jobs`，包 `codeagent-plugin-task-jobs`）提供，插件内以 `TaskRuntimePort` + `TaskJobsRuntime` 适配；它是必需依赖（2026-12-14 起），`DisabledTaskRuntime` 桩已删除。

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
10. **成员身份 = `AgentOptions.extras` 冻结快照**：`agent_type = "teammate"`、`source = "team"`、`extras = { "codeagent.team.name", "codeagent.team.member", "codeagent.team.color", "codeagent.team.role" }`。身份的守护由本插件注册的 `agent-runtime/input-admission` 监听器承担：它只对来源为团队/子代理（或带团队 `extras` 键）的实例，比较请求与实例当前的身份字段，不一致返回 `AgentError::AgentOptionsConflict`——**改身份（改名/改色/改角色）必须 `dispose` 后重建实例**。`model`、`system_prompt`、`tool_policy` 等运行期旋钮不在此列，由 Runtime 的默认合并规则刷新（下一个 Run 生效）。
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
    SG->>AR: run_agent(RunAgentRequest{ session_id = member_session, prompt, agent_options{ extras 四键 + agent_type="teammate" + source="team" }, steer: None })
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
7. **成员身份写进 `AgentOptions.extras`，且由本插件的准入监听器守护**：四个键一起构成身份快照；身份字段变化会被准入监听器判为 `AgentError::AgentOptionsConflict`，所以改身份必须 `dispose` 重建。这条约束反过来要求成员名、颜色、角色在派生时**一次定死**。运行期旋钮（`model`、`system_prompt`、`tool_policy`）不在守护范围内，可被后续输入刷新。
8. **名册先落、失败要回滚**：`TeamManifest` 的成员表是"成员是否在册"的唯一事实源，派生失败必须回滚成员条目与邮箱绑定（best-effort，失败记原因），否则会留下永远无法终止的幽灵成员。名册提交同样走"刷盘 + `revision` 校验 + 原子替换"，`revision` 也是事件去重与并发提交冲突判定依据。
9. **归属指针写在 `create_session` 之后**：`set_session_meta` 要求会话处于 Active（否则 `MetaError::NotActive`）；指针随转录恢复、跨进程可读，是"给定会话反查身份"的唯一依据——`AttachmentContext` 里拿不到 `agent_id`，附件处理器只能靠它反查。
10. **团队上下文注入面有两个**：①`ContextAttachmentsService::register_static_section(name, provider)`——每次请求按当前 `AttachmentContext` 求值、不落转录、有 token 预算，放"名册 + 当前成员清单"；②`context/attachments` waterfall（`AttachmentsCollectEvent`，累加式）——做有副作用的排空，如读 `TeammateMailbox`、处理成功后推进收件人游标（游标只由收件人写，不写发送者分片）。内置的提供方类型 `teammate_mailbox` / `team_context` / `teammate_heartbeat_status` 已存在；附件要进入模型请求必须 `register_attachment_serialize_service(subtype, ..)`，没有登记的附件不发给模型。
11. **队列没有优先级**：Runtime 的插队/followup 队列都是 FIFO，**投递哪一条由团队侧选择**（成员空闲时按"用户插话 → 整体终止 → 成员终止 → 退出请求 → 计划审批结论 → 未读来信（leader 优先、同级按顺序）→ 自主领任务 → 等待"挑下一条），不要把优先级写进 Runtime 队列。
12. **事件通路**：团队事件由 `ctx.emit::<E>()` 发出（插件内唯一出口 `team::events::TeamEventSink`），经插件自己的 `EventMapping` 公开投影映射成 SSE，不经过 bootstrap 组合根。13 类 `team.*` 已声明，其中 5 类（`team.member.status.changed`、`team.member.mode.changed`、`team.member.terminated`、`team.inbox.message`、`team.deleted`）已发射并登记进事件目录；其余 8 类缺事实来源，见 [SSE 事件与映射](13-events-and-sse.md)。事件以档案 `revision` 或消息 ID 去重；发布失败只记日志，界面靠查询接口恢复。
13. **会话清理由宿主与 `TaskSupervisor` 承担**：父代理执行结束清理其命令与前台子代理；会话关闭撤销该会话的派发；回退按父会话与分支边界取消。团队侧只登记"名册条目 + 指针 + 任务"的收敛动作，不自建清理队列。

### 2. 核心时序图——成员高危操作委托 leader 审批

> **实现状态**：✅ 判定链与审批代理均已落地（`permission` 插件四层判定 + `permission-approval` 的 `PermissionApprovalService` + `permission.asked/replied` SSE + `POST /api/v{1,2}/permission/{requestID}/reply`）。成员询问的路由已经接通：Agent Runtime 在准备成员的工具调用时把继承树写进 `CallContext.inheritance_tree`，工具运行时复制到 `ToolCallOrigin`，审批插件读取并冻结进请求；bootstrap 的 `permission_event_mappings` 在父标识非空时把 `permission.asked` 路由到根节点（leader）会话，leader 界面因此能收到成员的审批卡片；没有带入继承树时保持成员自己的会话路由。🟡 **剩余缺口**是成员身份的展示接线——`permission-approval` 侧 ask 处理器（`handle_tool_execute_ask`）的 `tool_request()` 目前写死 `agent: None`（见关键点 4），`agent_id/agent_name/agent_color` 仍为空。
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

