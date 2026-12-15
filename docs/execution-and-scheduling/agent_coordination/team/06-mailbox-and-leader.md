# Agent协同 · Agent Team 设计：成员通信、空闲汇报与 leader 行为控制

> 本文是 [Agent协同 · Agent Team（团队）设计](../team.md) 的一部分，包含原设计文档的第 3.1.6.3 节的「4.2 成员通信」至「5.2 leader 行为控制」。各章内容原样保留，章节编号沿用拆分前的设计文档。

### 4.2 核心时序图——成员通信（消息箱投递）

> **实现状态**：✅ 邮箱读写已落地（`team/mailbox.rs` 的 `append`/`pending`/`mark_read` + 收件人游标）；承载能力 ✅ 已落地：`StorageService::append_jsonl` + `FileSystemService::list_dir` + `SessionMetaService` 游标。✅ `team.inbox.message` 已由 `TeamCoordinator::send_message_as` 在邮箱写入确认后发射，并按进程级全局流登记进事件目录。

每个收件人有一个**独立持久邮箱**目录，目录内按发送者分片为追加文件：`{config_home}/teams/<team>/mailbox/<recipient>/<sender>.jsonl`。**每个分片文件只有一个写者（该发送者）**，因此**不需要文件锁、不需要重试、不需要退避**；读方按目录扫描，每个分片只读尾部即可拿到新消息。消息记录字段：`seq`（该分片内的存储序号，单调递增）、`message_id`、`sender`、`received_at`、`body`、`summary`（5–10 词预览）、`color`，协议消息另含 `request_id`、`category`、`expires_at`。跨分片按 `(received_at, sender, seq)` 归并即得收件人视角的到达顺序。**已读状态不在消息记录里**——它属于收件人，另存游标（见 [数据模型：已读游标](11-data-model.md)）。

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

4. **已读与不重复处理（F-TC-09）**：一条消息一旦标记已读，即使后续处理失败也不得再作为新消息出现；**邮箱读失败与无新消息必须分开**（读失败报失败，不得当成"没有新消息"）；读取后**先交给执行端处理，处理成功才推进收件人游标**（处理失败不推进，宁可重复投递一次，也不丢消息）。游标内容 `{ "<sender>": { last_read_seq, read_at } }`，落点见 [数据模型：已读游标](11-data-model.md)；`seq <= last_read_seq` 即视为已读，已读项不重新出现。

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

7. **`team.inbox.message` 是唯一消息事件**：字段 `team_name` / `recipient_name` / `sender_name` / `message_text` / `timestamp`（全 `String`，`#[serde(deny_unknown_fields)]`）。该事件**没有 `sessionID` 字段**（13 类里多数有、它没有），界面只能按 `team_name` 归属，不能按会话过滤；✅ 已由 `TeamCoordinator::send_message_as` 在邮箱写入确认后发射，按进程级全局流登记进事件目录。事件按消息 ID 与档案版本去重，事件缺失时从邮箱重新读取；发布失败只记日志，不阻塞写入。

8. **消息不触发成员启动（除规定的唤醒）**：v2 没有"任意投消息即唤醒成员"的机制。普通汇报在 leader 无运行中工作时才触发唤醒，摘要约 120 字符；发给其他成员的消息、协议类消息、以及 leader 正在执行时的来信都不唤醒，后者留待下一轮且不得丢失。向可恢复的异步代理（子代理）发送时走 `Subagent::send_message` 的路由：运行中的记录排队到下一轮（`queued = true`），已收场的记录开新一轮（`SubagentRecovery::deliver`，受理即返回）；`Pending` 的记录固定拒绝。

9. **通信不越团队边界**：单会话至多一支队伍（F-TC-02），路径中的 `<team>` 是硬边界；不存在跨团队通信，`sender` 必须是在册成员或 `"user"`（REST 的 `senderName` 缺省值）。共享工作清单按 team ID 独立存储，清单数字 ID 与运行时 Task ID 只能通过显式关联字段互查。

### 5. 核心时序图——成员空闲汇报与 leader 唤醒

**实现状态**：✅ Team 侧已落地——成员 run settle 后由 `MemberLifecycle` 写档案 `Idle`、写邮箱 `idle_report`、按需唤醒 leader（后台轮次由 `MemberLedger` 记账；leader 的冻结选项由协调器在建队/恢复上下文时登记，因此唤醒是**生产装配里真的会发生的调用**，不是只在单元用例里可达）；Task 侧 ✅ 已落地（`TaskJobsService` 是必需依赖，插件内 `TaskRuntimePort` + `TaskJobsRuntime` 适配真实注册表）。`session.idle` 事件 ✅ 已落地。唤醒的断言落在 leader 会话上：`tests/plugin.rs` 的 `settling_a_member_round_wakes_the_idle_leader` 要求一条 `run_agent(leader_session, steer = Some(true))`。

