# Agent协同 · Agent Team 设计：数据模型

> 本文是 [Agent协同 · Agent Team（团队）设计](../team.md) 的一部分，包含原设计文档的第 3.1.6.5 节。各章内容原样保留，章节编号沿用拆分前的设计文档。

## 3.1.6.5 数据模型设计

**实现状态：✅ Team 侧数据模型已落地**（`crates/core/contracts/agent-coordination-contracts/src/team/type.rs` + 插件 `team/` 的持久化实现）。目录约定已确定（`{config_home}/teams` 已在 `permission` 插件的系统白名单 `SystemWhitelistEntry::TeamsDir` 中放行）；成员任务输出由 Task 服务的 `OutputRef` 承载（🟡 Task 侧未落地，本插件以 `TaskRuntimePort` + `DisabledTaskRuntime` 降级）。

### 1. 存储模型说明

本子模块**不涉及数据库表**（Task 元数据在 Task 侧由 SQLite 承载，团队不碰）。持久化资产由四部分组成：

| 资产 | 位置 | 写入方式 | 事实源与约束 |
|---|---|---|---|
| 团队档案 | `{config_home}/teams/<teamName>/team.json` | 临时文件与目标文件**同目录** → 刷盘 → 校验版本（`revision`）→ 原子替换 | 磁盘唯一事实源；**读失败与"无此团队"必须区分**，读失败或档案损坏时**保留原件**，不得用空档案覆盖 |
| 成员消息箱 | `{config_home}/teams/<teamName>/mailbox/<recipient>/<sender>.jsonl` | 单写者追加（`StorageService::append_jsonl`，或 `FileStore::write_text` 整体替换） | **每个 (发送者, 收件人) 一个文件、只有一个写者**，因此不需要跨进程文件锁；读方按目录扫描 + 每文件只读尾部 |
| 成员归属指针 | session-meta `(plugin_name = "codeagent.team", name = "membership")` | `SessionMetaService::set_session_meta`（要求会话处于 Active，否则 `MetaError::NotActive`） | 随会话转录恢复、跨进程可读；值 `{ team_id, team_name, member_id, member_name, color, role }` |
| 成员任务输出 | 由 Task 服务的 `OutputRef` 承载（内部受控引用，对外经适配器投影为 `output_file`） | 团队不直接写 | 团队只持有 `TaskId`，读取走 `TaskService::read_output(ctx, TaskId, OutputReadOptions)` |

> **主键与最后更新时间适用性说明**：团队档案以 `team_id` 为稳定主键（`name` 作为文件名与检索键，改名不换 ID），并维护 `revision`（每次成功写入自增，用于版本校验与事件去重）与 `updatedAt`；成员记录以 `member_id` 为主键、以 `member_agent_id` 关联运行实例，同样维护 `updatedAt`。消息箱是**追加写日志**而非状态快照，以 `(team, recipient, sender)` 文件内的 `seq` 为序（另有全局唯一 `messageId`），不单独维护 `updatedAt`——文件顺序即时间顺序，跨文件排序用 `timestamp`。

### 2. 内存数据结构

#### 2.1 会话级状态（按 sessionId 隔离）

| 数据结构 | 键 | 值 | 说明 |
|---|---|---|---|
| `TeamPorts` | 字段 | 各层端口 | 协调器的上游依赖（六层 + 运行时 + 目录布局 + 名册求值端口） |
| `TeamCoordinator.cache: Arc<TeamContextCache>` | 团队名 | 名册快照 | 与 `CoordinatorTeamContext` **共享同一个 `Arc`**：求值端口写、静态段读 |
| `TeamCoordinator.color_index: Mutex<BTreeMap<String, u32>>` | 团队名 | u32 | 识别色轮转下标；取色即推进（同一团队按派生顺序取色，不同团队互不影响；派解散时清除该团队条目） |
| `TeamSessionState.location_degraded: bool` | — | bool | 会话级降级标记：请求的运行位置不可用时置位，本会话后续请求直接命中 in-process |
| `TeamSessionState.color_index: u32` | — | u32 | **本会话**的识别色位置（与协调器里按团队的上限配合；进程内、不落盘） |
| `MemberLedger` | `(团队, 成员)` | 在途轮次 | 后台轮次台账：`spawn` 记账、`cancel_all`/`cancel_member`/`drain` 结束轮次、`running_rounds` 读在飞数 |

