# Agent协同 · Agent Team 设计：成员执行轮次与团队回收

> 本文是 [Agent协同 · Agent Team（团队）设计](../team.md) 的一部分，包含原设计文档的第 3.1.6.3 节的「3.2 成员执行与轮次边界」与「4. 团队回收」。各章内容原样保留，章节编号沿用拆分前的设计文档。

### 3.2 核心时序图——成员执行与轮次边界（一次 Run 一个工作轮）

> **实现状态**：✅ Team 侧与成员任务登记均已落地（`agent_coordination` 在 catalog 中为 `delivery: "mvp"`，服务槽 `codeagent.agent.coordination`）。任务侧由 `TaskRuntimePort` 承载：宿主装上 `TaskJobsService` 时插件内的 `TaskJobsRuntime` 把端口适配到真实任务注册表（`codeagent.execution.task-jobs`）；成员**每一轮**登记一条 `kind = local_agent` 的任务，`owner` / `root_session_id` 是 leader 会话、`parent_session_id` 也是 leader 会话、`counts_as_subagent = false`，结算时写 `finish(TaskTerminalResult)`。已落地且被本节依赖的底层能力：`run_agent` / `wait_submission` / `abort` / `dispose` 与 `context/attachments` 累加式 waterfall。
>
> **装配规则**：任务注册表是**必需依赖**（`.require::<TaskJobsService>()`）——服务缺席时代次停在 `Pending`、不进入 `apply`，不发布服务槽、不注册工具与 REST，成员轮次与普通子代理派发都不会发生；`DisabledTaskRuntime` 桩已删除。服务在位时成员**每一轮**登记真实任务，`MemberInfo::task_id` 与名册 `task_id` 是最近一轮的编号。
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
    participant TK as TaskJobs 注册表（TaskRuntimePort 适配）

    Note over AL,TK: 执行生命周期 = 多个工作轮次；一轮 = run_agent + wait_submission
    AL->>CO: Agent 工具（团队参数）→ create_member(初始任务、运行方式)
    CO->>AR: run_agent(RunAgentRequest{session_id=member_session, prompt, agent_options, steer})
    AR->>AR: 实例复用比较 AgentOptions 逐字段（含 extras、source）
    alt AgentOptions 与既有实例不等
        AR-->>CO: AgentError::AgentOptionsConflict（须先 dispose 再重建）
    else 无活动 Run 且两队列为空
        AR-->>CO: RunAgentReceipt{disposition: Started{run_id}}
    else 已有活动 Run
        AR->>AR: steer 为 None/Some(true) → 插队队列；Some(false) → followup 队列（严格 FIFO，无优先级）
        AR-->>CO: RunAgentReceipt{disposition: Queued{position}}
    end
    CO->>TK: register(TaskRegistration{kind=local_agent, owner/root=leader 会话, parent=leader 会话, counts_as_subagent=false})
    TK-->>CO: TaskRegistrationReceipt{handle:{task_id}, output}
    CO->>CO: 把 task_id 写回名册成员行（终止路径据此请求 stop）
    loop 每个 Turn
        LO->>CA: emit context/attachments（CollectType::TurnStart，累加式 waterfall）
        CA-->>LO: payload.attachments（steer、teammate_mailbox 文本附件）
        LO->>LO: 模型推理 → 工具调用
        LO->>TRT: prepare(ToolCall, ToolCallContext) → invoke(ToolPreparedCall)
        LO->>AR: emit agent-runtime/loop-stage（TurnStart / Before(phase) / After{..} / TurnEnd）
        AR->>TK: progress(handle, TaskProgress)（状态/用量/工具活动变化时，可合并）
    end
    LO-->>AR: LoopEnd{outcome, turn_count}
    AR-->>CO: wait_submission → SubmissionReport{outcome: Executed(RunReport)}
    CO->>TK: finish(handle, TaskTerminalResult{Completed | Failed, 摘要, 用量})（本轮的 Task 结算）
    CO->>CO: 档案 CAS 写 idle + 待发汇报引用
    CO->>CO: 写 idle_report 到 leader 邮箱 → emit team.inbox.message
    Note over CO,TK: 每轮按轮结算；终止先于结算时任务终态由 stop(TaskId, CancelOrigin) 产生
