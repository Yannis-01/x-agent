# CodeAgent 持久化详细设计

本文把 CodeAgent 的 SQLite、事件、快照、备份、恢复、附件、FTS5 和审计约束落成编码前可评审的详细设计。本文服从架构决策记录、总体架构和接口契约。

## 设计基线

| 项目 | 首版约束 |
|---|---|
| 状态后端 | SQLite、WAL、单写入协调器、最多 8 个受控读连接 |
| 数据目录 | 用户数据目录分层保存数据库、WAL、附件、备份、日志和诊断包 |
| 持久事件 | 只保存领域事实，每个 Session 独立递增 `sequence` |
| 实时信号 | Token、进度和健康信号可合并或丢弃，使用连接内 `stream_sequence` |
| 快照 | 每 100 个领域事实或累计 10 MB 生成一次 |
| 备份 | 每日凌晨 3 点，保留最近 30 天快照和连续 WAL 归档 |
| 业务保留 | Session 和审计默认保留 90 天 |
| 迁移 | `sqlx migrate`，迁移失败自动恢复有效备份并进入维护状态 |
| 恢复 | 先恢复数据库，再启动可信状态插件，回放事实，检查调用账本 |

## 用户数据目录

```text
<user-data>/
├─ db/
│  ├─ codeagent.sqlite
│  ├─ codeagent.sqlite-wal
│  └─ codeagent.sqlite-shm
├─ attachments/
│  ├─ <owner>/<workspace>/<session>/<sha256>
│  └─ quarantine/
├─ backups/
│  ├─ daily/<yyyy-mm-dd>/
│  └─ wal/<start-end>/
├─ plugins/
│  ├─ packages/
│  ├─ manifests/
│  └─ quarantine/
├─ logs/
├─ diagnostics/
└─ service-status.json
```

目录和文件只允许当前用户访问。插件包进入 `quarantine` 后，完成路径、大小、签名、Manifest 和兼容性校验才能移动到正式目录。附件使用内容哈希命名，禁止用户输入直接构造物理路径。

## 数据所有权

| 数据 | 权威 Service | 写入者 | 删除方式 |
|---|---|---|---|
| Workspace、Session、Branch、Message | `SessionStore` | 应用层 | Session 删除流程 |
| Turn、QueueEntry、Invocation、Checkpoint | `TaskStateStore` | Turn 协调器 | 保留期清理或 Session 删除 |
| Domain Fact、Snapshot、Cursor | `EventStore` | 领域事实提交器和事件投影器 | 保留期清理，审计保留最小事实 |
| Attachment 和引用 | `SessionStore` / Attachment Service | 结果处理器、导入导出器 | 引用计数加垃圾回收 |
| AuditRecord | `EventStore` / Audit Service | 授权、审批、插件和运维入口 | 追加写入，按 90 天保留 |
| FTS5 索引 | `MemoryStore` | 记忆写入事务 | 与源记录同步删除 |

表中的 Service 列表示目标存储契约。目标由 `cordis-kernel` 托管可信存储插件，应用编排和恢复插件通过契约访问数据。当前生产服务端从 Cordis `PersistenceService` 取得具体 `SqliteStore` 后注入部分应用路径。应用层负责推进状态、协调恢复和安排副作用，存储层负责持久化。

## SQLite 初始化

服务启动时按顺序执行以下初始化。

```text
打开数据库 → PRAGMA foreign_keys=ON
→ PRAGMA journal_mode=WAL
→ 设置 busy_timeout 和 synchronous
→ 检查 schema_migrations
→ 执行已验证迁移
→ 校验关键索引、FTS5 和触发器
→ 创建单写入协调器和最多 8 个读连接
```

首版建议使用 `synchronous=NORMAL`。涉及备份边界、迁移提交和关键领域事实时，写入协调器必须等待事务提交结果。数据库损坏、磁盘空间不足或关键索引缺失时，服务端进入维护状态并停止新 Turn。

运行中由活动主库确认 SQLite 损坏、磁盘满或预期 Schema 缺失后，服务在本实例保留首次故障，禁止新的写入及 Turn 接纳、派发和续跑。模型和工具已发起的外部副作用继续按原调用账本与重启对账规则处理。HTTP 和已有 WebSocket 使用同一门禁。本机监听继续提供已认证的诊断与可信停机。备份、WAL 和后台快照停止从故障主库生成新产物。修复主库后由操作者重新启动，启动时重新校验迁移对象和完整性。备份副本校验失败、普通业务冲突和临时写锁不会触发该状态。

启动时写锁达到 5 秒等待上限，记录存储不可用。释放写锁后可重新启动。迁移历史不兼容，或迁移因数据库损坏、Schema 或约束错误无法提交时，服务尝试从可验证备份建立只读维护副本。

运行中创建 Session 或分支、归档或恢复 Session、接纳、取消或恢复 Turn 时，持久写事务在读取幂等记录和校验状态前获取 SQLite 写锁。等待超限返回 `409 conflict`，Problem 的 `retryable` 为 `true`。HTTP 与 WebSocket 的 Turn 接纳和取消命令共享该错误语义。客户端可在锁释放后重试原请求，成功写入及其幂等凭据仍在同一事务提交。

HTTP 审批决定和过期审批续期在写事务内检查绑定及版本前先获取 SQLite 写锁。写锁未取得，或事务遇到争用且服务确认回滚成功时，返回 `409 conflict` 并标记 `retryable: true`。释放锁后可使用原审批标识、版本、请求标识和幂等键重试。已确认的同命令回执可以直接返回，业务状态及审计依旧只提交一次。提交结果不明、提交后恢复连接设置失败、调度器取走续期命令后响应丢失时，返回 `503 unavailable` 并标记 `retryable: false`。审批绑定或资源版本冲突继续返回不可重试的 `409`。

## 表结构

### 主体和工作区

```sql
CREATE TABLE workspaces (
    workspace_id TEXT PRIMARY KEY,
    owner_id TEXT NOT NULL,
    root_path TEXT NOT NULL,
    policy_snapshot_id TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE (owner_id, root_path)
);

CREATE TABLE sessions (
    session_id TEXT PRIMARY KEY,
    workspace_id TEXT NOT NULL REFERENCES workspaces(workspace_id),
    state TEXT NOT NULL,
    state_version INTEGER NOT NULL,
    config_snapshot_id TEXT NOT NULL,
    retention_until TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    archived_at TEXT
);

CREATE INDEX idx_sessions_owner_state
    ON sessions(workspace_id, state, updated_at);

CREATE TABLE session_branches (
    branch_id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES sessions(session_id),
    parent_branch_id TEXT REFERENCES session_branches(branch_id),
    fork_event_id TEXT NOT NULL,
    config_snapshot_id TEXT NOT NULL,
    plugin_versions_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    UNIQUE(session_id, branch_id)
);
```

