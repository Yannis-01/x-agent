# Cron 插件设计分析

## 文档状态

- 状态：设计分析完成，等待评审
- 范围：只定义协议、边界、组件、数据流和验收标准，不进入代码实现
- 目标插件：`cron`
- 目标目录：`crates/core/plugins/execution-and-scheduling/cron`

## 1. 背景与目标

CodeAgentCore 需要新增一个承载 Cron 能力的独立插件。插件需要完整兼容现有 Cron 协议，并把定时触发后的输入送入 Agent Runtime 的统一接纳路径。

设计目标如下：

1. 保留现有 Cron 工具、HTTP API、事件和文件格式。
2. 支持会话级任务和持久化任务。
3. 支持一次性任务和周期任务。
4. 支持 1 秒调度检查、确定性抖动、过期、遗漏任务处理和跨进程锁。
5. Cron 只负责调度和提交，不直接创建第二套 Agent 执行循环。
6. 触发输入继续经过统一的队列、权限、审批、取消、恢复和公开事件链路。
7. 工具、HTTP 和未来其他入口只依赖稳定的 Cron 契约，不直接依赖调度器内部实现。

## 2. 参考资料与结论

本设计参考了以下资料：

- `C:\Users\yangqianlong\Desktop\ME\cron\系统设计-内核-执行与调度-内置循环编排-cron.md`
- `C:\Users\yangqianlong\Desktop\ME\cron\cron-design.md`
- `D:\Projects\CodeAgent\docs\specs\agent-scheduling\Cron Scheduler\design.md`
- `D:\Projects\CodeAgent\docs\specs\agent-scheduling\Cron Scheduler\spec.md`
- `D:\Projects\CodeAgent\packages\codeagent\src\utils\cronScheduler.ts`
- `D:\Projects\CodeAgent\packages\codeagent\src\utils\cronTasks.ts`
- `D:\Projects\CodeAgent\packages\codeagent\src\hooks\useScheduledTasks.ts`
- `D:\Projects\CodeAgent\packages\codeagent\src\cli\print.ts`

参考实现给出的最重要结论是，Cron 触发后生成的是一条系统输入提交，而不是一次直接的 Agent 调用。REPL 和 headless 模式都把输入放入统一队列。Runtime 根据会话是否忙碌决定何时领取，并负责唤醒 query loop。

CodeAgentCore 当前已经具备可复用的 Runtime 队列基础。`session-state-contracts::SessionStateApi::enqueue` 负责队列接纳，`SessionWorkReadyEvent` 负责通知候选工作，Agent Runtime 内部的 worker 通过 `worker_wakeup` 唤醒。Cron 应通过这些现有契约接入，而不是新增一套 Cron 专用执行通道。

## 3. 当前代码基线

CodeAgentCore 当前已经具备 Cron 接入所需的若干基础设施，但尚未实现 Cron 任务存储和调度后端：

- `crates/core/contracts/core-openapi/src/v2/cron` 已定义五个 Cron HTTP 合约，但当前没有对应的完整 HTTP handler 和调度实现。
- `skill-management` 下的 schedule skill 主要是能力说明和门禁，不是 scheduler backend。
- `session-controller/src/api/prompt_async.rs` 是当前异步 prompt 接纳入口。
- Agent Runtime 的 `acceptance.rs`、`session_work.rs`、`worker.rs` 已提供受理、排队、领取、worker 唤醒和标准 Loop 执行链路。
- `session-state-contracts` 已提供队列、容量、恢复和取消所需的底层契约。
- `InputOrigin::System { plugin, kind }`、`is_mute` 和 Runtime 事件投影已经可以表达系统生成的 scheduled prompt。
- Core 仓库和 ME 设计文档的项目级数据目录约定为 `.cac`。`D:\Projects\CodeAgent` 当前运行时代码使用 `.codeagent`，这是参考实现与 Core 目标环境的路径差异。Core 设计以 `.cac` 为规范写入路径，并把 `.codeagent` 作为需要显式迁移策略的兼容来源。

因此 Cron 的实现重点是新增任务领域和调度能力，并把触发结果接到现有 prompt 接纳入口。Cron 不需要修改 Agent Runtime 的核心执行循环来实现第二条路径。
## 4. 兼容性边界

### 4.1 必须兼容的外部能力