```

**关键点描述**：

1. **一轮工作的定义**：成员"干完一轮活"= 一次 `run_agent` 并在 `wait_submission(session_id, submission_id)` 上收到 `SubmissionReport`。轮次边界由 Run 决定，不由心跳、轮询或消息条数决定。`RunReport.outcome` 为 `LoopOutcome::{Completed, Stopped, Interrupted, Failed}` 之一，`stop_reason`、`turn_count`、`usage`、`errors` 一并回报，团队据此更新档案与汇报内容。

2. **run 结束 = `idle`，实例还在、本轮任务已结算**：run settle 后成员档案状态转 `idle`（`TeamManifest` 成员表 CAS 写入空闲态与待发汇报引用），但**实例不自动回收**（转录、`AgentOptions` 快照、工具装配都在实例里）；成员执行生命周期跨多个工作轮次，**任务按轮登记、按轮结算**：本轮 `finish` 成 `Completed`（`Stopped` 也按完成结算，它不是执行失败）或 `Failed`，下一轮是新的登记与新的编号。`Member.task_id` / `MemberInfo::task_id` 因此暴露**最近一轮**的编号。档案状态（`running` / `idle` / `shutdown_requested`）与任务状态（`Running → Completed | Failed | Stopped`，`Stalled` 为后台化工具专用）各自独立：一轮结束不改成员继续接活的能力，任务的终态也不反推成员状态。显式回收实例只有一条路径：`dispose(session_id)`。

3. **唤醒 = 再次 `run_agent`**：对同一 `session_id` 再次 `run_agent` 即叫醒空闲成员，前提是本次请求的身份字段与实例当前身份一致（`agent_id`、`parent_agent_id`、`agent_name`、`agent_type`、`source`、`extras`），否则本插件注册的准入监听器返回 `AgentError::AgentOptionsConflict`。直接后果：团队身份（`codeagent.team.*` 等 `extras` 键）在成员存续期间不可变，改身份必须 `dispose` 后按新 `AgentOptions` 重建实例。`model`、`system_prompt`、`tool_policy` 属于运行期旋钮，不在比较范围内。

4. **运行时输入队列只有两个，且没有优先级**：

   | 输入形态 | `steer` 取值 | 落入队列 | 生效时机 |
   |---|---|---|---|
   | 运行中插话（用户 / leader 打断性补充） | `None` 或 `Some(true)` | 插队队列 | 下一轮 `TurnStart` 注入 |
   | 等当前 Run 处理完再说的追加 | `Some(false)` | followup 队列 | 当前 Run 结束后作为新的 Run 起点 |

   两队列**严格 FIFO、没有优先级档位**。优先级只存在于**团队侧的选消息顺序**（见关键点 11）：投递哪一条消息由团队侧决定，一旦投给 Runtime，就按 FIFO 执行，运行时不提供抢占或插队语义。

5. **插话注入路径**：插队输入不进入当前 Turn 的上下文，而是在**下一轮 `TurnStart` 的 `context/attachments` waterfall** 中以 `steer` 文本附件注入，且**只注入 `prompt.text`**（`PromptPart` 不进附件）。这条路径同时是 leader 注入与邮箱排空的唯一入口，团队不自建消息注入通道。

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

12. **可观测信号**：`agent/created|started|aborted|disposing|disposed`、`loop/started|aborted|finished`、`session.state_changed|idle|completed|error`、`message.part.delta|updated`、`agent-runtime/loop-stage`、`task.started|task.progress|task.notification|task.subagent_idle`。成员计数与主会话 idle 靠 Task 的活动数与"首个归零补发 `task.subagent_idle`"，团队不另设计数事件。团队事件（`team.member.status.changed` 等 13 类）已声明，其中 5 类已发射（成员状态/档位/终止、收件箱消息、团队删除）并登记进事件目录；其余 8 类缺事实来源，见 [SSE 事件与映射](13-events-and-sse.md)。

13. **终态收敛不在本节发生**：Run 结束只把成员转 `idle`（F-TC-07），不算退出。退出（协商关闭 / 强制终止 / 失联 / 解散 / 会话销毁）见 §3.1 与 §4：`terminate_member` 校验 → `abort` → `dispose` → `stop(ctx, TaskId, CancelOrigin)` → 名册/上下文/工作项绑定/界面投影收敛（F-TC-18），存在待解绑任务时给部分收尾状态。

#### 3.2.1 成员动作 → 运行时动作对照表

旧稿的"双层取消机制"（lifecycle 取消令牌 vs work 取消令牌）整表删除：v2 没有第二层令牌，"整体退出"与"只停当前工作"的区分退化为"是否 `dispose`"。下表把团队业务动作逐一映射到服务方法（`AgentTeam` / `TaskRuntimePort` / `AgentRuntimeService`）与可观察结果：**"调用形态"里的工具入口与"运行时动作"已落地实现，"结果与边界"中的团队侧（写邮箱、写档案、名册/session-meta/任务终态三处收敛）同样已落地**；同一张表里的 REST 入口（`POST /team/...` 等 5 个）与 `task.*` 事件投影**未落地**（见 §3.1.6.6 §2）。

| 成员动作（业务语义） | 调用形态 | 动作链 | 结果与边界 |
|---|---|---|---|
| 发消息（成员 ↔ 成员 / 成员 → leader，F-TC-09） | `SendMessage` 工具（含团队参数的团队路径）/ REST `POST /team/{teamName}/messages` | `AgentTeam::send_message` → 收件人邮箱一次追加 → `team.inbox.message` | 不触碰任何 Run；收件人空闲也照常落盘，下次 `run_agent` 的 `TurnStart` 读到；只接受纯文本广播 |
| 插话（用户 / leader 给运行中成员补充输入） | `run_agent(steer = Some(true))`（或 `None`） | 入插队队列 → 下一轮 `TurnStart` 以 `steer` 文本附件注入 | 只注入 `prompt.text`；不改当前 Turn 的模型请求与工具执行；不改 `AgentOptions` |
| 追加输入（等当前 Run 结束再说） | `run_agent(steer = Some(false))` | 入 followup 队列，当前 Run 结束后作为新 Run 起点 | 两队列严格 FIFO、无优先级；不改变档案的 `idle` 之外可见状态 |
| 唤醒空闲成员 | `run_agent`（身份字段与实例当前身份一致） | 在既有实例上 `Started{run_id}`；档案转 `running` | 身份字段不一致 → `AgentError::AgentOptionsConflict`，必须先 `dispose` 重建 |
| 请求关闭（协商退出，F-TC-14） | `AgentTeam::shutdown_member` / REST `POST /team/{teamName}/members/{memberName}/shutdown` | 写退出请求到成员邮箱（档案转 `shutdown_requested`） | 不 abort；成员决定接受或带原因拒绝；接受后等当前操作返回才终止；"已请求退出"≠"已退出" |
| 强制终止成员 | `AgentTeam::terminate_member` / REST `DELETE /team/{teamName}/members/{memberName}` | 校验成员/团队/运行状态 → 确认后端停止 → `abort` + `dispose` → `stop(ctx, TaskId, CancelOrigin)` → 移除名册、上下文、工作项绑定与界面投影 | 运行状态不成立返回"未终止"且不改任何状态；任务解绑失败给"部分收尾"结论与原因，不反复重试 |
| 团队解散 / 会话销毁 | `AgentTeam::disband_team` / `SessionDeletedEvent`、`SessionClosedEvent` | 见 §4 三时机；终止动作同上，任务侧由宿主/`TaskSupervisor` 清理 | 解散最多等 10s（每 500ms 检查），仍有活跃成员则返回名单并拒绝解散 |
| 崩溃 / 失联 | 无调用方，由 `MemberSupervisor` 判定 | `abort` → `dispose` → `stop(ctx, TaskId, CancelOrigin)` → 三处收敛 | 由 `session.error` 或 `AgentError::InstanceFaulted` 触发，见 §4.1 |
| 只停当前工作、保留成员 | 无对应 API | — | v2 **不支持**：没有 per-turn 取消，"停手"= abort 整个 Run 且不 dispose |
| 成员阻塞等待下一个指令 | 无对应 API | — | v2 **不支持**：`wait_idle()` 只在插件具体类型 `AgentHandle` 上，不在契约里；空闲 = 控制权回到 leader |

补充边界三条：

- **取消作用域**：`abort` 只影响活动 Run，排队输入继续排队；`dispose` 才把排队输入结算为 `NotProcessed(Closing)`。
- **身份不可变**：任何动作都不得改写 `AgentOptions`（尤其 `extras` 与 `source`），否则下一次 `run_agent` 直接冲突。
- **状态双轨**：档案三态（`running` / `idle` / `shutdown_requested`）与任务状态（`Running → Completed | Failed | Stopped`，登记即运行）分别更新、互不推导；文档不得用任务状态替代成员可见状态。

### 4. 核心时序图——团队回收（三时机）

> **实现状态（2026-12-15）**：✅ 三个时机的**触发点**均已接线。时机一由插件装配订阅
> `SessionClosedEvent` / `SessionDeletedEvent`（全局监听器），事件到达后调
> `TeamCoordinator::reclaim_session_teams_as`：列档案筛出该会话登记的团队 → 逐成员
> `ShutdownCoordinator::terminate`（取消轮次、`abort`、`dispose`、三处收敛）→
> `TeamPaths::remove_team_dir` 整目录删除 → 清名册/身份缓存与识别色；`abort`/`dispose` 报
> `NotFound`/`Disposed`（实例已被宿主释放）记 DEBUG，其余终止失败记 WARN 并补一次收敛，目录仍然删除；
> 两个事件先后或并发到达都幂等。时机二（解散）沿用 `disband_team_as`。时机三由
> `apply` 在装配完成后用代次任务调用 `TeamCoordinator::sweep_orphans_as` →
> `OrphanSweeper::sweep_all`：装配期本进程还没有会话，因此**不排除任何会话**，判据只剩"可解析 +
> 无活跃成员 + 超过保留期"，扫描失败或单支删除失败只记 WARN，不阻塞装配。
>
> 保留期目前是装配常量（`plugin.rs` 的 `ORPHAN_RETENTION_DAYS = 7`）；`CODEAGENT_CLEANUP_ORPHANED_TEAMS_DAYS`
> 与 `..._DISABLED` 仍**未读取**（见 [配置](17-config.md) §5）。已落地且被本节依赖的旁路能力：
> `AgentRuntimeService::status/abort/dispose`、`FileSystemService` 原子写。回收以**档案为唯一事实源**：
> `session-worktree` 已实现，但团队派生成员仍不建立副本；`list_children` / `fork_session`
> 即使可用也不作为回收判据。成员任务已接入 `TaskRuntimePort`（`TaskJobsService` 在位时每轮登记、
> 结算与终止），注册表缺席时降级为不登记。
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
            CO->>FS: 先处理已登记工作树（团队派生尚未建副本），再清理团队目录
        else 任一不成立
            CO->>CO: 跳过并记录待处理（宁可留残留，不误删）
        end
    end
```