### Turn、队列和调用账本

文本 Provider 通过输入预算检查后，在同一事务中提交预算快照、调用意图和 `ProviderCallStarted`。首次派发固定 Provider 实现及配置。内建回环 Provider 绑定回环地址与模型标识的摘要，签名 Worker Provider 绑定插件 ID、版本和完整包摘要。后续派发按此校验，回环 Provider 的凭据轮换不改变固定配置。结果与 `ProviderCallFinished` 一同提交。服务重启时关闭中断的文本调用记录，Turn 仍按自身的持久状态恢复。账本只保留请求摘要与结果类别，记录标记为无业务副作用。带副作用的能力仍需接入独立的派发与对账流程。

显式重试读取当前 Turn 版本的恢复回执和持久预算，包括已消费步骤、Token、费用和原 Turn 时限。模型回执与核定用量同事务提交。未知用量的调用保留未结算状态，阻止重试重新分配可能已消费的预算。重试只通过受信任的只读文本 Provider 执行。历史仅含步骤的快照继续按旧格式读取，审批续跑使用签名检查点中的预算。

```sql
CREATE TABLE turns (
    turn_id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES sessions(session_id),
    branch_id TEXT NOT NULL REFERENCES session_branches(branch_id),
    state TEXT NOT NULL,
    state_version INTEGER NOT NULL,
    input_message_id TEXT NOT NULL,
    config_snapshot_id TEXT NOT NULL,
    plugin_versions_json TEXT NOT NULL,
    secret_reference_versions_json TEXT NOT NULL,
    budget_snapshot_json TEXT NOT NULL,
    active_invocation_id TEXT,
    checkpoint_id TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    completed_at TEXT
);

CREATE INDEX idx_turns_session_state
    ON turns(session_id, state, updated_at);

CREATE TABLE queue_entries (
    queue_entry_id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES sessions(session_id),
    request_id TEXT NOT NULL,
    idempotency_key TEXT NOT NULL,
    queue_sequence INTEGER NOT NULL,
    input_reference TEXT NOT NULL,
    state TEXT NOT NULL,
    admitted_at TEXT NOT NULL,
    consumed_at TEXT,
    UNIQUE(session_id, queue_sequence),
    UNIQUE(session_id, idempotency_key)
);

CREATE TABLE invocations (
    invocation_id TEXT PRIMARY KEY,
    turn_id TEXT NOT NULL REFERENCES turns(turn_id),
    kind TEXT NOT NULL,
    plugin_id TEXT NOT NULL,
    plugin_version TEXT NOT NULL,
    idempotency_key TEXT,
    request_digest TEXT NOT NULL,
    phase TEXT NOT NULL,
    side_effect_state TEXT NOT NULL,
    retry_count INTEGER NOT NULL DEFAULT 0,
    started_at TEXT,
    completed_at TEXT,
    result_reference TEXT,
    error_category TEXT,
    UNIQUE(turn_id, idempotency_key)
);
```

`queue_sequence` 在 Session 写事务内分配。应用层先检查活动 Turn 和队列数量，再插入 QueueEntry。队列达到 8 个时返回 `queue_full`，不写入 QueueEntry。

### 消息、领域事件和游标

```sql
CREATE TABLE messages (
    message_id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES sessions(session_id),
    branch_id TEXT NOT NULL REFERENCES session_branches(branch_id),
    turn_id TEXT REFERENCES turns(turn_id),
    role TEXT NOT NULL,
    content_json TEXT,
    content_reference TEXT,
    content_digest TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE events (
    event_id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES sessions(session_id),
    turn_id TEXT REFERENCES turns(turn_id),
    sequence INTEGER NOT NULL,
    event_type TEXT NOT NULL,
    event_version INTEGER NOT NULL,
    payload_json TEXT,
    payload_digest TEXT NOT NULL,
    payload_reference TEXT,
    occurred_at TEXT NOT NULL,
    UNIQUE(session_id, sequence)
);

CREATE INDEX idx_events_session_type
    ON events(session_id, event_type, sequence);

CREATE TABLE event_cursors (
    cursor_id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES sessions(session_id),
    durable_sequence INTEGER NOT NULL,
    snapshot_id TEXT,
    issued_at TEXT NOT NULL,
    expires_at TEXT,
    UNIQUE(session_id, cursor_id)
);

CREATE INDEX idx_event_cursors_session_sequence
    ON event_cursors(session_id, durable_sequence);

CREATE TABLE snapshots (
    snapshot_id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES sessions(session_id),
    last_sequence INTEGER NOT NULL,
    snapshot_json TEXT NOT NULL,
    snapshot_digest TEXT NOT NULL,
    schema_version TEXT NOT NULL,
    created_at TEXT NOT NULL,
    UNIQUE(session_id, last_sequence)
);

CREATE TABLE checkpoints (
    checkpoint_id TEXT PRIMARY KEY,
    turn_id TEXT NOT NULL REFERENCES turns(turn_id),
    step INTEGER NOT NULL,
    checkpoint_json TEXT NOT NULL,
    plugin_versions_json TEXT NOT NULL,
    created_at TEXT NOT NULL
);
```

持久事件只分配 `sequence`。实时 Token、进度和健康信号不写入 `events`，使用连接内 `stream_sequence`。事件回放只读取领域事实，不能执行模型、工具或外部副作用。

### 附件和引用计数

```sql
CREATE TABLE attachments (
    attachment_id TEXT PRIMARY KEY,
    owner_id TEXT NOT NULL,
    storage_reference TEXT NOT NULL,
    content_digest TEXT NOT NULL UNIQUE,
    size_bytes INTEGER NOT NULL,
    media_type TEXT NOT NULL,
    ref_count INTEGER NOT NULL DEFAULT 0,
    state TEXT NOT NULL,
    created_at TEXT NOT NULL,
    delete_after TEXT
);

CREATE TABLE attachment_references (
    attachment_id TEXT NOT NULL REFERENCES attachments(attachment_id),
    session_id TEXT NOT NULL REFERENCES sessions(session_id),
    turn_id TEXT REFERENCES turns(turn_id),
    invocation_id TEXT REFERENCES invocations(invocation_id),
    reference_kind TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY(attachment_id, session_id, reference_kind)
);

CREATE TABLE attachment_gc_jobs (
    job_id TEXT PRIMARY KEY,
    attachment_id TEXT NOT NULL REFERENCES attachments(attachment_id),
    eligible_at TEXT NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    state TEXT NOT NULL,
    last_error TEXT
);
```