**团队与 leader 会话的来路（裁决 96）**：唤醒以团队名为入参，leader 会话由 `TeamArchive::load(team_name) → leader_session` 给出；档案没记录 leader 会话（旧档案/建队未完成）时跳过唤醒并记一条 WARN。`codeagent.team`/`membership` 指针**只服务成员身份**（成员会话反查团队、投递归属校验、审批绑定），**唤醒路径不读它**——leader 是主会话本身，把唤醒建在指针上等于要求宿主先写一条本不必要的身份事实。因此"宿主必须先写 leader 指针"这条前置条件**不存在**：集成用例只用档案，唤醒仍然可达。

**业务骨架（原样保留）**：成员一轮工作结束 → 转 idle → 把结构化 `idle_report` 写进 leader 邮箱 → leader 新轮排空邮箱时看到它，据此决定"给新指令 / 不发指令 / 请求关闭"。

**v2 实现骨架（逐段可执行）**：成员 run settle → `AgentRuntimeService` 把实例置 `Idle`（实例保留，不自动回收）→ 团队以 CAS 原子写档案 `idle` + 上一轮摘要 → 写邮箱记录（`seq`/`message_id`）→ emit `TeammateIdle` hook → emit `team.member.status.changed(member_status = idle)` → 团队读档案取 `leader_session`（裁决 96）→ 用 `AgentRuntimeService::status(leader_session)` 判 leader 是否 `Idle` → `run_agent(leader_session, steer = Some(true))` 唤醒 leader 新轮 → leader 新轮的 `context/attachments` 瀑布把 `TeammateMailbox` 附件注入上下文。

**成员执行生命周期与任务的关系**：同进程成员把**多个工作轮次维持在同一个成员执行生命周期**中。每一轮经 `TaskRuntimePort::register(TaskRegistration{ kind = LocalAgent, root_session_id / owner_session_id = leader 会话, parent_session_id = Some(leader 会话), description = "<成员名> round", counts_as_subagent = false })` 登记**这一轮**的任务；**一轮结束时本轮任务按终态结算、档案状态转 `idle`**——任务执行状态（`Running → Completed | Failed | Stopped`）与成员状态（`running`/`idle`/`shutdown_requested`）互相独立，`Member.task_id` 是最近一轮的编号。终止先于结算时任务由 `stop(ctx, TaskId, CancelOrigin)` 收场；任务运行时不可用时本轮不登记任务，`task_id` 为 `None`。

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
        Note over RT: 插队队列 → 下一轮 TurnStart 以 `steer` 文本附件注入 prompt.text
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
6. **`team.member.status.changed`**：✅ 已落地——`LifecycleLayer::spawn_member` 发 `running`、`finish` 发 `idle`、`ShutdownCoordinator::request_shutdown` 发 `shutdown_requested`，由插件内唯一出口 `TeamEventSink` 发射并经插件自己的公开投影登记为会话级事件。`member_status` 取 `running`/`idle`/`shutdown_requested`，事件以**档案版本或消息 ID** 关联去重。
7. **唤醒动作 = 对 leader 会话 `run_agent`**：leader 已 `Idle`，理论上无活动 Run，插队与排队等价；仍显式给 `steer = Some(true)`，语义固定、不依赖缺省。本次请求的身份字段必须与 leader 实例当前身份一致（`agent_id`、`parent_agent_id`、`agent_name`、`agent_type`、`source`、`extras`），否则本插件的准入监听器返回 `AgentError::AgentOptionsConflict`，唤醒按「跳过 + WARN」降级。摘要约 **120 字符**，执行中的来信留到后续处理。
8. **唤醒 prompt 只放一句摘要，消息体走附件**：插队输入只注入 `prompt.text`（`steer` 附件），消息体由同轮 `context/attachments` 的 `TeammateMailbox` 附件承载——避免同一内容注入两份、也避免撑爆 prompt 预算。
9. **消息注入靠附件，且必须登记序列化服务**：`teammate_mailbox` 附件写进会话的只有渲染好的文本；它要进入模型请求，必须 `ContextAttachmentsService::register_attachment_serialize_service("teammate_mailbox", ...)`，没有登记的附件不发给模型（见 §6）。
10. **成员空闲处理顺序（按合并设计 §2.3.3-4）**：用户插话 → 整体终止 → 成员终止 → 退出请求 → 计划审批结论 → 未读来信（leader 优先，同优先级按顺序）→ 自主领任务 → 等待。**投递由团队侧选择下一条消息；Runtime 队列是严格 FIFO、没有优先级**——"leader 优先"是团队在写邮箱/排队时的选择，不是给 `run_agent` 传入的优先级参数。
11. **不打断、不丢消息**：⑤ 不成立即跳过唤醒，来信留在邮箱；leader 运行中本轮已排空、下一轮还会排空，因此"不唤醒"不等于"丢汇报"（F-TC-17）。leader 据汇报决定给新指令/不发指令/关闭。