**三时机的判定与失败处理**：

| 时机 | 触发源 | 判定条件 | 清理动作 | 失败处理 |
|---|---|---|---|---|
| 会话销毁 | `SessionClosedEvent` / `SessionDeletedEvent`（插件装配时注册的全局监听器） | 档案 `leader_session` 等于事件里的会话 | 逐成员 `ShutdownCoordinator::terminate`（取消轮次 → `abort` → `dispose` → 三处收敛）；`TeamPaths::remove_team_dir` 整目录删除；清名册/身份缓存与识别色 | 实例已释放（`NotFound`/`Disposed`）记 DEBUG，其它终止失败记 WARN 并补一次收敛；目录仍然删除；两个事件先后或并发到达都幂等；单团队失败继续下一个 |
| 用户解散 | `TeamDelete` 工具 / `disband_team` | 全体活跃非 leader 成员已无活动 Run（`status()` 非 `Busy`） | 同上；成功后 emit `team.deleted` | 10s（每 500ms 检查）内仍有活跃成员 → **拒绝解散**，返回名单，不改任何状态 |
| 启动扫描 | 插件 activation（`apply` 末尾的代次任务） | 三条同时成立：①`team.json` 可解析；②无活跃成员（`status()` 非 `Busy`）；③创建时间超过保留期（默认 7 天）。装配期本进程还没有会话，因此**不排除任何会话**（`sweep_all`） | 任务记录按保留策略归档或删除；工作树（团队派生尚未建副本）→ 团队目录 | 任一条件不成立即跳过并记录待处理；单团队失败不影响其它；扫描失败只记 WARN，不阻塞装配 |