附件引用创建和 `ref_count` 增加必须在同一事务。附件所有者须与 Session 所属工作区的主体一致。引用的 Turn 和 Invocation 必须属于该 Session，同时指定时还必须对应同一个 Turn。解除引用前校验宽限期时间，零引用时在同一事务写入 GC Job。宽限期结束后由后台任务重新核对实际引用数，再执行临时改名、删除和审计记录。垃圾回收失败只更新 Job 状态，不阻塞 Turn。

新附件路径为 `attachments/<小写 SHA-256>`，路径与摘要必须完全一致。遇到历史非规范路径时暂停回收，保留记录和已有引用供核验。Windows、Linux 和 macOS 在绑定私有目录后校验文件类型、链接数和摘要，将文件原子改名为同目录的 `.gc-<SHA-256>` 再删除。改名不覆盖已存在的目标；原路径与临时路径同时存在时保留两者。中断后重新核验临时文件，若两条路径均不存在则幂等完成。

认领核对实际引用、引用计数、宽限期和 `attachments/<sha256>` 引用，只返回 SHA-256 文件名组件。认领前恢复引用会撤销待处理任务，认领后附件状态和尝试次数保护回收边界。主库启动在实例锁内核对并重新排队中断的认领，继续保留附件的 `Deleting` 状态。正常服务启动后立即检查，再每 60 秒运行一批，每批最多 32 个任务。文件操作在 SQLite 写事务之外进行，完成和重试在事务内写入审计。文件无法安全校验时将在 5 分钟后重试。维护状态不执行回收。

### 认证、插件、配置和通知表

```sql
CREATE TABLE devices (
    device_id TEXT PRIMARY KEY,
    owner_id TEXT NOT NULL,
    keychain_reference TEXT NOT NULL,
    registered_at TEXT NOT NULL,
    revoked_at TEXT
);

CREATE TABLE access_tokens (
    token_id TEXT PRIMARY KEY,
    token_hash TEXT NOT NULL UNIQUE,
    device_id TEXT NOT NULL REFERENCES devices(device_id),
    instance_epoch TEXT NOT NULL,
    scopes_json TEXT NOT NULL,
    issued_at TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    revoked_at TEXT
);

CREATE TABLE config_snapshots (
    snapshot_id TEXT PRIMARY KEY,
    source_digest TEXT NOT NULL,
    schema_version TEXT NOT NULL,
    effective_config_json TEXT NOT NULL,
    created_by TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE plugin_versions (
    plugin_id TEXT NOT NULL,
    plugin_version TEXT NOT NULL,
    host_api_range TEXT NOT NULL,
    runtime_kind TEXT NOT NULL,
    manifest_digest TEXT NOT NULL,
    signature_digest TEXT NOT NULL,
    state_schema_version TEXT NOT NULL,
    risk_level TEXT NOT NULL,
    replace_policy TEXT NOT NULL,
    certification_state TEXT NOT NULL,
    certification_expires_at TEXT,
    created_at TEXT NOT NULL,
    PRIMARY KEY(plugin_id, plugin_version)
);

CREATE TABLE plugin_packages (
    package_id TEXT PRIMARY KEY,
    plugin_id TEXT NOT NULL,
    plugin_version TEXT NOT NULL,
    storage_reference TEXT NOT NULL,
    package_digest TEXT NOT NULL UNIQUE,
    FOREIGN KEY(plugin_id, plugin_version)
        REFERENCES plugin_versions(plugin_id, plugin_version)
);

CREATE TABLE plugin_revocations (
    plugin_id TEXT NOT NULL,
    plugin_version TEXT NOT NULL,
    reason TEXT NOT NULL,
    revoked_by TEXT NOT NULL,
    revoked_at TEXT NOT NULL,
    PRIMARY KEY(plugin_id, plugin_version),
    FOREIGN KEY(plugin_id, plugin_version)
        REFERENCES plugin_versions(plugin_id, plugin_version)
);

CREATE TABLE approval_requests (
    approval_id TEXT PRIMARY KEY,
    subject_id TEXT NOT NULL,
    session_id TEXT NOT NULL REFERENCES sessions(session_id),
    turn_id TEXT NOT NULL REFERENCES turns(turn_id),
    plugin_id TEXT NOT NULL,
    parameter_digest TEXT NOT NULL,
    risk_level TEXT NOT NULL,
    policy_version TEXT NOT NULL,
    state TEXT NOT NULL,
    decision TEXT,
    responded_by TEXT,
    responded_at TEXT,
    expires_at TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE notifications (
    notification_id TEXT PRIMARY KEY,
    event_id TEXT NOT NULL,
    subject_id TEXT NOT NULL,
    category TEXT NOT NULL,
    state TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE notification_acknowledgements (
    notification_id TEXT NOT NULL REFERENCES notifications(notification_id),
    subject_id TEXT NOT NULL,
    device_id TEXT,
    acknowledged_at TEXT NOT NULL,
    PRIMARY KEY(notification_id, subject_id)
);

CREATE TABLE schema_migrations (
    version TEXT PRIMARY KEY,
    description TEXT NOT NULL,
    checksum TEXT NOT NULL,
    applied_at TEXT NOT NULL
);
```

插件撤销、配置回滚、审批决定和通知确认必须与对应领域事实和审计记录遵守事务矩阵。令牌撤销不能删除审计记录。

离线插件撤销先在插件库无覆盖发布按版本索引的永久证明，记录完整包、Manifest、签名摘要及原撤销原因。不打开或迁移主库。在健康主库启动时以同一事务投影插件登记、撤销、审计和安全通知。若主库回退到缺少投影的备份，启动自动补录，插件装载仍受独立证明阻断。当前主库已知撤销而插件库缺失证明时，启动失败并保留原证据。只读维护副本不执行投影或装载插件。

迁移 `021` 为通知固定来源和资源版本，全局通知引用审计 ID，会话通知引用所属事件 ID。审批请求、Turn 失败与待对账在原事实事务中创建通知。会话删除、插件发布或失败、设备撤销和备份失败在相应审计事务中创建通知。普通完成和实时进度沿用事件流。收件箱只读取当前主体可见且仍待确认的通知，按通知标识稳定分页，并使用固定文案，无需读取原事件正文。

确认事务核对通知 ID、事件 ID、主体、设备状态及资源版本。首次确认写入回执、真实设备审计及可归属的会话确认事实。重复确认同一事件返回原时间，首次写入使用的幂等键不能用于其他事件。审批完成、等待版本推进、备份恢复或后续插件版本发布使关联旧通知退出收件箱，90 天后仍未确认的通知也停止展示。确认只改变通知状态，不触发审批决定、数据删除或插件切换。

## 事务原子性矩阵

