# Agent协同 · Agent Team 设计：配置

> 本文是 [Agent协同 · Agent Team（团队）设计](../team.md) 的一部分，包含原设计文档的第 3.1.6.10 节。各章内容原样保留，章节编号沿用拆分前的设计文档。

## 3.1.6.10 配置设计

> **实现状态（2026-12-09）**：🟡 本节按合并设计 §2.9 口径定稿；兼容环境变量由宿主统一解析，团队不自行解析、不另设读取点。
> 任务侧已接通：服务槽 `TaskJobsService`（`codeagent.execution.task-jobs`）在契约仓
> `task-jobs-contracts::services`，协同插件内用 `ports/task_jobs.rs::TaskJobsRuntime` 适配；它是**必需依赖**
> （`.require`），槽缺席时代次停在 `Pending`、不进入装配（`DisabledTaskRuntime` 桩已删除）。
> 团队的 REST 与事件（见 [接口](12-interfaces.md) / [SSE](13-events-and-sse.md)）均已落地。

配置分三类，**不混用**：能力开关（兼容启动参数/环境变量，任一开启即启用）、团队侧 settings 强类型字段（行为参数）、任务侧配额（**通知预算未落地**，归属附件注入路径按轮计数，团队只消费结果、不读取）。

### 1. 三类配置总览

| 类别 | 载体 | 解析方 | 团队侧用法 |
|---|---|---|---|
| ① 能力开关 | `--agent-teams`（启动参数）、`CODEAGENT3_EXPERIMENTAL_AGENT_TEAMS`（环境变量） | 宿主统一解析 | 决定团队工具是否注册、建队是否受理；创建成员时把开关传给成员会话 |
| ② 团队行为参数 | settings 强类型字段 | `ConfigSchemaRegistry::register_fields` + `SettingsProvider::read_config` | 成员运行方式、默认模型、先出计划默认、保留期 |
| ③ 配额（通知预算未落地） | 兼容环境变量 | 宿主与任务注册表；预算归附件注入路径 | 深度/并发门控由子代理派发层与任务注册表承担；**通知预算没有实现**，归属 `context/attachments` 的按轮计数，团队不读取 |

### 2. 能力开关

| 项 | 约定 |
|---|---|
| 键 | `--agent-teams`（启动参数）、`CODEAGENT3_EXPERIMENTAL_AGENT_TEAMS`（环境变量）；**任一开启即启用** |
| 默认 | 开启（特性开关 `team.enabled` 未配置时按开启处理；显式 `false` 才关闭） |
| 生效 | 建队与成员创建时读取；**创建成员时把该开关传给成员会话**（成员会话继承团队能力标记，用于恢复与身份补齐） |
| 关闭时行为 | 团队工具（建队/解散/成员管理/发消息）**不注册**到 `ToolCatalog`；即便工具清单已随会话恢复带入，建队与成员派发也直接拒绝并返回"功能未开启"；`team.*` 事件不发射；已有档案仍可只读查看，但不提供任何写接口 |
| 冲突口径 | 两个来源只要有一个开启即为启用；不存在"环境变量优先于启动参数"的二次判定，避免出现第二个开关事实源 |
| 不做的事 | 不新增独立的 feature flag 键：总开关统一经特性开关 `team.enabled` 读取（缺省 `true`，显式 `false` 才关闭）；`--agent-teams` / `CODEAGENT3_EXPERIMENTAL_AGENT_TEAMS` 保留为启用入口 |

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
3. 保留期只由团队读取；任务记录保留期由任务注册表按自身字段处理，两者不互相借用。

### 4. 派生、配额与启动（宿主解析，团队与子代理消费结果）

| 变量 | 默认与作用 |
|---|---|
| `CODEAGENT_MAX_NESTED_AGENT_DEPTH` | `5`。深度从 0 计，超过上限拒绝派生 |
| `CODEAGENT_MAX_RUNNING_SUBAGENTS_PER_SESSION` | `10`。单会话派发上限，按根会话原子预留，已预留槽位计入；会话满直接拒绝。同一次工具响应中超过 10 个并行调用的部分在工具调度器内排队，单批工具并发 10 由宿主有效配置控制 |
| `CODEAGENT3_TEAMMATE_COMMAND` | 可选的受信任启动程序路径，供成员后端启动外部执行体时使用；未设置时 in-process 成员直接经 `run_agent` 启动，不做任何外部程序调用。派生时显式设置优先于会话默认和环境默认 |

团队不自行计数、不另建槽位登记：派发门控（嵌套深度、子代理并发）只统计子代理，团队成员的派生
不走它；但**任务注册表的配额**按 owner 统计所有未终结 job，不区分 `counts_as_subagent`
（`TaskJobsRegistry::live_count` 只看 job 是否终态），而成员轮次的 `owner` 是 leader 会话。因此
成员轮次**会占用 leader 会话的 `max_running_per_session` 配额**，与子代理共享同一条额度；这是与
"不占子代理并发槽位"不同的第二重口径，不要混读。
`TaskJobsService` 是必需依赖，缺席时代次停在 `Pending`、不进入装配（见 team/18 §2.1 第 1 条），
并发口径不变。成员轮次**登记被拒只记一条 WARN**（`task_id` 按 `None` 处理、本轮继续，
见 team/18 §2.1 降级第 0 条），不把任务侧错误上抛给成员派发的调用方；只有子代理派发侧的
`QuotaExhausted` 才映射为"并发超限"。也就是说配额耗尽时两种形态的处理不对称：子代理派发失败，
成员轮次则降级为 `task_id = None` 继续跑。`TaskRuntimePort` 的实现在插件内（`TaskJobsRuntime`），
本模块不直接依赖 `task-jobs` 插件 crate。