- `CronCreate`
- `CronList`
- `CronGet`
- `CronUpdate`
- `CronDelete`
- HTTP API `/cron/tasks`
- `cron:read` 和 `cron:write`
- `cron.task.fired`
- `scheduled_tasks.json`
- `nextFireAt`
- `humanSchedule`
- 一次性任务
- 周期任务
- 会话级任务
- 持久化任务
- `bindSession`
- 最大 50 个任务

### 4.2 文件兼容

Core 的规范写入路径保持为项目目录下的 `.cac/scheduled_tasks.json`，锁文件为 `.cac/scheduled_tasks.lock`。`D:\Projects\CodeAgent` 的运行时代码使用 `.codeagent`，两者不能在没有迁移策略时自动合并。实现可以提供一次性迁移读取，但必须保持单一权威文件。文件顶层保持对象结构，并区分未绑定任务和绑定任务。

建议的持久化文件结构如下：

```text
CronFile {
    tasks: CronTask[]          // 未绑定任务
    boundTasks?: CronTask[]    // bindSession=true 的绑定任务
}
```

旧文件中位于 `tasks`、同时带有 `bindSession=true` 和 `sessionId` 的任务，读取时迁移到 `boundTasks` 的内存视图。写回时采用统一的新结构。单条任务损坏只跳过该条，文件读失败时保留最近一次有效快照，避免瞬时 IO 故障被解释为空任务集。

建议的持久化字段如下：

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `id` | string | 任务稳定标识 |
| `cron` | string | 五字段 Cron 表达式，按本地时间解释 |
| `prompt` | string | 触发后提交给会话的文本 |
| `createdAt` | number | 创建时间，Unix 毫秒 |
| `lastFiredAt` | number 可选 | 最近一次触发时间，周期任务重启后恢复计算锚点 |
| `recurring` | boolean 可选 | 是否周期执行 |
| `permanent` | boolean 可选 | 是否免于自动过期，仅供受控内置任务使用 |
| `bindSession` | boolean 可选 | 持久化任务是否绑定创建会话 |
| `sessionId` | string 可选 | 绑定任务的目标会话标识 |

会话级任务保存在进程内，不写入该文件。运行时可以保留 `durable`、`agentId` 等字段，但写盘前必须剥离运行时字段。

## 5. 插件边界

### 5.1 Cron 插件负责的内容

- Cron 任务领域模型
- Cron 表达式解析和未来可达性校验
- 会话级和项目级任务存储
- 原子文件读写
- 项目目录锁
- 1 秒调度 tick
- 确定性 jitter
- 周期任务重排
- 周期任务自动过期
- 遗漏的一次性任务处理
- 任务 CRUD 核心服务
- 触发去重和 in-flight 状态
- `cron.task.fired` 事件
- 向统一 Runtime 提交 scheduled prompt
- 插件代次取消、关闭和收束

### 5.2 不属于 Cron 插件的内容

- Agent query loop 的执行实现
- 模型调用
- 工具权限和审批决策
- 会话消息持久化
- UI 展示
- `/loop` 的自然语言解析
- 长进程任务、进程输出和任务终止

`background_jobs` 不作为 Cron 的强制依赖。它提供通用后台任务生命周期包装和 `SchedulerPlugin<S>`，但不提供 Cron 任务模型、Cron CRUD、Cron 文件存储、项目目录锁或 scheduled prompt 语义。Cron 自己管理调度循环、插件代次取消、`PluginRunContext::defer` 和关闭收束。未来若有复用通用后台循环宿主的需要，可以另行抽象可选基础设施。

## 6. 依赖方向

建议新增 `cron-contracts` 契约包，并保持依赖方向如下：

```text
cron-contracts
    ↑
cron 插件实现
    ├── SessionStateService
    ├── UserTurnSubmissionService（兼容旧接纳入口时使用）
    ├── PublicEventMappingService
    ├── 项目目录和会话身份端口
    ├── CronSessionResolver
    └── Agent Runtime scheduled prompt 端口

tool-cron / HTTP cron 适配器
    └── 只依赖 cron-contracts
```

Cron 插件不应直接依赖工具实现、HTTP handler 实现或 Agent Runtime 的私有模块。

## 7. 契约设计

### 7.1 Cron 服务端口

`cron-contracts` 对外提供 `CronService`，只暴露稳定的领域操作。建议包含以下方法：