| 操作 | 必须同一事务 | 允许异步 | 失败处理 |
|---|---|---|---|
| 接纳 Turn | QueueEntry、Turn、`TurnAccepted` 事实 | 实时广播 | 全部回滚，返回 `conflict` 或 `queue_full` |
| 状态迁移 | Turn、state_version、领域事实 | 实时投影 | 乐观锁失败返回 `conflict` |
| 工具调用准备 | Invocation 意图、预算扣减、`InvocationStarted` | 外部调用 | 提交失败禁止执行外部副作用 |
| 工具结果 | Invocation 结果、Turn 状态、领域事实 | 实时广播、附件 GC | 事务失败保留调用意图，恢复时对账 |
| 游标更新 | Cursor 记录 | 客户端缓存 | 不影响 Turn 提交 |
| 附件引用 | Reference、ref_count | GC Job | 事务失败不创建物理引用 |
| 审批决定 | Approval、Turn 状态、领域事实、AuditRecord | 通知确认 | 版本冲突返回 `conflict` |

## 事件序列和回放

事件写入使用以下步骤。

```text
读取 Session 当前 sequence
→ 在写事务内加一
→ 插入 events(session_id, sequence)
→ 更新领域状态和 Turn state_version
→ 提交事务
→ 发布实时投影
```

写事务失败时不能发布实时持久事件。实时投影发布失败不回滚已提交事实，客户端通过快照和 cursor 恢复。发现 sequence 缺失、重复、未知 event_version 或 payload_digest 不匹配时，Session 进入 `RecoveryError`，停止该 Session 的新 Turn，等待迁移或人工处理。

`RecoveryError` 是 Session 状态，区别于 Turn 的 `Failed`、`Suspended` 和 `Reconcile`。修复完成后由应用层提交恢复事实，将 Session 转回 `Recovering`，重新回放并通过校验后才能回到 `Active`。

迁移 `027` 为每个 Session 保留已提交事件高水。事件追加与高水更新在同一事务内，因此逻辑历史的尾部丢失也能被发现。旧库升级以现存事件的最大序号初始化高水。HTTP 分页、SSE 和 WebSocket 共享回放检查，验证通过后才交付该页。正常主库内的错误证据须在写事务中复验，确认后记录错误类别、序号、恢复修订和审计。启动扫描遇到可确定归属的事件错误时隔离对应 Session。独立的快照不一致、队列损坏、外键错误和 SQLite 结构错误仍进入全局维护。

隔离期间保持原始事件、活动 Turn 和队列记录，禁止新接纳及队列推进。应用层向消费端返回恢复元数据，省略隔离会话的快照内容和分支投影。只读维护镜像只执行检查，保留镜像字节，升级前的镜像依然可以从已有快照和事件续读。

备份继续要求回放完整性。正常停机若最终 WAL 检测到仅含已隔离 Session 的已知事件损坏，保留此前通过校验的恢复点并记录归档暂缓。全库错误和 I/O 故障按原有停机故障流程报告。

可信本机运维在完成迁移或数据修复后停止服务，执行 `codeagent-server confirm-session-recovery --data-dir <path> --session-id <id> --expected-revision <revision>`。命令持有服务实例独占锁并打开现存主库，持久进入 `Recovering` 后重新检查该 Session 的事件、快照和队列。成功时原子记录 `SessionRecoveryCompleted`、审计及恢复结果，恢复原生命周期。已归档 Session 保持归档。校验失败返回 `RecoveryError`，中断后可以使用该次请求的原修订重试。已完成的同修订请求只返回原结果。

## 快照策略

快照内容包括 Session 元数据、Branch、消息引用、最近领域事实位置、活动 Turn 摘要、配置快照 ID、插件版本集合和生成 Schema 版本。

生成触发条件满足任意一个即可。

- 自上次快照新增 100 个领域事实。
- 自上次快照累计新增 10 MB 领域事实 payload。
- 进入维护、备份或服务端正常停止流程。

快照在独立 SQLite 事务中读取一致性视图，写入 `snapshots` 时记录最后 sequence。实时 Token 不参与快照阈值。快照校验失败时优先使用更早的完整快照，再从领域事实重建。

迁移 `026_snapshot_pending_sessions` 补记已有未覆盖的事件头，并在每次持久事件插入时于同一事务合并该 Session 的待检查序号。确认提交并释放写入锁后唤醒主库快照任务。快照与待检查记录清理使用新的短写事务，同一序号最多发布一份快照。阈值检查或写入失败保留待办供重试，已提交的领域事实依然有效。启动时处理留存任务，停机时等待后台任务退场，再生成最终快照和封存 WAL。只读维护副本不处理待办。

快照专项通过真实 HTTP 分别验证分支事实达到阈值、以及模型请求仍活动时 `ProviderCallStarted` 已被快照覆盖。SQLite 专项覆盖提交回滚不唤醒、失败后保留待办、幂等去重、旧库待办补记和重启续查。

## WAL、快照和 RPO

每日备份在用户本地时间凌晨 3 点运行。服务端未运行时，下一次启动只补做一次缺失日期的备份。备份任务必须记录快照起止 sequence、WAL 起止位置、Schema 版本、文件大小、SHA-256 和完成时间。

恢复点是最后一份校验通过的快照加连续 WAL 归档。服务端状态面板显示最后成功备份时间、可恢复 sequence 和可能丢失的时间范围。备份保留 30 天，Session 和审计业务数据保留 90 天，超过 30 天的数据需要用户保留额外备份。

当前日备份通过 SQLite 在线备份接口把已提交的 WAL 页面合并到独立镜像。启动恢复和跨日校验以镜像及其清单为准。旧版日备份中的 `wal.archive` 和 `wal-manifest.json` 缺少可验证的基线及连续位置，读取旧备份时跳过两份附件。

存储层已提供一代 WAL 的独立回放。可信归档方须提供原始全量镜像摘要、切换到 WAL 模式后的基线摘要、连续的已提交帧范围、每段摘要及预期独立末态镜像摘要。首段包含 WAL 头，每段在 SQLite 提交帧结束。存储层在私有副本中验证帧盐值、SQLite 滚动校验和及文件摘要，使用 SQLite 折叠已提交增量，再通过恢复扫描和末态摘要校验发布独立镜像。

正常服务每 5 秒检查主库 WAL，停机时在最终会话快照提交后再采集一次。每次采集在单写入协调器内暂存连续的新提交帧，释放写锁后用私有副本回放并验证末态，再原子发布归档清单。服务归档位于 `backups/continuous-wal-v1/generation-<标识>/`，包含独立基线、归档记录及按 SHA-256 命名的片段。日备份和手动备份仍单独保存。

归档协调器核对 SQLite 数据版本。截断前发现另一连接在基线复制后提交时，保留当前 WAL 并推迟开启新代。若在截断完成后发现无法验证的边界变化，保留上一份已发布归档，从当前一致视图重建独立基线并记录覆盖缺口。新代的 `coverage-gap.json` 区分大小或片段上限 `wal_capture_limit_exceeded` 和代边界变化 `wal_source_generation_changed`。