> 原稿的 `TeamSessionState.team`（档案缓存）、`pending_closures`（`ClosureState`）与 `last_seen` 已删除：档案缓存归 `TeamContextCache`，关闭协商状态归 `ShutdownCoordinator`，存活观测由 `liveness::derive_phase` 按运行时信号推导——三者都不再挂在会话状态上。

#### 2.2 进程级常量与配置

| 名称 | 类型 | 说明 |
|---|---|---|
| `COLOR_PALETTE` | `&'static [&'static str]` | 识别色调色板（8 色轮转，超 8 重复） |
| `HEARTBEAT_INTERVAL` | `Duration` | 成员端阶段记录与迭代进度更新间隔（15s） |
| `HEARTBEAT_THRESHOLDS` | `HeartbeatThresholds` | 分级存活阈值（spawning 60s / querying 300s / tool_running 600s / idle 60s / terminating 30s / crashed 0s + 30s 缓冲） |
| `DISBAND_WAIT_TIMEOUT` | `Duration` | 解散团队等待时限（10s） |
| `DISBAND_POLL_INTERVAL` | `Duration` | 解散轮询间隔（0.5s） |
| `MAILBOX_TAIL_READ_BYTES` | `usize` | 读消息箱时每文件只读尾部的字节上限（避免整文件载入） |
| `MESSAGE_RECORD_LIMIT` | `u32` | 界面消息记录上限（50 条） |
| `WAKEUP_SUMMARY_MAX_CHARS` | `usize` | 唤醒通知摘要上限（约 120 字符） |
| `team.enabled`（feature flag） | `bool` | 团队总开关，经 `FeatureFlagSdk::is_on` 读取；**未配置按开启**（只有显式 `false` 才关闭），开关服务缺席时按开启并记 WARN。合并设计另有 `--agent-teams` / `CODEAGENT3_EXPERIMENTAL_AGENT_TEAMS` 两个启用入口 |
| `teammateMode` / `teammateDefaultModel` / `cleanupPeriodDays` | 强类型字段 | 经 `ConfigSchemaRegistry::register_fields` 注册 + `SettingsProvider::read_config` 读取（不是任意 key/value） |
| `CODEAGENT_CLEANUP_ORPHANED_TEAMS_DAYS` / `..._DISABLED` | 环境变量 | 默认 7 天 / 未禁用，保留天数仅接受正数，禁用值 `1`；**本仓当前未读取，待落地** |

### 3. 文件存储格式——团队档案 JSON

团队档案持久化到 `{config_home}/teams/<teamName>/team.json`：

```json
{
  "teamId": "team_xxxx",
  "name": "refactor-team",
  "description": "并行重构团队",
  "createdAt": "2026-11-24T10:00:00Z",
  "updatedAt": "2026-11-24T10:05:00Z",
  "revision": 7,
  "leaderId": "agent_lead",
  "leaderSession": "sess_xxxx",
  "hiddenTerminalPages": [],
  "allowedPaths": [
    { "path": "/src", "capability": "write", "addedBy": "leader", "addedAt": "2026-11-24T10:00:00Z" }
  ],
  "members": [
    {
      "memberId": "member_yyyy",
      "name": "explorer-1",
      "memberAgentId": "agent_yyyy",
      "agentType": "teammate",
      "backend": "in-process",
      "pageId": null,
      "cwd": "/path/to/cwd",
      "worktree": null,
      "initialTask": "审查 src/team.rs",
      "model": "inherit",
      "color": "blue",
      "subscription": "default",
      "forcePlan": false,
      "status": "running",
      "permissionMode": "default",
      "taskId": "task_zzzz",
      "joinedAt": "2026-11-24T10:01:00Z",
      "updatedAt": "2026-11-24T10:03:00Z"
    }
  ]
}
```

字段约束与解释范围：

