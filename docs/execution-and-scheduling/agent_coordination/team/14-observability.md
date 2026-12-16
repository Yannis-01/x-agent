# Agent协同 · Agent Team 设计：可观测

> 本文是 [Agent协同 · Agent Team（团队）设计](../team.md) 的一部分，包含原设计文档的第 3.1.6.7 节。各章内容原样保留，章节编号沿用拆分前的设计文档。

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
3. **团队只发团队语义事件**：13 类 `team.*` 已声明，其中 5 类（成员状态/档位/终止、收件箱消息、团队删除）经插件内唯一出口 `context.emit::<E>()`（`team::events::TeamEventSink`）发出，由插件自己的 `EventMapping` 公开投影映射为 SSE；其余 8 类缺事实来源，未发射、未登记。发布失败只记 `team event not routed`（WARN）并继续，不阻塞主流程；事件丢失时界面靠 5 个 REST 查询恢复。
4. **失败不重投**：事件与指标都不是可靠队列，没有本地落盘重投；投递重试语义属于 Task 服务的 outbox 与 SSE 重连，团队不复用。

---