一代归档达到 32 MiB 或 127 个片段后尝试轮换。轮换在写锁内封存旧代末尾提交，核对新基线与旧代已验证末态的 SHA-256，并按顺序落盘基线、检查点、开启新代。旧代和新代都可独立校验。轮换失败时保留已公布归档，必要时合并最后片段以维持 128 段上限。WAL 物理字节上限为 256 MiB。若两次采集之间超过上限，先验证并发布当前状态的独立全量基线，再截断 WAL 和开启新代。系统保留上一份可用归档，并记录两代之间的归档缺口。回放基线和末态镜像上限为 1 GiB。

停机时，备份完整性校验确认失败仅来自已被隔离的 Session 事件异常，可延后封存 WAL 并正常退出。上一份已验证归档仍保留。独立快照错误、结构错误和文件写入失败继续返回停机错误。

启动恢复在主库无法打开或私有副本的结构完整性检查发现坏页、索引损坏时，按时间选择服务归档、日备份或手动备份。业务快照和队列不一致时保留原库供诊断。管理员提供的单代归档仍使用 `backups/trusted-wal-v1/<全量镜像 SHA-256>/archive.json`，其清单上限为 64 KiB，分段文件按顺序命名为 `segment-0001.wal`、`segment-0002.wal`。增量回放有 15 秒协作取消预算。维护副本保持只读，恢复游标使用已校验的末态，全量备份完成时间沿用回放基线。恢复期间原主库及其 WAL 保留供诊断。

同一代的增量恢复点排在自身基线之前，即使复制后的基线清单时间较新。若已公布的 WAL 片段缺失或校验失败，按剩余候选顺序继续验证，独立基线仍可参与恢复。

维护告警和确认审计存放在用户数据目录根部的 `maintenance-notices.json`。服务持有实例锁，将告警代次、确认时间、主体及请求和幂等键摘要原子写入同一文件。该路径与主库、备份和维护副本分离。同一次维护重启复用原事件标识及确认回执，成功恢复到可写服务时归档已确认的事件。自确认日期起满 90 天的历史回执在启动时清理；当前维护事件保留至恢复。侧车损坏会使通知确认不可用，恢复报告仍可读取。

手动全量备份与每日任务使用同一一致镜像生成、验证及发布流程。手动备份保存在数据目录下的 `backups/manual-<幂等键摘要>`，与日备份一起参加启动恢复的完整性校验。手动镜像由操作者保留，日备份的日历清理只处理自动生成的日期目录。

已确认删除的 Session 由 `db/session-deletion-fences.sqlite` 保护。服务在删除事务完成业务校验和清理语句后、主库提交前，把 Session ID 的 SHA-256 写入独立 SQLite 库。提交中断可能保留护栏和主库原行，此时可重试确认。主库删除成功后，该 ID 不再分配给其他 Session。

本机自动恢复在发布或复用只读维护副本前检查护栏，跳过包含已确认删除 Session 的全量镜像、WAL 基线或增量末态，再按时间选择最近的安全候选。如果没有安全候选，启动报告存储不可用。护栏损坏时停止启动，保留源文件和历史备份。历史原件仍按独立策略保留。由于手动备份可长期留存，最小摘要当前不自动过期。审计仍保留 90 天。

升级后首次成功打开健康主库时，按 Session ID 分页读取仍存在的删除回执。回执过期只影响请求重放资格，仍可用于补录。若同 ID 已被现存会话使用，则跳过该回执。补录中途失败后须以原主库重试，已知未补齐时暂停自动恢复。旧库在首次升级前已损坏且从未开始补录时，保留原有只读备份恢复流程，无法从已经丢失的回执追溯历史删除。人工在服务外读取、复制或恢复历史备份仍由操作者管理。

完成过健康启动的实例在主库文件缺失时使用同一验证恢复流程。找到兼容镜像时仅启动只读维护，缺少兼容镜像时报告存储不可用。初始化空库要求护栏尚无已观察过主库的记录。首次升级前就丢失主库且没有护栏的旧部署缺少这项识别依据。主库探测和打开在私有数据目录及服务实例锁保护下执行，已发现的主库随后以无创建标志打开。

护栏同步适用于备份时间和可恢复游标。刚确认删除时，包含该 Session 的缓存清单不再作为恢复证据，面板可能暂时显示未知。定时备份重新检查留存的全量镜像，连续采集发布兼容的增量末态后更新相应游标。

日备份和连续 WAL 达到正常保留期、准备清理时，先核对活动全量镜像及可保留的历史独立镜像。有历史候选时优先保留与活动镜像 Session 集合有差异、通过完整验证的最新候选。可能因此多保留一份过期独立镜像。每次清理前在同一护栏读许可内复核两份镜像。如果后续删除命中所有保留镜像，服务须等待兼容的新镜像或按现有运维流程诊断。

连续 WAL 在正常开始或轮换归档代后检查保留期。活动代未轮换时每 24 小时检查一次。遇到暂时性清理失败时，同一活动代至少间隔 60 秒重试。发生归档边界缺口时先保留上一份已发布的归档，等到下一次正常检查再应用保留策略。

保留护栏批准清理后，归档代先原子移入同根的 `retired-<标识>/generation`，由 `retention-intent` 标识已获许可的清理任务。恢复候选只枚举仍在发布目录中的归档代。物理删除中断时，下次保留检查接续清理已知普通文件，未标记的归档和未知对象继续保留。

跨机迁移本机数据时，护栏库的已提交副本须与待恢复的备份目录一同保管。单个日备份、手动备份或 WAL 归档只包含主库数据，独立搬移这些文件无法保留源实例的删除护栏。

本机读凭据可以通过 `GET /api/v1/status` 查询 `last_successful_full_backup_unix_seconds`。该值来自本进程已校验并可用于恢复的全量镜像，在首次检查完成前或没有可用备份时为 `null`。状态请求复用校验结果，不重新读取和校验整个备份文件。

可写服务从已启用的备份调度器读取 `backup_retention_days`。该值代表自动全量备份和连续 WAL 的正常保留期。恢复护栏可保留额外镜像，手动备份由操作者保留。维护状态暂停自动清理并省略该字段。

`last_backup_recovery` 记录最近一次实际启用已校验备份的耗时。从判断主库故障可走备份恢复后开始候选选择计时，到只读 HTTP 路由装配完毕、开始处理请求前为止。`duration_millis` 使用单调时钟，`completed_at_unix_seconds` 以 UTC 标记完成时刻，`reached` 为 `read_only_maintenance`。该时段覆盖候选校验、必要的 WAL 回放和维护服务装配。完整服务可写所需时间另计。服务在实例锁内原子发布私有 `backup-recovery-timing.json`，健康重启读取历史值。文件缺失、校验不通过或无法落盘时省略该字段。

