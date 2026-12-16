# Agent协同 · Agent Team 设计：心跳与存活判定

> 本文是 [Agent协同 · Agent Team（团队）设计](../team.md) 的一部分，包含原设计文档的第 3.1.6.3 节的「4.1 心跳与存活判定」。各章内容原样保留，章节编号沿用拆分前的设计文档。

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
| 无限进展的循环（每轮都发 `TurnStart`/`After`，永不结束） | 检测不到 | 进展始终新鲜，阈值永不触发 | 只能靠 per-run 预算（`LoopLimits{max_turns, max_tokens, max_tool_calls}`）或按 `loop-stage` 计 `TurnEnd` 次数到上限后 `abort`（弱约束） | 取决于提交输入的一方是否声明预算：**`LoopLimits` 随每次 Run 的输入给出（`RunAgentRequest.limits`），Loop 按它生效；Runtime 自身不设置预算，未声明时不设上限** |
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
>
> **落地状态（S1）**：租约字段与两层判死已经落成可测试的模型与纯函数（`team/lease.rs` 的
> `MemberLease` / `evaluate_lease`），完整设计与分批见[分屏成员后端](20-split-pane-backend.md)；
> 成员宿主、控制通道与 leader 侧结算仍 ⛔ 未落地（S2/S3）。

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