- `create(request) -> CronTaskView`
- `list(query) -> Vec<CronTaskView>`
- `get(task_id) -> CronTaskView`
- `update(task_id, request) -> CronTaskView`
- `delete(task_id) -> DeleteResult`
- `next_fire(task_id) -> Option<NextFireView>`

请求模型需要显式携带：

- 目标会话或项目
- Cron 表达式
- prompt
- `recurring`
- `durable`
- `bindSession`

返回模型需要包含：

- `id`
- `cron`
- `prompt`
- `recurring`
- `durable`
- `humanSchedule`
- `nextFireAt`
- 绑定会话信息

服务端口负责协议级校验和容量限制。适配层只做输入映射、权限绑定和结果序列化。

### 7.2 scheduled prompt 提交端口

Cron 插件需要一个可以被 Agent Runtime 实现的内部端口。建议名称为 `ScheduledPromptSubmissionService`，由 Agent Runtime 直接实现。该端口可以复用 `submit_prompt` / `run_agent` 的会话准备和 acceptance 逻辑，但不能让 Cron 直接调用公开的 `AgentRuntimeApi::run_agent` 来伪造系统来源。

当前 `RunAgentRequest` 支持 `is_mute`，而 `AgentInstance::admit_client_input` 仍将普通请求固定为 `InputOrigin::User`。`InputOrigin::System` 目前主要由 continuation 路径产生。因此实现需要新增受信的 Runtime 内部接纳方法，例如 `admit_system_input`，在同一串行锁、容量校验、恢复登记和队列接纳逻辑下写入 `InputOrigin::System { plugin: "cron", kind: "scheduled_task" }`。

其核心数据如下：

```text
ScheduledPromptSubmission {
    session_id
    idempotency_key
    prompt
    source = cron
    is_meta = true
    workload = cron
    task_id
    fired_at
    priority = later
    display_policy
}
```

提交结果至少需要区分：

- `Accepted`，已进入队列或已成为当前可执行输入
- `Queued`，已接纳但等待当前轮完成
- `Rejected`，输入被拒绝
- `SessionUnavailable`，目标会话不存在或已关闭
- `QueueFull`，队列达到容量
- `AlreadySubmitted`，同一触发幂等键已提交

这个端口不能要求 Cron 直接获取 Runtime 内部 worker 或 `Notify`。Runtime 可以在内部把提交映射到现有 acceptance、`SessionStateApi::enqueue`、`SessionWorkReadyEvent` 和 `worker_wakeup`。系统来源字段只能由这个受信端口赋值，不能由 HTTP 或普通用户提交字段透传。

Core 当前没有与 CodeAgent `isMeta` 完全相同的字段。建议使用 `InputOrigin::System` 产生合成用户消息，并根据 UI 展示策略设置 `is_mute`。`is_mute` 只抑制消息事件广播，消息仍会写入会话并被模型读取，不能将它解释成完整的隐藏语义。

### 7.3 提交语义

Cron 触发产生的输入使用内部来源 `WorkSource::Internal`，并且必须携带 `source = cron` 的可信元数据。`is_meta` 只用于来源标识、展示和统计，不得绕过工具权限、审批、沙箱或安全检查。

当会话忙碌时，Cron 不中断当前轮次。输入以 `later` 或等价的 `NextRun` 语义入队。当前轮结束后，Runtime 继续从统一队列领取 Cron 输入。

headless、daemon 和没有 UI 消费者的模式必须由 Runtime 的提交端口主动唤醒 worker。Cron 插件不能假设一定存在 REPL 队列订阅者。

## 8. 触发唤醒流程

### 8.1 正常触发

```text
CronScheduler tick
    ↓
检查任务过滤器、nextFireAt、过期和 inFlight
    ↓
标记本次 task 为 inFlight
    ↓
提交 ScheduledPromptSubmission
    ↓
Runtime 通过 `submit_prompt` / `run_agent` 进入 acceptance
    ↓
acceptance 在会话串行锁内完成容量、恢复和队列接纳
    ↓
发布 SessionWorkReadyEvent
    ↓
Runtime worker 被 worker_wakeup 唤醒
    ↓
空闲会话领取 StartPrompt，忙碌会话保持排队
    ↓
进入标准 Agent query loop
    ↓
执行统一上下文、工具权限、审批、取消和结果事件
    ↓
Cron 收到提交回执并完成一次触发的状态结算
```