`GET /api/v1/sessions/{session_id}/backup` 按现有 Session 归属校验读权限，返回最近全量镜像的完成时间。`recoverable_cursor` 取已验证全量和连续归档中该 Session 的最新位置。已验证备份均未包含该 Session 时，恢复游标为 `null`。`current_cursor` 表示当前主库已提交的事件位置。启动恢复维护、运行主库故障锁存或该 Session 隔离时，当前游标与未覆盖区间均为 `null`。隔离状态、主库事件尾部和未覆盖区间使用同一 SQLite 读快照判断。仍能确认会话归属时继续返回该会话已验证的备份位置。

已验证的独立 WAL 基线发布后即可用于可恢复游标，即使服务一直空闲且尚未生成增量片段。若两个游标间的事件均存在且带有可核实的 UTC 时间戳，`possible_event_loss_window` 返回未备份事件的最早和最晚 Unix 毫秒。服务在同一 SQLite 读快照中取得事件尾部和时间，不使用备份完成时间或当前时钟推测区间。事件不连续、时间格式无法核实、恢复位置未知或主库不可读时，返回 `null`。SDK 保留未知值。Web 在游标一致时显示“已覆盖当前事件”，有时间证据时显示范围。收到新持久事件后，面板先撤下之前的覆盖结论，再合并刷新请求。该范围仅描述会话事件。

## 启动恢复流程

目标启动边界如下。只读维护和现有恢复规则仍按本节约束执行。

```text
读取 service-status.json
→ 锁定服务端实例并创建 cordis-kernel
→ 挂载可信存储插件，校验 SQLite Schema 与存储 Service 就绪
→ 加载最近完整 Snapshot
→ 回放增量 Domain Fact
→ 检查未完成 Invocation
→ 应用编排恢复 Turn 租约和 Session 队列
→ 通过管理与宿主插件装配可用插件版本
→ 按持久化绑定复核可继续执行的 Turn
→ 服务端发布就绪状态并由 Edge 插件托管已装配路由
```

持久化记录保存恢复所需的软件版本和配置。重启后由应用编排重新取得符合原绑定的实现。原绑定不可用时按既定暂停、对账或显式迁移流程处理。Fiber 代次随进程重建。

Invocation 恢复规则如下。

| Invocation 类型 | 账本状态 | 恢复动作 |
|---|---|---|
| 无副作用读取 | Started，结果未知 | 按策略有限重试 |
| 可查询外部状态 | Started，结果未知 | 先查询幂等键或外部状态 |
| 不可查询副作用 | Started，结果未知 | 标记 `OutcomeUnknown`，进入 `Reconcile` |
| 结果已提交 | Completed | 不重复执行 |
| 取消已提交 | Cancelled | 释放租约，不恢复执行 |

启动恢复时，已开始且账本仅记录了副作用意图的调用，会与 Turn 的 `Reconcile` 迁移在同一事务内标记为 `OutcomeUnknown`，并追加 `InvocationOutcomeUnknown` 领域事实。重复启动沿用已提交事实，保留原执行槽及后续队列。备份校验只生成恢复规划，写入由实际启动恢复执行。

SQLite 副作用派发入口在同一事务中校验运行中的 Turn 版本、登记调用占位和预算快照，并追加 `InvocationStarted`。副作用账本事务以 SQLite `synchronous=FULL` 提交后才允许派发，其他写入继续沿用原同步配置。精确重试只返回已存在的回执。已确认的结果引用与占位释放同时写入，提交失败时保留原账本状态。

应用层副作用协调器以 `Provider`、`Tool`、`Executor` 区分受信任驱动。首次派发需要匹配当前策略和已消费的审批。驱动独立查询归属该调用标识与请求摘要的证据，确认后的回执才可进入账本。启动对账选择同种类、同插件标识和同版本的驱动，并在提交时再次校验这些字段。现有生产写入覆盖内建产物工具，以及签名 Worker 确认后由宿主发布的产物。其他带副作用的能力可复用该契约。

派发只更新完整文本预算记录中的步骤及工具调用计数，从而保留原有用量、上限和时限。驱动能证明本次调用在发布前终止时，账本以 `InvocationNotPublished` 关闭原意图并释放调用占位。同一授权已消费，重复请求沿用原账本。发布结果不明确时保留原意图供对账。

首个接入能力是内建 `codeagent.tool.artifact`。部署方可在 YAML Profile 中显式启用 `runtime.artifact_tool_enabled`，同时配置回环模型和签名检查点密钥。模型函数 `save_artifact` 只接收 `{"text":"…"}`，UTF-8 正文最多 16 KiB。能力使用 `artifact:write` 权限及高风险审批。同一事务核对已消费审批和当前 Turn 版本，再提交调用意图。只有首次提交调用意图才可能发布文件。

产物保存到服务端数据目录的 `artifacts/`，以审批标识摘要命名。宿主以同目录临时文件刷盘，复核取消和时限再发布，并拒绝覆盖已存在文件。账本保存产物标识和内容摘要，正文写入受控文件。发生取消或超时后，内核先通知写入任务，再等它退场并读取持久结果。只有发布前中止且确认没有暂存正文残留时，才记录 `InvocationNotPublished`。暂存清理失败或发布结果未确认时，Turn 进入 `Reconcile` 并保留 Session 执行槽。下次启动只查询同一产物的摘要。证据匹配则提交 `InvocationReconciled`，结束原 Turn 并释放后继执行槽。证据缺失或对账提交失败时保留对账状态，其他 Session 仍可启动。

启用产物能力时，数据目录和产物目录都必须归服务用户所有并限制访问。Windows 使用私有 DACL 和父目录句柄，Linux 与 macOS 使用私有目录及相对文件句柄。读取证据时拒绝符号链接、重解析点和多链接文件。既有目录的访问权限由部署方维护。

关闭内建产物工具后，健康启动仍可通过现有受控目录核对旧调用的发布证据。对账不创建目录或重写文件。证据匹配时关闭既有意图，证据缺失或不匹配时保留待对账状态。关闭期间禁止新的内建产物派发。

Windows 发布使用同目录的写穿改名，拒绝覆盖已有文件，并在改名前后通过同一文件句柄请求刷新。改名后证据或刷新仍不确定时保留 `OutcomeUnknown`，等待按原调用标识对账。掉电时的耐久性取决于文件系统与存储设备兑现刷新请求。

## 迁移和回滚

迁移目录使用固定命名。

