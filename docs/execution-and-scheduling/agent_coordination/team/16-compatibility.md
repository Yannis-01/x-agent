# Agent协同 · Agent Team 设计：资产兼容

> 本文是 [Agent协同 · Agent Team（团队）设计](../team.md) 的一部分，包含原设计文档的第 3.1.6.9 节。各章内容原样保留，章节编号沿用拆分前的设计文档。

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