### 8.2 回执与删除顺序

一次性任务必须在提交被 Runtime 接纳后删除。提交失败时不能直接删除任务，除非错误明确表示目标会话已经永久不存在，并且协议要求该任务不可重试。

周期任务在提交被接纳后记录 `lastFiredAt` 并计算下次触发时间。周期任务的文件写入要批量完成，避免同一 tick 内多个任务产生多次无必要的文件覆盖。

`inFlight` 用于防止以下情况造成重复触发：

- 同一秒内重复 tick
- 文件 watcher 重载和 tick 并发
- 删除或更新异步完成前再次读取旧文件
- 多个会话实例在锁切换期间同时处理同一任务

如果提交端口返回明确的暂时性错误，插件可以清除 `inFlight` 并在下一 tick 重试。若返回已接纳，必须保持幂等状态，直到任务状态结算完成。

### 8.3 Runtime 接纳建议

Runtime 侧建议提供一个面向内部调度者的受信提交函数，内部复用现有 `submit_prompt`、`run_agent` 和 acceptance 路径，完成以下步骤：

1. 校验目标会话和会话所属项目。
2. 构造 `WorkSource::Internal` 的 Prompt payload。
3. 为每个任务触发生成稳定幂等键，例如 `cron:{task_id}:{fire_epoch_ms}`。
4. 构造 `InputOrigin::System { plugin: "cron", kind: "scheduled_task" }`，并按需要设置 `is_mute`。
5. 以 `WorkKind::Prompt` 和 `PromptMode::NextRun` 进入现有 acceptance 和 State 队列。
6. 触发 `SessionWorkReadyEvent` 之后通知本会话 worker。
7. 由 Runtime 领取并启动标准 Loop。

该路径要复用现有的 `AgentRuntimeController::serialized` 会话串行权，避免首项发布和领取发生竞争。

## 9. 调度器设计

### 9.1 生命周期

调度器由 Cron 插件代次创建。`apply` 阶段注册服务并安装 `ctx.defer`。调度 loop 在插件服务准备完成后启动，关闭时先停止接纳，再停止 tick、watcher 和锁探测，最后等待已提交的文件写入和触发结算。

调度器不依赖 `background_jobs` 才能完成上述生命周期。

### 9.2 tick

- 默认检查间隔为 1 秒。
- 每个 tick 读取当前时间、抖动配置和杀开关。
- 会话级任务直接从内存快照读取。
- 持久化任务从当前已加载快照处理，文件 watcher 只负责触发重载。
- 任务处理优先级固定为绑定任务、非绑定持久化任务、会话级任务。优先级只决定同一 tick 的处理顺序，不改变任务的目标会话。
- 绑定任务只检查目标会话的接纳状态。非绑定持久化任务需要同时满足项目锁和全局空闲门控。会话级任务需要满足当前会话空闲门控。
- 对每个任务按 `filter -> inFlight -> target resolution -> nextFireAt -> expiry -> fire` 的顺序处理。
- 绑定任务目标不可用时保持原触发锚点。跳过行为不能写入 `lastFiredAt`，也不能删除一次性任务。
- 同一 tick 内的持久化周期任务集中更新 `lastFiredAt`。

### 9.3 nextFireAt

首次发现任务时，以 `lastFiredAt` 或 `createdAt` 作为计算锚点。不得简单以当前时间作为所有任务的锚点，否则固定在罕见日期的 Cron 表达式可能被错误推迟到下一年。

`nextFireAt` 只作为运行时索引，不强制写入文件。对外返回时可由调度器实时计算并填充。

### 9.4 jitter

抖动必须由任务 ID、目标触发时间和稳定配置计算，保证同一任务在相同触发窗口内得到相同偏移。抖动不能改变 Cron 表达式本身，也不能让一次任务跳过下一次合法触发。

### 9.5 周期过期

周期任务默认受最大存活时间限制。`permanent` 任务不参与自动过期。过期判断基于 `createdAt`，并在下一次应触发时删除或产生明确的过期事件，不能静默继续执行。

### 9.6 遗漏的一次性任务