### 5. 清理与保留

| 变量 | 默认与作用 |
|---|---|
| `CODEAGENT_CLEANUP_ORPHANED_TEAMS_DAYS` | `7` 天。保留天数仅接受正整数，非法值回退默认并告警一次 |
| `CODEAGENT_CLEANUP_ORPHANED_TEAMS_DISABLED` | 默认**未禁用**；禁用值为 `1`。置位后整体关闭孤儿团队清理，不做保留期判定 |
| 优先级口径 | 两者与 `team.orphanRetentionDays` 指向同一语义，以宿主解析后的有效值为准；团队侧只读一处有效值，避免两个默认值打架（**待落地**：最终由谁持有权威值需与 Task/配置负责人确认） |

回收动作：只清理"能解析 + 无活跃成员 + 超保留期"的档案；先处理已登记工作树，再清团队目录；任务记录按 `cleanupPeriodDays`（默认 30 天）归档或删除；无法确认时记待处理，其它团队继续。

**落地口径（2026-12-15）**：触发点已接线——插件装配（`apply`）完成时用代次任务调用
`sweep_orphans_as` → `sweep_all`（装配期没有会话，因此不排除任何会话）；`SessionClosedEvent` /
`SessionDeletedEvent` 到达时调用 `reclaim_session_teams_as`，收尾事件会话登记的团队（先终止成员，
再整目录删除）。上表两个环境变量**仍未读取**：保留期当前是装配常量 `ORPHAN_RETENTION_DAYS = 7`，
禁用开关也没有实现；接入环境插件时再按"唯一权威值"口径补上。

### 6. 通知预算（**未落地**：归属附件注入路径按轮计数）

| 变量 | 默认 | 封顶 | 说明 |
|---|---|---|---|
| `TASK_NOTIFICATION_RESULT_MAX_CHARS` | 8,000 字符 | 32,000 | 通知结果摘要长度；成员一轮汇报摘要约 120 字符，远低于该预算 |
| `TASK_NOTIFICATION_MAX_PER_TURN` | 5 条 | 200 条 | 每轮通知条数；默认值存在规格冲突（子代理规格约 5 条、环境审计表默认 10 条），本期取 5 条并保留变量覆写与硬上限，由接口/客户端负责人确认（见合并设计 §2.10） |
| `TASK_NOTIFICATION_MAX_CHARS_PER_TURN` | 32,000 字符 | 160,000 | 每轮通知总字符预算，超预算留到下一轮 |

> 这三个变量**只有设计口径、没有实现**：仓库里没有读取 `TASK_NOTIFICATION_*` 的代码，任务注册表也不读。
> 去重已经由登记簿"首个终态生效"保证；**预算**的归属方是**附件注入路径**（`context/attachments` 的
> 按轮计数）：注入侧统计本轮条数与字符数后截断，超出部分留到下一轮。落地前不得把这几项写成现有能力。
> 团队只影响"成员汇报摘要"这一项（约 120 字符），不读取上述三个变量、不做二次截断。

### 7. 解析规则与非法值

1. **兼容环境变量由宿主统一解析**：团队侧不调用环境变量读取、不缓存原始字符串，只消费解析后的有效值。
2. 配额取有效正整数；非法值（负数、非数字、空串）**回退默认并对该配置项记录一次告警**——同一次进程生命周期内同一配置项只告警一次，不逐次刷屏。
3. 硬上限是规格目标（如通知预算封顶 32,000 / 200 / 160,000）；**预算本身未落地**（见第 6 节），落地时配置试图超过上限按上限生效并告警一次。
4. 团队总开关缺失或非法时按"关闭"处理，并记 `team switch unreadable`（WARN，与第 2 条第 2 点共用限频）。
5. 后台总开关优先于自动切换（`CODEAGENT3_DISABLE_BACKGROUND_TASKS` / `CODEAGENT3_AUTO_BACKGROUND_TASKS` 等 Task 侧开关）：这些开关只影响任务注册表，团队不参与判定；`TaskJobsService` 是必需依赖，缺席时代次停在 `Pending`、不进入装配，因此**没有**“不登记任务、只走成员台账”的降级形态（`DisabledTaskRuntime` 桩已删除）。服务在位时成员每轮都登记任务并结算；注册表侧的后台开关不由团队判断——`TaskRuntimePort::is_available` 恒为 `true`，它只是端口自述能力，不是降级开关。

### 8. 待落地清单

| 项 | 状态 | 说明 |
|---|---|---|
| 总开关是否迁到特性开关接口 | ⛔ 待落地 | 本期按 `--agent-teams` / `CODEAGENT3_EXPERIMENTAL_AGENT_TEAMS` 执行；`FeatureFlagSdk::is_on` 的键与注册时机需配置插件确认 |
| `teammateMode` 的 `auto` / 分屏枚举值 | 🟡 S1 基础层已落地 | 枚举解析、探测快照与 `auto` 决策、显式请求的可操作拒绝、启动器与租约判定见[分屏成员后端](20-split-pane-backend.md)；建队请求字段、团队级模式缓存、成员宿主与端到端执行 ⛔ 未落地（S2/S3） |
| 保留期三处来源的权威值 | ⛔ 待落地 | `CODEAGENT_CLEANUP_ORPHANED_TEAMS_DAYS`、`..._DISABLED` 与 `team.orphanRetentionDays` 需与 Task/配置负责人定唯一权威 |
| `TASK_NOTIFICATION_MAX_PER_TURN` 默认值冲突 | ⛔ 待落地 | 5 条与 10 条取一，需接口/客户端负责人确认 |
| settings 字段注册的 schema 版本与迁移 | ⛔ 待落地 | 注册单元与命名空间需与配置插件确认后再定 |