### 5.2 核心机制——leader 行为控制

**实现状态**：上游 ✅ 已落地（`ContextAttachmentsService`、`ToolRuntimeService`、`AgentRuntimeService`、`SessionMetaService`、`FileStore`），团队侧静态段注册 ✅ 已落地（附件服务在位时注册名册静态段与序列化器；失败只降级、不阻塞装配）。Task 服务 🟡 契约已合入设计、代码待落地。

> **核心问题**：leader 是主代理（主会话），其主 loop 在 agent-runtime 插件内。team 是独立的 Collaboration 插件，**不直接控制 leader 主 loop**，也不能改 agent-loop 的代码。team 只能通过三个间接机制让 leader 每轮自主排空邮箱、感知成员状态、被及时唤醒：**附件注入**、**工具注册**、**唤醒走服务调用**。

#### 主 loop 里需要做的 team 相关行为总览

| 行为 | 目标扩展点（v2） | 定义方 | team 侧动作 | 机制 |
|---|---|---|---|---|
| teammate mailbox 附件注入 | `context/attachments` 瀑布（`CollectType::TurnStart`） | `ContextAttachmentsService` | 注册一个 Mapper，向 `payload.attachments` **累加** | 每轮组装时排空 leader 邮箱、按收件人游标读增量、处理成功后推进游标、渲染为 `teammate_mailbox` 文本附件 |
| team context 附件注入 | `ContextAttachmentsService::register_static_section` | `ContextAttachmentsService` | 注册静态段提供者 | 按当前 `AttachmentContext` 求值，注入团队名/名册/识别色/任务列表路径，**不落转录**、受 token 预算约束 |
| teammate heartbeat status 附件注入 | `context/attachments` 瀑布（累加） | `ContextAttachmentsService` | 同一个 Mapper 内累加 | 由 `status()` 与 `agent-runtime/loop-stage` 推导阶段与存活（`running`/`idle`/`terminating`），**不读心跳目录** |
| mailbox 消息格式化 | 瀑布 Mapper 内部 | `ContextAttachmentsService` | Mapper 内部闭环 | 把未读汇报格式化为附件文本（含发送者、颜色、摘要） |
| 排空时处理关闭批准 | 瀑布 Mapper 内部 | `ContextAttachmentsService` | Mapper 内部闭环 | 排空时识别退出请求/关闭批准，转入关闭流程（等当前 Run settle 后 `abort`/`dispose` + `stop(ctx, TaskId, CancelOrigin)`） |
| 附件写入会话的序列化 | `register_attachment_serialize_service` | `ContextAttachmentsService` | 注册 3 个序列化服务 | `TeamContext`/`TeammateMailbox`/`TeammateHeartbeatStatus` 各一个；漏登记的附件不进入模型请求 |
| 权限 UI 桥接 | `tool.execute.ask` waterfall + `PermissionApprovalService` | permission / permission-approval | **不注册任何东西** | 成员 ask 由审批代理生成 `PermissionApproval`，leader 侧经 `permission.asked` SSE + `POST /api/v{1,2}/permission/{requestID}/reply` 答复 |
| 重入唤醒 | `AgentRuntimeService::status` + `run_agent` | agent-runtime | 服务调用（**不订阅 `team.inbox.message`**） | 五条件成立 → `run_agent(leader_session, steer = Some(true))`；补充路径订阅 agent-runtime 的 `session.idle` |

> **重构原则**：前 6 项统一收敛到 `ContextAttachmentsService` 的两个注入面（静态段 + `context/attachments` 瀑布）加一次序列化注册，**一个 Mapper + 一个静态段**覆盖全部注入行为；第 7 项团队不参与（不自建判定链）；第 8 项是纯服务调用。agent_runtime 与 Collaboration 之间**无生产依赖**。

**三个机制与旧方案的差异（务必按 v2 读）**：