启动首次加载时，已过期的一次性任务不能自动执行原始 prompt。应转换为安全通知，要求用户选择“现在运行”或“永久丢弃”。通知中的原始 prompt 必须放进足够长的代码围栏，并当作不可信内容处理，避免把 prompt 内容解释为系统指令。

已经进入遗漏通知流程的任务要先标记为 pending 或从调度索引中移除，防止文件 reload 造成重复询问。用户选择后再通过统一 Runtime 提交，或永久删除任务。

### 9.7 任务状态与幂等

任务的运行时状态建议明确拆分为以下阶段：

```text
Scheduled
  -> Due
  -> ResolvingTarget
  -> Submitting
  -> Accepted
  -> Rescheduled 或 Deleted

Due -> SkippedTarget -> Scheduled
Due -> RejectedRetry -> Scheduled
Due -> Expired -> Deleted
```

- `Submitting` 期间保留 `inFlight`，同一任务不能并发提交第二次。
- 一次性任务只有收到 Runtime `Accepted` 或 `Queued` 回执后才删除。
- 周期任务只有在收到接纳回执后才推进 `lastFiredAt` 和下一次触发锚点。
- 队列满、Runtime 暂时关闭和目标会话暂不可用都回到可重试状态，重试必须复用同一个 `fire_key`。
- `fire_key` 由任务 ID 和该次计划触发时刻组成，例如 `cron:{task_id}:{scheduled_fire_at}`。它不使用当前重试时间，避免每次重试生成新的逻辑触发。
- Runtime 侧需要对 `fire_key` 做幂等接纳。Cron 层的目标是一次触发只产生一个已接纳提交，模型执行结果仍可能因为运行中断而需要恢复或重试。
- 进程崩溃发生在 Runtime 已接纳而 Cron 尚未写回任务状态的窗口时，恢复流程会复用同一 `fire_key`。若 Runtime 恢复日志无法保留该键，则系统语义为至少一次接纳，必须通过 `cron.duplicate_fire.count` 监测并告警。

### 9.8 进程、工作区与会话作用域

Core 允许一个进程同时管理多个会话和多个工作目录。Cron 插件不能把整个进程视为一个项目，因此调度状态按规范化项目根目录分区：

```text
CronPlugin
    └── WorkspaceCronRegistry
        ├── WorkspaceCronState(project_root A)
        │   ├── scheduled_tasks.json
        │   ├── scheduled_tasks.lock
        │   └── bound/session candidate resolver
        └── WorkspaceCronState(project_root B)
```

- 每个项目根目录拥有独立文件快照、watcher、锁和任务容量计数。
- 非绑定任务只在所属项目分区内选择目标会话，不能跨项目投递。
- 会话级任务按 `session_id` 保存，并且在任务创建会话结束时清理。
- 任务 ID 只要求在项目分区内唯一。跨项目事件和幂等键必须带上项目或会话维度，避免同名任务互相覆盖。
- 调度器可以使用一个进程级 tick 扫描多个工作区，也可以为每个工作区启动独立 tick。两种方式都必须保证每个工作区的锁和收束相互隔离。
- Cron CRUD 的上下文来自当前会话的工作目录。HTTP 请求如果显式提供 workspace，只能使用宿主已经绑定和授权的 workspace，不得使用请求正文中的任意路径建立任务归属。

建议新增 `CronSessionResolver` 端口，向调度器提供以下受信能力：

- 查询绑定会话是否活跃、是否忙碌、是否属于目标工作区
- 为非绑定任务选择当前工作区内可接纳的活跃会话
- 在会话关闭、Runtime 退役和工作区隔离时返回稳定状态

## 10. 会话绑定与多会话调度

### 10.1 绑定规则

- `bindSession=true` 的持久化任务只投递创建时记录的 `sessionId`。目标会话没有活跃 Runtime、已经关闭或无法通过项目归属校验时，本次跳过，不推进 `lastFiredAt`，也不删除一次性任务。
- `bindSession=false` 的持久化任务在工作目录匹配的活跃会话中选择目标。交互模式优先当前展示会话，其次选择最近活跃会话。没有合适会话时本次跳过。
- 非绑定持久化任务由项目锁 owner 负责触发。绑定任务按目标会话路由，不参与非绑定任务的全局锁竞争。
- 会话级任务随会话生命周期结束，不进入持久化文件，`bindSession` 对它没有效果。
- 持久化任务重新加载时必须验证绑定会话仍属于当前项目。会话恢复后，原绑定任务继续使用原 `sessionId`。
- `durable=true` 创建前需要确认绑定选择，缺省值为绑定当前会话。`CronUpdate` 不允许把持久化任务降级为会话级任务，使用稳定错误 `DOWNGRADE_NOT_ALLOWED` 映射为 `cron.invalid_request`。

