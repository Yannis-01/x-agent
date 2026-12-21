# Agent协同 · Agent Team 设计：异常场景

> 本文是 [Agent协同 · Agent Team（团队）设计](../team.md) 的一部分，包含原设计文档的第 3.1.6.3 节的「6. 异常场景设计」。各章内容原样保留，章节编号沿用拆分前的设计文档。

### 6. 异常场景设计

**实现状态**：✅ Team 侧错误映射已落地（`AgentCoordinationError`，32 个变体 + 稳定 `code()`）；任务侧已落地（`TaskJobsService` 是必需依赖，`TaskRuntimePort` 由 `TaskJobsRuntime` 适配且 `is_available()` 恒为 `true`）。下表是实际处理规则。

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
| `InstanceLimit` | `instance_limit` | `the agent runtime instance limit was reached` | 派生/唤醒时运行时实例容量已满（已有实例继续运行） |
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
| `Runtime { detail }` | `runtime` | `the agent runtime call failed: {detail}` | `AgentRuntimeService`（`QueueFull`/`AgentOptionsConflict`/`ReportExpired`/`WorkerFaulted`…） |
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
| 系统错误 | 实例容量不足（`InstanceLimit`） | 派生/唤醒返回 `AgentCoordinationError::InstanceLimit`（上游 `AgentError::InstanceLimit`，码 `instance_limit`），工具据此告诉模型停止重复派发；派生失败时成员不登记进名册，避免"名册有、实例无"；提示先终止空闲成员 |
| 系统错误 | 排队输入已满（`QueueFull`） | `max_pending_inputs = 64`；唤醒时 `QueueFull` 降级为"本轮不唤醒"（消息仍在邮箱，等 leader 下次 `Idle`），派生时降级为报错 |
| 系统错误 | 读取已过期的执行结果（`ReportExpired`） | 这是 agent-runtime 的 `SubmissionReport` 保留窗口（`outcome_retention = 3600s`、`outcome_capacity = 1024`），与 Task 的 `read_output` 无关；团队**不依赖**回读报告：空闲原因/完成状态/失败原因在 run settle 时立即写入邮箱 |
| 业务逻辑错误 | 唤醒/派生时请求的身份字段与实例当前身份不一致（`AgentOptionsConflict`） | 团队持有 `AgentOptions` 冻结快照（含 `extras`、`source`、`agent_type`），身份字段逐项复用；身份变更（成员名/颜色/角色）一律 `dispose` 后重建，禁止原地改 `extras`。运行期旋钮（`model`/`system_prompt`/`tool_policy`）由 Runtime 的默认合并规则刷新 |
| 系统错误 | 任务配额耗尽（`TaskError` 配额语义） | 会话派发配额默认 10、嵌套深度默认 5，按根会话原子预留（`QuotaReservation`）；派生失败返回 `AgentCoordinationError::ConcurrencyExceeded`（上游 `TaskError::QuotaExhausted` 的语义）并给出当前值与上限；唤醒不占新配额（复用同一成员实例） |
| 系统错误 | 任务状态或版本冲突 | 档案用 `revision` CAS、任务用 `TaskId + attempt + revision` CAS；冲突重读后重试一次，仍冲突返回 `AgentCoordinationError::Task`（上游 `TaskError::Conflict`）；停止与完成竞争**返回胜出的终态**（幂等），晚到的完成回调不得把已 `Stopped` 的代次改为成功 |
| 系统错误 | Task 服务运行时不可用（`TaskError` 不可用语义） | 返回 `AgentCoordinationError::Task`；降级规则：后台不可用 → 同步执行；仍不可用则**不登记任务、仅会话转录可查**（成员工作记录在 `{session_dir}/subagents/agent-{agent_id}.jsonl`） |
| 系统错误 | 任务历史缺失（`TaskError` 历史缺失语义） | `TaskRuntimePort` 找不到已归档代次时返回 `TaskError::NotFound`，**不重放、不重建**副作用；向调用方给出可操作的"重新派发"提示 |
| 系统错误 | 任务存储故障（`TaskError` 存储语义） | 返回 `AgentCoordinationError::Task`（上游 `TaskError::Unavailable`）→ 500；已受理的执行继续收敛，恢复与审计索引保留，清理未完成记待办、不阻塞主流程 |
| 系统错误 | 任务停止失败（`TaskRuntimePort::stop(task_id, origin)` 报错） | 以"已退出、任务归属待清理"收尾并留记录，不反复重试（F-TC-18）；存在待解绑任务时返回部分收尾状态，不宣称全部动作已完成 |
| 系统错误 | 任务输出读取失败/越界 | `TaskRuntimePort::output_ref(&TaskHandle)` 只返回受控 `OutputRef`；越界、重解析点、超限（单次 8 MB、文件上限 5 GB）一律拒绝并给截断标记，不返回未经校验的裸路径 |
| 系统错误 | 附件未登记序列化服务 | 3 个团队附件类型必须在 `prepare` 阶段完成 `register_attachment_serialize_service`；漏登记时附件不进入模型请求，按"本轮不注入该附件 + 记日志"降级，禁止静默丢弃成员汇报 |
| 系统错误 | session-meta 写入时会话非 Active | 返回 `AgentCoordinationError::Meta`（上游 `MetaError::NotActive`）；成员归属指针必须在派生后、`run_agent` 前写入（此时会话 Active）；写入失败按"成员无持久身份"降级：仅内存名册可查，重启后不可恢复，记日志不重试风暴 |
| 系统错误 | 任务注册表缺席（`TaskJobsService` 未发布） | 不适用：任务注册表是**必需依赖**，缺席时代次停在 `Pending`、不进入 `apply`，成员轮次不会发生（`DisabledTaskRuntime` 桩已删除）。服务在位时成员每一轮 `register` + 结算 `finish`，对模型透明 |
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
| 安全类异常 | 隔离区（成员工作副本）清理误删 | 工作副本目录存在未提交变更时不删除，保留目录并在结果里报告路径与原因；会话级 `session-worktree` 已按这条规则实现（有变更保留），团队派生成员当前不建立副本，规则保留 |
| 安全类异常 | 身份缺失者获得负责人能力 | 已知放宽（F-TC-05）：无成员身份但持有团队上下文者按 leader 处理；成员身份由会话恢复阶段用 `membership` 指针补齐；明确未知成员返回"身份未解析" |
| 系统负载 | 多成员同时空闲汇报 | 每收件人独立邮箱 + 按序追加 + `seq` 单调，写不排队；唤醒侧受 `max_pending_inputs = 64` 约束，超限走 `QueueFull` 降级 |
| 系统负载 | 大量孤儿团队堆积（历史崩溃遗留） | 启动只回收能解析、非当前会话、无活跃分屏成员且超过默认 7 天的档案；先处理已登记工作树再清团队目录；单个团队失败不阻塞其他（F-TC-19） |
| 系统负载 | 分屏成员崩溃后残留 | 本期无跨进程成员（⛔ 后置：需独立进程 + IPC 桥 + 跨进程租约）；10 分钟无进展由看门狗按每 60 秒检查处理，判死后按阶段阈值 + 30 秒缓冲收场。分屏后端落地后才引入"每成员一个租约文件、单写者、原子替换、含 seq/TTL/pid"（F-TC-19） |

---