- `revision` 是档案版本：每次成功写入自增，写入前校验读到的版本，冲突则重读合并后重试一次（**不做无限重试**）；事件侧用 `revision` 或消息 ID 去重。
- `status` 只是**上次可见快照**，恢复后成员状态一律以 `AgentRuntimeService::status(member_session)` 为准，不信任磁盘值；`status` 与 `taskId` 对应的 Task 状态相互独立。
- `taskId` 记录最近一次 `TaskService::register` 返回的编号，仅用于展示与收尾关联；进程重启后 Task 元数据由 Task 服务对账恢复，旧编号可能失效（失效判定与重关联**待落地**）。没有登记时为 `null`。
- `hiddenTerminalPages`（合并设计称"隐藏页"）、`allowedPaths` 是 **TUI 语义，插件只存不解释**——团队不做权限判定，路径放行仍由 `permission` 插件按规则作用域处理。
- `memberAgentId` 必须与成员会话的 `AgentOptions.agent_id` 一致；`AgentOptions.extras` 与 `source` 参与实例复用逐字段比较，因此改身份只能 `dispose` 重建，不能就地改档案后复用实例。
- `worktree` 字段先保留，但工作树能力本身 ⛔ 桩（`session-worktree` 返回 "not implemented"），本期恒为 `null`。
- 写入一律整体替换（同目录临时文件 → 刷盘 → 版本校验 → 原子替换），不做局部 patch；解析失败或读失败视为**损坏/读失败**，与"文件不存在（无此团队）"分别报错，并**保留原件**等待人工或下次修复。

### 4. 文件存储格式——成员消息箱

**布局**：`{config_home}/teams/<teamName>/mailbox/<recipient>/<sender>.jsonl`——**每 (发送者, 收件人) 一个分片文件，分片只有一个写者（该发送者）**。收件人的已读游标另存（见下方"已读游标"），不写进发送者的分片。

```jsonl
{"seq":1,"messageId":"msg_0001","sender":"leader","recipient":"explorer-1","body":"请审查 src/team.rs 的变更","timestamp":"2026-11-24T10:02:00Z"}
{"seq":2,"messageId":"msg_0002","sender":"explorer-1","recipient":"leader","structured":{"type":"idle_report","reason":"turn_finished","completion":"completed","task_id":"task_zzzz"},"timestamp":"2026-11-24T10:03:00Z"}
{"seq":3,"messageId":"msg_0003","sender":"leader","recipient":"explorer-1","structured":{"type":"close_request","request_id":"req_aaaa"},"requestId":"req_aaaa","expiresAt":"2026-11-24T10:10:00Z","timestamp":"2026-11-24T10:06:00Z"}
```

| 字段 | 必填 | 说明 |
|---|---|---|
| `seq` | 是 | 文件内单调递增序号，写者自增；恢复后从文件尾部最大 `seq` + 1 续写 |
| `messageId` | 是 | 全局唯一消息 ID，用于事件去重与"已读不回放" |
| `sender` / `recipient` | 是 | 发送方 / 接收方名（二者共同决定文件归属） |
| `body` | 否 | 自然语言正文（纯文本消息必填） |
| `structured` | 否 | 结构化协议消息，6 类之一（`idle_report` / `close_request` / `close_rejection` / `task_assignment` / `rule_update` / `mode_set_request`）；`body` 与 `structured` 至少一个存在 |
| `requestId` | 否 | 协议消息的请求关联 ID：审批与退出答复按 `(requestId, 发送者, 目标, 有效期)` 匹配，首个有效答复生效 |
| `expiresAt` | 否 | 协议消息失效时间；过期答复无效并向成员返回拒绝 |
| `timestamp` | 是 | 写入时刻（跨文件排序依据） |
| ~~`readAt`~~ | — | **不存在**：已读是收件人的状态，不是消息的属性（原因见下） |

**已读游标（收件人单写者）**