### 10.2 目标会话不可用

目标会话暂时忙碌时正常排队。目标会话已关闭时，一次性任务保留并产生可观察失败状态，周期任务按重试策略处理。只有协议定义为永久不可恢复的错误时才自动删除。

### 10.3 多进程锁

项目目录级锁保证同一项目只有一个调度器实例拥有触发权。锁文件写入 owner identity 和 PID。非 owner 进程只做低频探测，在 owner 退出后尝试接管。

获得锁后仍需依赖 `inFlight` 和幂等键防止进程内重复。失去锁时立即停止新触发，但允许已进入 Runtime 的提交完成收束。

## 11. 工具、HTTP 和事件适配

### 11.1 工具适配

Cron 工具放在工具扩展层，建议拆为独立的 `tool-cron` 适配器。适配器只依赖 `CronService`，不读取任务文件，不调用调度器私有方法。

工具需要保留：

- 完整 Cron 字段校验
- 下一年内可达性校验
- 最大 50 个任务限制
- `durable` 和会话级行为
- teammate 不允许创建持久化任务的约束
- `humanSchedule` 和 `nextFireAt` 返回字段

### 11.2 HTTP 适配

现有 `core-openapi/src/v2/cron` 下的五个 HTTP 合约继续作为外部协议入口。HTTP handler 只负责：

- 解析路径和请求体
- 注入认证主体
- 调用 `CronService`
- 将领域错误映射为现有 HTTP 状态和 JSON 结构

handler 不直接访问文件或调度器。

### 11.3 公开事件

Cron 插件发布内部事实事件，并通过 `PublicEventMappingService` 映射为外部 `cron.task.fired`。事件至少包含：

- task id
- session id
- fired at
- prompt submission id
- recurring
- durable
- next fire time
- 处理结果或失败类别

事件发布失败不能回滚已经接纳的 Runtime 输入。应记录可重试的映射失败，并保持任务状态与提交幂等信息可恢复。

`cron.task.fired` 的语义是“调度提交已被接纳”，它不代表模型已经开始执行或已经完成。若需要结果观测，另设内部 `cron.task.started`、`cron.task.completed` 和 `cron.task.failed` 事件，并通过 `submission_id` 与 Agent Runtime 的 `AgentLoopStartEvent`、`AgentCompletedEvent` 或失败事件关联。

## 12. 错误与恢复

错误分类建议如下：

| 类别 | 示例 | 处理 |
| --- | --- | --- |
| 输入错误 | Cron 解析失败、不可达、字段冲突 | 创建或更新时拒绝 |
| 容量错误 | 已有 50 个任务 | 拒绝创建 |
| 存储错误 | 文件损坏、权限不足、原子替换失败 | 保留旧状态，报告错误，不丢任务 |
| 锁错误 | 无法获得项目锁 | 不触发，继续低频探测 |
| 会话错误 | 会话关闭、项目不匹配 | 保留任务并产生失败结果，按策略重试 |
| 队列错误 | 队列已满、Runtime 关闭 | 不删除一次性任务，等待重试或报告失败 |
| 重复提交 | 幂等键已存在 | 返回原提交回执，不重复执行 |

启动恢复时需要：

1. 读取并重新校验所有持久化任务。
2. 丢弃或隔离格式损坏的单条任务，不能阻塞整个文件。
3. 恢复周期任务的 `lastFiredAt` 锚点。
4. 处理遗漏的一次性任务。
5. 获取项目锁后再启动触发 loop。

## 13. 组件拆分建议

实现阶段建议保持以下职责边界：

```text
cron-contracts
    ├── model
    ├── service
    ├── submission
    └── events

cron 插件
    ├── domain
    │   ├── cron_expression
    │   ├── task_model
    │   └── validation
    ├── storage
    │   ├── file_store
    │   ├── session_store
    │   ├── atomic_write
    │   └── project_lock
    ├── scheduler
    │   ├── tick
    │   ├── next_fire
    │   ├── jitter
    │   ├── missed_tasks
    │   └── in_flight
    ├── service
    │   ├── crud
    │   └── submission
    ├── plugin
    └── public_events

tool-cron
    ├── CronCreate
    ├── CronList
    ├── CronGet
    ├── CronUpdate
    └── CronDelete
```