```text
migrations/
├─ 001_workspaces_devices.sql
├─ 002_sessions_branches_config.sql
├─ 003_turns_queue_invocations.sql
├─ 004_events_snapshots_checkpoints.sql
├─ 005_plugins_tokens.sql
├─ 006_attachments_audit_notifications.sql
├─ 007_memory_fts.sql
├─ 008_turn_command_receipts.sql
├─ 009_session_create_receipts.sql
├─ 010_http_approval_bindings.sql
├─ 011_checkpoint_approval_links.sql
├─ 012_text_provider_bindings.sql
├─ 013_legacy_lookup_indexes.sql
├─ 014_approval_renewal_receipts.sql
├─ 015_session_delete_receipts.sql
├─ 016_session_artifact_gc.sql
├─ 017_audit_retention_index.sql
├─ 018_external_invocation_targets.sql
├─ 019_plugin_admin_intents.sql
├─ 020_plugin_private_state.sql
├─ 021_notification_inbox.sql
├─ 022_service_profile_revisions.sql
├─ 023_worker_business_state.sql
├─ 024_plugin_retained_state_receipts.sql
├─ 025_model_credential_versions.sql
├─ 026_snapshot_pending_sessions.sql
├─ 027_session_recovery.sql
├─ 028_plugin_install_audit.sql
└─ 029_operator_maintenance.sql
```

迁移前必须生成快照和 WAL 归档，校验脚本摘要并写入维护审计。迁移在事务中执行，迁移失败时停止后续迁移，恢复最近有效备份，保留失败数据库副本，服务端进入维护状态。不可逆迁移没有补偿脚本时禁止发布。

生产启动持有数据目录实例锁，在私有副本上读取历史并校验已应用的 SHA-384 摘要。已有数据库需要升级时，先发布 `migration-<摘要>` 备份包，包含完整一致的恢复镜像、升级前主库、存在的原始 WAL 或回滚日志及其摘要。复用或恢复时从原始状态重建已提交视图，并核对恢复镜像的 SHA-256。内嵌 SQLx Migrator 在同一个 SQLite 写事务中执行脚本、记录版本并写入成功审计。维护使用独立只读恢复镜像。没有 SQLx 版本表的仓库旧版数据库通过幂等 DDL 采用同一迁移历史，已有业务行保留。

认证、插件登记、撤销、审批、通知和配置快照表的字段基线与核心 DDL 见 [详细设计与接口契约](detailed-design-and-contracts.md) 的 SQLite Schema 章节。两份文档使用同一迁移顺序和外键语义。

代码回滚和数据回滚分离。二进制回滚必须能读取当前 Schema，插件回滚必须保留旧插件包、Manifest、签名摘要和状态迁移路径。

## FTS5 和记忆检索

```sql
CREATE TABLE memory_documents (
    document_id TEXT PRIMARY KEY,
    owner_id TEXT NOT NULL,
    workspace_id TEXT NOT NULL REFERENCES workspaces(workspace_id),
    session_id TEXT REFERENCES sessions(session_id),
    source_type TEXT NOT NULL,
    content TEXT NOT NULL,
    content_digest TEXT NOT NULL,
    schema_version TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    deleted_at TEXT
);

CREATE VIRTUAL TABLE memory_documents_fts USING fts5(
    content,
    content='memory_documents',
    content_rowid='rowid',
    tokenize='unicode61'
);
```

记忆写入、权限字段更新和 FTS5 同步必须在同一应用事务中完成。查询流程固定为查询生成、FTS5 匹配、主体/工作区/Session 权限过滤、排序、去重、引用包装和上下文预算裁剪。删除源文档后必须同步删除索引行，索引同步失败进入维护队列。

## 审计和保留

```sql
CREATE TABLE audit_records (
    audit_id TEXT PRIMARY KEY,
    occurred_at TEXT NOT NULL,
    trace_id TEXT NOT NULL,
    request_id TEXT NOT NULL,
    subject_id TEXT NOT NULL,
    device_id TEXT,
    session_id TEXT,
    turn_id TEXT,
    plugin_id TEXT,
    plugin_version TEXT,
    action TEXT NOT NULL,
    resource TEXT NOT NULL,
    decision TEXT NOT NULL,
    approval_id TEXT,
    side_effect_state TEXT,
    details_digest TEXT NOT NULL,
    retention_until TEXT NOT NULL
);
```

审计记录追加写入，不允许普通插件更新或删除。日志、Trace、审计和 Session 正文使用不同的访问策略。Session 删除时删除正文、附件引用、FTS 索引和普通事件，保留最小删除审计事实到审计保留期结束。

在线插件管理在启动候选和切换活动选择前，使用一笔 SQLite 持久事务提交确认审计与命令意图。意图绑定操作、插件、包版本和摘要、预期选择版本、确认令牌摘要及请求标识。成功回执须匹配已发布的活动选择，且选择版本恰好增加一，回执与发布审计在同一笔事务中保存。已完成命令凭匹配的原输入和令牌重放不可变回执。原路由保留且可证明候选未发布时，写入明确拒绝回执并允许下一条命令。发布结果不确定时保留意图和确认审计，阻止该插件继续切换，等待结合选择记录对账。

确认、成功和拒绝审计保存实际认证主体及设备标识。启动器使用独立主体标签，设备字段为空。公开回执只包含操作及选版结果。

首次接纳在线管理前，服务把当前使用且已验签的启动包固定为 revision 0，路由和版本保持当前值。已有治理历史时必须校验现存选择，缺失文件时暂停该插件的在线切换。

活动选择使用一次跨进程 CAS 原子发布当前 revision 和最近一次显式管理命令的历史证明。证明固定命令摘要、该次发布的 revision 以及当时的活动和先前包摘要。自动回滚或停用更新当前选择时保留历史证明。服务在正常启动时持有同一跨进程锁，复验相关签名和包摘要，再写入 SQLite 对账事务。精确匹配的证明恢复原成功回执。已验证的选择仍处于确认时的 revision 且符合原命令前置条件时，记录未发布。选择记录缺失、包验证失败或目标 revision 缺少对应命令证明时保留未对账状态。对账只读选择和签名包，补写原命令的审计与回执。

需要迁移的选版证明同时固定暂存状态的 SHA-256。启动仍持有选版发布锁时，从已验签的原包和目标包加载各自的状态 Schema，在同一 SQLite 对账事务内核对两个 Schema 摘要、原状态与暂存状态的内容和摘要。状态转正、回执与完成审计同时提交。已确认未切流时丢弃暂存状态。缺少暂存、Schema 校验不通过或审计提交失败时保留未对账状态和原版本快照。

可写服务启动后及每 60 秒按到期时间清理审计，每批最多 128 条。仍供非终态 Turn 使用的审批证据继续保留。已确认的托管产物也保留核验归属所需的对应审批证据，直到删除事务提交物理清理任务，或产物记录解除关联。普通终态审批沿用原保留期。手动备份确认和发布记录同时承担产物幂等回执，继续绑定原备份 ID。会话删除回执和恢复栅栏独立于审计，删除审计可按期清理。无法解释的历史时间戳保留供核验，维护模式不清理。