- **为什么不在消息记录里**：`<sender>.jsonl` 是发送者的文件。如果收件人把自己的"已读"写回去，这个文件立刻变成多写者，单写者模型失效，文件锁 + 重试 + 退避又得回来。所以已读状态必须落在**只有收件人能写**的地方。
- **内容**：`{ revision, cursors: { "<sender>": { last_read_seq, read_at } } }`。`seq <= last_read_seq` 即视为已读；跨 sender 各按自己的游标判断；广播时每个收件人各自推进自己的游标。
- **落点（实现二选一，首选 1）**：
  1. **收件人会话的 session-meta**：`(plugin_name = "codeagent.team", name = "mailbox_cursor")`。随会话转录持久化、随会话恢复重建、跨进程可读；写要求会话 Active，读不要求。
  2. **`<recipient>/_cursor.json`**：同一内容，`FileStore::write_text` + `revision` CAS 原子替换。该文件只有收件人写，与消息分片（发送者写）写者集合不重叠。
- **一致性规则**：先处理成功、再推进游标；处理失败不推进（宁可重复投递一次，也不丢消息）。读失败 ≠ 无新消息：分片损坏报 `MailboxCorrupt`，不得返回空列表。多个读方（例如 TUI 也读同一邮箱）时游标按读方命名空间分开（`lease` / `ui`），或 UI 只读快照、不推进游标——本期**待落地**。

写入与读取约束：

- **单写者**：`<recipient>/<sender>.jsonl` 只有发送方进程/任务写，故无需文件锁；同一发送方对同一接收方的写入必须串行。
- **读方扫描**：收件方读取自己目录下全部 `<sender>.jsonl`，每文件按自己的游标只读增量（尾部窗口 `MAILBOX_TAIL_READ_BYTES`）并按 `seq`/`timestamp` 合并；不跨目录扫描、不写他人文件；**读失败与"无新消息"分开报告**。
- **排空语义**：`context/attachments` waterfall 中的排空处理器读到消息后追加 `AttachmentType::TeammateMailbox` 附件；该附件要写入会话必须已 `register_attachment_serialize_service`，否则报 `SessionWriteError::SerializationFailed`。只有符合规格的普通汇报在 leader 没有运行中工作时才触发唤醒，执行中的来信留到后续处理。
- 消息箱**没有**重试退避与并发写补偿：写失败即报 `mailbox_write_failed`，由调用方决定是否重发。

### 5. SDK HTTP API 契约数据结构

团队列表：`GET /api/v{1,2}/team` 返回 `TeamSummary[]`（**裸数组**，数量字段为 f64，`memberCount` 不含 team-lead，**无 leader 字段**）：

```json
[
  { "name": "refactor-team", "memberCount": 3, "runningCount": 2, "idleCount": 1 }
]
```

模式批量变更：`PUT /api/v{1,2}/team/{teamName}/members/modes`，请求体与响应字段如下（`mode` ∈ `acceptEdits` / `bypassPermissions` / `default` / `dontAsk` / `plan` / `auto`）：

```json
{
  "changes": [
    { "memberName": "explorer-1", "mode": "plan" }
  ]
}
```

```json
{
  "success": true,
  "team_name": "refactor-team",
  "updated_count": 1.0,
  "changes": [ { "member_name": "explorer-1", "mode": "plan" } ]
}
```

单成员操作：`POST /api/v{1,2}/team/{teamName}/members/{memberName}/shutdown` 与 `DELETE /api/v{1,2}/team/{teamName}/members/{memberName}` 同构返回：

```json
{ "team_name": "refactor-team", "member_name": "explorer-1", "status": "shutdown_requested" }
```

发消息：`POST /api/v{1,2}/team/{teamName}/messages`，请求体 `{ "recipientName": "explorer-1", "message": "请审查 src/team.rs 的变更", "senderName": "user" }`（`senderName` 缺省 `"user"`），响应：

```json
{ "success": true, "recipientName": "explorer-1" }
```

> **无 REST 契约**的团队操作：`create_team`、`disband_team`（只经 `TeamCreate` / `TeamDelete` 工具）、`get_member_detail`（仅内部/TUI 查询；若要对外暴露需先补 `core-wire`）。`send_message` 同时有 REST 与 `SendMessage` 工具两个入口，二者写同一份消息箱。上述 5 个路由与 13 类事件当前 ⛔ 均无实现：无路由挂载、无发射方、无 `EventMapping`，SSE 白名单只登记了 4 个 `team.*` 事件。