每个结构体属性和方法都应有注释。调度算法、文件锁、提交端口和错误映射应有独立测试，不把所有逻辑堆进一个 plugin 文件。

## 14. 测试策略

### 14.1 契约测试

- CRUD 请求和返回字段完整兼容
- `humanSchedule` 和 `nextFireAt` 计算稳定
- `durable`、会话级和 `bindSession` 语义兼容
- 50 个任务容量限制
- 权限范围映射

### 14.2 调度器单元测试

- 一次性任务只触发一次并在接纳后删除
- 周期任务触发后重排
- `lastFiredAt` 在重启后恢复正确锚点
- 固定日期和罕见日期表达式不会被错误推迟
- jitter 稳定且可复现
- 周期任务自动过期
- `inFlight` 防重复
- watcher reload 不重复触发
- 失去项目锁后停止新触发
- 多个工作区同时调度时互不共享任务、锁和容量

### 14.3 唤醒集成测试

- Cron 通过受信 `ScheduledPromptSubmissionService` 进入 acceptance 和 `SessionStateApi::enqueue`
- 输入带有 `InputOrigin::System { plugin: "cron", kind: "scheduled_task" }` 和 cron 元数据
- 空闲会话被 worker 唤醒并启动标准 loop
- 忙碌会话不被中断，输入在当前轮后执行
- headless 模式不依赖 UI 订阅者也能唤醒
- 队列满、会话关闭和 Runtime 收束时返回正确回执
- 同一幂等键不会重复进入队列

### 14.4 安全测试

- scheduled prompt 不绕过工具权限和审批
- 遗漏任务通知中的原始 prompt 不能注入系统指令
- HTTP 主体不能读取其他项目或会话的任务
- teammate 不能创建持久化任务
- 事件 payload 不泄露未授权 prompt 或会话信息

### 14.5 进程和恢复测试

- 两个进程只有一个获得项目锁
- owner 崩溃后其他进程可以接管
- 原子写失败保留旧文件
- 插件代次取消能够停止 tick、watcher 和锁探测
- 关闭时已接纳提交得到收束，不产生悬挂后台任务

## 15. 装配与交付变更

实现时需要同步更新：

- `CodeAgentContracts` 增加 `RunAgentRequest.input_origin` 可选字段并保持旧序列化兼容
- `core-runtime-services` 增加 `ScheduledPromptSubmissionService` 契约
- 新增 `cron-contracts` 包及工作区依赖
- 新增 `crates/core/plugins/execution-and-scheduling/cron`
- `contracts/core-plugins.json`
- 生成的 `core-plugin-catalog`
- 默认 `AssemblyPlan`
- 工具延迟发现目录和默认工具集合
- HTTP 路由装配
- `PublicEventMappingService` 的事件映射
- 相关文档和测试清单

本设计不在当前阶段修改这些文件，也不生成实现计划。

## 16. 验收标准

设计进入实现前，以下判断必须成立：

1. Cron 工具和 HTTP 入口不再直接访问任务文件。
2. Cron 触发后的输入只经过统一 Runtime 接纳路径，优先复用 `submit_prompt` / `run_agent`。
3. Runtime 能区分 Cron 内部输入和普通用户输入，但两者共用权限、审批和执行链路。
4. 忙碌会话不被 Cron 中断，headless 模式仍能主动唤醒。
5. 一次性任务只有在提交被接纳后才删除。
6. 跨进程只允许一个调度器拥有触发权。
7. 任务文件格式和外部 Cron 协议保持兼容。
8. `background_jobs` 不是 Cron 的必需依赖。
9. 所有关键并发、恢复和安全行为都有可执行测试。

## 17. 当前决策记录

- 采用独立 `cron` 逻辑插件。
- 完整兼容现有 Cron 协议。
- 不把 `background_jobs` 作为强制依赖。
- 采用 Runtime 统一 scheduled prompt 提交端口。
- 使用现有 Session State 队列和 Agent Runtime worker 唤醒机制。
- Cron 不直接执行 Agent，不创建第二套 query loop。
- 当前只完成设计分析和设计文档，不进入实现阶段。