### Session 保留期

新建会话在同一事务内读取当前有效 Profile，以创建时的 UTC 时间加上 `session.retention_days` 写入 `retention_until`。默认 90 天。配置切换影响后续创建的会话，已有截止时间与首次创建回执保持一致。Profile 加载检查截止日期是否在 SQLite 的四位年份范围内。写入事务再次验证截止日期，拒绝无法表示的旧配置并回滚本次创建。

会话目录随当前所有者可见的摘要读取截止时间，使用可选 RFC 3339 UTC 字段 `retention_until`。单会话快照采用可选 `retention_until_unix_seconds`。缺少可解析值的历史记录省略相应字段。

ADR-058 给出默认保留期，ADR-074 规定手动归档。显式删除遵循下述二次确认流程。到期清理仍需统一决定保留期从创建还是最后活动起算、到期是否影响查询或写入、活动及悬挂 Turn 如何处理，以及清理整个会话还是裁剪终态 Turn 和领域事件。若允许保留会话并裁剪历史，须定义事件序号下界、快照及游标失效规则、分支切点及幂等回执保留策略，以及备份恢复如何尊重已清理范围。

### Session 删除

删除预览保存 60 秒有效的令牌摘要，固定请求、主体、Session 版本和待删除数据视图。确认事务只处理无活动 Turn 且可验证归属的会话，清理分支、消息、普通事件、索引、快照、游标和通知的同时提交回执及最小审计。共享附件继续保留。最后一个引用解除时提交附件回收任务，等待五分钟宽限期后由定时任务处理。无法核验的历史引用和游离队列记录会阻止删除。

内建文本产物须有已完成的调用账本、匹配的批准审计和正确的文件摘要。预览和确认只读核验私有目录中的已存在文件。确认事务删除调用账本前，把产物标识和摘要写入持久清理队列。宽限期后，定时任务核验内容并原子改名再清理。中断时可按持久任务重新核验并完成。若 `Failed` / `NotPublished` 账本与同一调用的 `InvocationStarted`、`InvocationNotPublished` 事实一致且无结果引用，则可直接删除调用账本，无需登记文件清理。证据缺失、相互矛盾或托管范围不明时阻止 Session 删除。已有备份按独立的备份保留策略管理。

## 备份恢复演练

每月执行一次恢复演练，并在服务端大版本、SQLite Schema、插件协议、执行器或信任根变化后追加专项演练。

```text
生成样例 Session → 追加领域事实 → 运行工具和外部副作用模拟
→ 生成快照和 WAL → 注入崩溃/锁冲突/Worker 中断
→ 恢复备份 → 回放事件 → 检查 sequence 和索引
→ 检查 Invocation Ledger → 验证 OutcomeUnknown 对账
→ 验证客户端快照/cursor 重连 → 记录 RTO/RPO 和缺陷
```

演练必须验证以下结果。

- 最近快照和连续 WAL 可以恢复。
- Session sequence 无缺失和重复。
- Turn、QueueEntry、Invocation 和 Cursor 可重建。
- 未知副作用不会自动重放。
- FTS5、附件引用计数和 GC Job 保持一致。
- 迁移失败会恢复有效备份并进入维护状态。
- 恢复完成前服务端不会接收新的 Turn。

仓库的 `.github/workflows/recovery-drill.yml` 在每月 1 日 03:13 UTC 执行。持久化与运行时源码、迁移、协议、依赖锁文件或发布脚本变化时触发专项验证，也可手动运行。Linux 作业执行真实服务的备份恢复与附件清理，复用 SQLite WAL、账本、FTS5、GC 与迁移测试。Windows 作业执行签名 Worker 测试，包括副作用已落盘而业务提交失败时用账本核实结果，以及证明凭据准备期间退出的 Worker 无法发布就绪。任一作业失败时门禁失败。

`continuous-wal-recovery.json` 记录临时数据目录中实际测得的只读恢复耗时、源主库提交游标、恢复游标、快照游标和丢失事实数。计时从停机后的主库损坏注入完成，到维护端返回可读快照并完成从该游标的首次续订。损坏前从只读主库复核提交位置，恢复后逐条比较持久事实并检查序号连续。只有通过数据对比、验证维护模式拒绝新 Turn 后才写出证据。这个 RTO 与 RPO 对应当次夹具，生产告警阈值仍需独立运维数据。

`abrupt-wal-recovery.json` 使用独立数据目录和真实服务二进制。夹具暂停归档发布，确认两个新的 Turn 事实已提交，随后只终止本次启动的服务进程，使终止前的 WAL 留在原位。在私有副本中分别读取带 WAL 和无 WAL 的主库，核对已提交事实及摘要，再仅损坏原主库。维护服务须恢复最后已校验的归档游标、逐条重放已有事实并拒绝新 Turn。证据记录进程终止前实际可见的损失时间区间、丢失事实数和损坏后到快照与续订可用的耗时。维护副本无法重建已损坏主库的当前游标，损失区间来自终止前的现场记录。

`missing-wal-segment-recovery.json` 先使用真实 SQLite 发布两段连续 WAL，校验完整归档在基线文件时间较新时仍恢复到增量游标。随后从夹具目录移除已发布的末段，验证服务恢复独立基线、按快照续订、拒绝新 Turn 并保留其余源文件。报告记录已发布清单、片段、恢复镜像的 SHA-256、游标、丢失事实数及只读恢复耗时。该注入验证文件缺失后的应用恢复。真实断电验收需要目标硬件和文件系统，并记录掉电时点、重启后实际留存文件及可恢复位置。

`recovered-data-consistency.json` 从同一个损坏主库恢复夹具记录快照及事实的一致性、FTS5 有效文档和软删除、跨 Session 附件引用、引用计数及待执行 GC Job。迁移演练另外确认失败事务回滚、升级前已验证镜像进入只读维护。SQLite 锁演练分别覆盖启动等待超限后重新打开、运行中 Session 创建冲突后按原幂等命令重试。未封存 WAL 的进程退出已在独立服务进程验证，硬件断电及目标文件系统的落盘行为仍需目标环境演练。

## 编码前检查清单

- [ ] 所有表、索引、外键和迁移文件通过 `sqlx migrate` 验证。
- [ ] WAL、快照和备份校验记录可查询。
- [ ] 领域事实和实时信号使用不同的序列和恢复语义。
- [ ] 每个外部副作用都能通过 Invocation Ledger 对账。
- [ ] 附件、FTS5 和审计删除策略通过事务测试。
- [ ] 恢复演练覆盖数据库损坏、锁冲突、WAL 缺失和 Worker 崩溃。
- [ ] RTO、RPO、备份保留和业务保留显示在状态面板。