**关键点描述**：

1. **会话销毁改为事件订阅**：旧稿"注册清理函数、销毁时回调"在 Cordis 里没有承载。v2 订阅 `SessionDeletedEvent` / `SessionClosedEvent`，处理器反查团队并收尾；必须幂等（两个事件都可能到，成员也可能已被手动终止），重复执行不得产生副作用。

2. **任务清理的描述边界**：团队不发"清会话"请求；任务的终止走 `stop(ctx, TaskId, CancelOrigin)`（`CancelOrigin` 保留主动终止、系统清理、回退等来源），终态走 `finish(handle, TaskTerminalResult) -> TerminalReceipt`（按 `task_id + attempt + revision` 比较更新，只允许一个终态胜出）。会话级"撤销派发、使迟到结果失效"由宿主 / `TaskSupervisor` 承担，团队文档不得写成自己完成。

3. **解散 = 请退 + 有上限地等**：解散先给全体活跃非 leader 成员写退出请求（协商，不是强杀，F-TC-14），再以 **10s 上限、每 500ms 检查** 观察 `status()`；超时仍有活跃成员就**阻止解散**并返回名单。这是"防强杀正在进行的工作"的唯一手段。

4. **启动扫描三条件 Rust 化（装配期无"当前会话"）**：旧稿"无活跃终端页成员"来自分屏形态，本期
   无分屏成员，改为**无活跃成员**（`AgentRuntimeService::status()` 的 `agent_state.status` 必须
   是 `Idle`；`Busy` 与 `RequiresAction` 都算活跃）。三个可判定布尔：反序列化成功、
   `status()` 为 `Idle`（实例不存在按"不活跃"）、`created_at` 早于 `now - 保留期`。装配期本进程
   还没有会话，因此没有"当前会话"可排除：`OrphanSweeper::sweep_all` 只按这三条判定，保留期
   是唯一的时间边界（热重载场景的前提见 `recovery.rs` 模块文档）。保留期当前是装配常量 7 天；
   `CODEAGENT_CLEANUP_ORPHANED_TEAMS_DAYS` / `..._DISABLED` 仍未读取（见 [配置](17-config.md) §5）。