## 18. 第二轮设计审查结论

本轮审查重点核对了设计文档与当前 CodeAgentCore 的真实 Runtime 实现，以及参考 Cron 文档中的绑定任务格式。

### 18.1 已修正的设计问题

1. **绑定任务文件结构**

   设计从只有 `tasks` 数组修正为 `{ tasks, boundTasks? }`。`bindSession=true` 的任务需要持久化 `sessionId`，旧文件中混放在 `tasks` 的绑定任务读取时迁移到绑定视图。

2. **绑定和非绑定的触发门控**

   绑定任务按目标会话路由，不参与非绑定任务的全局锁竞争。目标会话不可用时跳过并保留原锚点。非绑定持久化任务继续由项目锁 owner 负责，并受全局空闲门控约束。

3. **系统来源的信任边界**

   当前 `RunAgentRequest` 的 `is_mute` 可以表达静音，但普通 acceptance 会将输入来源设为 `User`。Cron 不能只调用公开 `run_agent` 就获得系统来源。实现必须增加 Runtime 内部的受信系统输入接纳端口，统一复用现有 admission、恢复和队列逻辑，再由 Runtime 写入 `InputOrigin::System`。

4. **`isMeta` 与 `is_mute` 的关系**

   CodeAgent 的 `isMeta` 是队列和 UI 元数据。Core 的 `is_mute` 只控制事件广播，消息仍然落盘并进入模型上下文。两者不能直接等价，Core 应以 `InputOrigin::System` 表达来源，以 UI 投影规则决定展示效果。

5. **触发事件语义**

   `cron.task.fired` 定义为接纳成功事件，而非模型完成事件。执行结果通过 Runtime 的提交编号和 Agent 事件关联，避免消费者误把 fired 当作 completed。

6. **崩溃窗口与幂等**

   Cron 采用稳定 `fire_key` 和 Runtime 接纳幂等。一次性任务在接纳后删除，周期任务在接纳后写回锚点。跨进程崩溃窗口不能由内存 `inFlight` 单独消除，恢复日志或 Runtime 幂等账本必须保留接纳键，否则只能声明至少一次语义并提供重复触发指标。

### 18.2 已固定的接口决策

- Core 的规范写入路径为 `.cac/scheduled_tasks.json` 和 `.cac/scheduled_tasks.lock`。`.codeagent` 只作为参考实现路径，若需要迁移，必须采用单向、可审计的迁移流程，不能同时合并两个目录中的任务。
- `ScheduledPromptSubmissionService` 放在 Core 的 `core-runtime-services` contracts 中，作为跨插件的通用系统输入端口。Cron 依赖这个端口，不依赖 Agent Runtime 私有模块。
- Agent Runtime 提供受信的 `admit_system_input` 内部路径。它复用现有会话串行锁、容量检查、恢复登记、State 队列和 worker 唤醒，并写入 `InputOrigin::System`。
- `AgentRuntimeApi::run_agent` 保持面向普通输入的语义。Cron 不通过这个公开入口伪造系统输入。
- 为了让系统来源和 `fire_key` 在恢复后保留，`CodeAgentContracts` 的 `RunAgentRequest` 需要增加可选的 `input_origin` 字段，旧调用缺省为 `User`。该字段只由受信的系统输入端口构造，HTTP `prompt_async` 不接受外部传入。
- 目标会话没有在册 Runtime 实例时，绑定任务等待目标会话恢复。非绑定任务只选择当前工作目录匹配且可接纳的活跃会话。Cron 不在缺少会话上下文时凭空创建新会话。
- `fire_key` 复用 Agent Recovery 的 `submission_id`。Recovery journal 已对 `(session, submission)` 做唯一约束，系统输入路径必须把同一个 `fire_key` 传入 recovery admission，以便进程重启后识别已接纳提交。
- Cron 调度状态按规范化项目根目录分区，由 `WorkspaceCronRegistry` 管理多个工作区。每个工作区独立锁、文件快照、watcher 和容量计数，非绑定任务不能跨工作区选取会话。

这组决策保留了当前 Runtime 的安全边界，并避免 Cron 直接依赖 `AgentInstance`、worker 或私有队列实现。