| 旧写法 | v2 事实 | 影响 |
|---|---|---|
| 旧写法：组装瀑布由上下文组装插件触发、插件框架分发、监听器"调 next" | `ContextAttachmentsService` 的 `context/attachments` 是**累加式 waterfall**：订阅方拿 `AttachmentsCollectPayload`，把附件追加到 `payload.attachments` 后返回，末端返回最终列表 | 没有"调 next"、没有中间人框架分发；注入即"往 payload 里 append" |
| 4 类附件（含 `shutdown_batch`） | 内置提供方类型只有 `team_context`、`teammate_mailbox`、`teammate_heartbeat_status` 三个团队相关常量，**没有 shutdown_batch** | 批量关闭通知不单独建类型；确实需要时**属契约变更**（`context-management-contracts` + CodeAgentContracts），标注**待办** |
| 身份判定靠"优先级链" | 身份 = `SessionMetaService` 的 `(codeagent.team, membership)` 指针 + `AgentOptions.extras`（冻结快照） | `AttachmentContext` **只给 `session_id`**，必须自行反查身份 |
| 旧写法：team 注册 4 个工具，含 `Agent` 工具（内部参数路由） | 团队只注册 `TeamCreate`、`TeamDelete`、`SendMessage` 三个；派生成员复用 **subagent 子模块注册的 `Agent` 工具**（`ToolDefinition(name="Agent")`） | 团队不注册 `Agent` 工具；带 `team_name`/`name` 团队参数时，由该工具定义内嵌的 executor 内部分流 |
| 订阅 `team.inbox.message` 唤醒 | 事件是进程内广播，团队自己 emit 自己消费是自环 | 唤醒改服务调用，见机制三 |
| 旧写法：任务由后台任务服务直接 `start(spec)` 起，团队自己 reserve/release 槽位 | `TaskService`（`codeagent.execution.task`）：`register(ctx, TaskRegistration, QuotaReservation?)` + `mark_running(handle, RunningResources)`，成员 `TaskRecord.kind = local_agent` | 团队不自建槽位计数，改用 `QuotaReservation`（会话派发配额默认 10、嵌套深度默认 5，按根会话原子预留） |

#### 机制一：附件注入（`context/attachments` 累加瀑布 + 静态段）

两个注入面分工明确：**静态段**每次请求按当前 `AttachmentContext` 求值、不落转录、有 token 预算，适合"团队上下文"这类稳定信息；**`context/attachments` 瀑布**适合有副作用的排空（读邮箱、处理成功后推进游标）。

| 提供方类型 | 注入面 | team 侧处理器 | 触发时机 | 注入内容 | 是否进转录 |
|---|---|---|---|---|---|
| `TeammateMailbox` | `context/attachments` waterfall（累加） | Mapper：排空 leader 邮箱 | 每轮 `CollectType::TurnStart` | 未读汇报格式化文本 | 是（需注册序列化服务） |
| `TeamContext` | `register_static_section("team_context", ...)` | 静态段提供者 | 每次请求求值 | 团队名、名册、识别色、任务列表路径 | 否（静态段不落转录） |
| `TeammateHeartbeatStatus` | `context/attachments` waterfall（累加） | 同一个 Mapper | 每轮 `CollectType::TurnStart` | 成员阶段与存活汇总 | 是（需注册序列化服务） |

**注册与撤销**：

| 动作 | API | 说明 |
|---|---|---|
| 注册静态段 | `ContextAttachmentsService::register_static_section(name, Arc<StaticAttachmentProvider>)` | 返回句柄；`context.defer(...)` 中 `unregister_static_section(handle)` |
| 订阅瀑布 | 订阅 `context/attachments`（`Event::NAME = "context/attachments"`），以 Mapper 接收 `AttachmentsCollectPayload` 并返回 | 累加语义：只做 `payload.attachments.push(..)`，不改写别人的附件 |
| 注册序列化 | `register_attachment_serialize_service(subtype, Box<dyn AttachmentSerializeService>)` | **必须**为 3 个提供方类型各登记一个，否则附件不进入模型请求 |

> **登记是硬前提**：三种附件写进会话的都只是渲染好的文本；它们要进入模型请求，必须靠 `register_attachment_serialize_service` 登记的序列化服务。缺登记时附件照常落盘、界面上照常显示，但模型看不到它——这是最容易漏的一条。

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

- `team.inbox.message` 仍然要 emit（供 SSE 展示、供 UI 刷新），但它是**单向通知**，不参与唤醒判定：✅ 该事件已由 `send_message_as` 发射并经公开投影进入全局流，但唤醒判定只读邮箱未读与运行时状态，不依赖事件。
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