5. **回收顺序与"宁可留残留"保留**：顺序仍是 **已登记工作树 → 团队目录 → 任务记录**（任务记录默认按 30 天保留策略归档或删除）。团队派生成员当前**不**建立工作副本（`session-worktree` 已实现，但团队侧尚未接入），因此"先收回工作副本"这一步在实际回收里没有可处理对象，**未接入前不得承诺已清理工作副本**。回收须核验目录归属、后端存活与有效变更；无法确认时记录待处理。

6. **档案是唯一事实源**：回收一律按档案、归属与活跃成员判定，不靠扫子会话或列工作树——`list_children` / `session-worktree` 即使可用也不写入回收条件，避免"扫描结果为空"被误读成"可删"或"永远不可删"。

7. **目录删除的承载**：`FileStore` 只覆盖 `write_text` / `read_text` / `stat` / `resolve`，`StorageService` 覆盖文件级 `delete_file`，**都不覆盖目录删除**。团队目录清理（删 `team.json` 与 `mailbox/` 下消息文件、再移除目录）按标准文件系统操作执行，具体承载与错误映射标为待落地。

8. **档案是唯一事实源**：`TeamManifest` 带 `team_id`、`revision`、`leader_id`、leader 会话与成员表（成员含 ID、名称、类型、后端/页标识、cwd、worktree、初始任务、模型、颜色、订阅、先出计划、状态、权限模式）。读失败（IO/权限）与"没有该团队"必须区分；反序列化失败视为损坏，**不按残留处理、不覆盖写**（F-TC-04），只记日志留待人工处理；写入是"临时文件与目标同目录 + 刷盘 + 校验版本 + 原子替换"。

9. **单团队失败隔离**：三个时机里所有循环都是"逐个团队独立处理"，一个团队的失败不影响其余团队，也不回滚已成功的部分。

