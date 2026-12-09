## Purpose

规定 `session-archive` 的归档、删除编排、删除端点与归档服务的协作、过期清理与定期清理行为。

## ADDED Requirements

### Requirement: Archive delegates to the tag channel

`archive_session(id, archived)` SHALL 先校验会话 ID 的形状，再确认会话存在，然后经 `session-meta-tag` 的归档通道写入或清除 `archived` 标签。

#### Scenario: Invalid session id
- **WHEN** 会话 ID 不是 UUID 形状
- **THEN** 返回 `ArchiveError::InvalidSessionId`，不触碰存储

#### Scenario: Unknown session
- **WHEN** 会话不存在
- **THEN** 返回 `ArchiveError::NotFound`

### Requirement: Deletion waits for title generation then runs the session pipeline

`delete_session(id, timeout)` SHALL 依次执行：校验 ID 形状、确认会话存在、在标题插件在场时至多等待 `min(timeout, 5 s)` 让在途的标题生成结束、调用会话删除管线（关闭会话、删除元数据、经转录删除屏障移除转录、发布删除事件）。`DeleteReport.transcript_removed` SHALL 反映删除后转录是否已不存在。

#### Scenario: Delete an existing session
- **WHEN** 删除一个存在的会话
- **THEN** 返回的报告里 `transcript_removed` 为 `true`，之后读取该会话得到 `NotFound`

#### Scenario: Delete twice
- **WHEN** 对同一个会话再次调用删除
- **THEN** 返回 `ArchiveError::NotFound`

### Requirement: Deletion endpoint is registered by the session plugin and uses the archive orchestration

`DELETE /api/v{1,2}/session/{session_id}` SHALL 由会话插件注册，`session-archive` SHALL 不注册任何 HTTP 端点。归档服务在场时会话插件 SHALL 经 `delete_session` 删除（删除前等待在途的标题生成），不在场时 SHALL 直接调用会话删除管线。成功时 SHALL 返回 `true`，会话不存在或重复删除 SHALL 返回 404，ID 形状非法 SHALL 返回 400。

#### Scenario: Route ownership
- **WHEN** 分别在挂载与不挂载 `session-archive` 的情况下启动会话插件
- **THEN** 会话插件注册列出、查询、读取消息、删除各两个版本的端点，路由总数相同

#### Scenario: Archive plugin is absent
- **WHEN** 没有挂载 `session-archive`，调用 `DELETE /api/v1/session/{session_id}`
- **THEN** 响应 200 且响应体为 `true`，之后读取该会话得到 404

### Requirement: Expired sessions can be cleaned on request

`cleanup_expired_sessions(older_than)` SHALL 列出全部会话（含归档），删除 `time.updated` 早于截止时刻的会话，并返回清理与失败的数量。

#### Scenario: Only old sessions are removed
- **WHEN** 两个会话的修改时间分别早于和晚于截止时刻
- **THEN** 只有早于截止时刻的会话被删除，返回的清理数量为 1

### Requirement: Periodic cleanup is off unless a retention period is configured

定期清理 SHALL 默认关闭：只有配置里显式给出 `cleanupPeriodDays` 且它是正整数时才启用，按该天数清理过期会话；没有配置、配置为 `0`、负数或非整数都 SHALL 按关闭处理，SHALL 不存在兜底的默认天数。`session-archive` SHALL 在配置注册表在场时声明整数类型的 `cleanupPeriodDays`。清理任务 SHALL 在启动时执行一次，之后按周期执行，每次执行前重新读取配置；任务 SHALL 随插件的运行代次结束而停止。

#### Scenario: No retention period is configured
- **WHEN** 配置里没有 `cleanupPeriodDays`，或它的值为 `0`
- **THEN** 等过多个清理周期后，修改时间很早的会话仍然存在

#### Scenario: A positive retention period is configured
- **WHEN** 配置 `cleanupPeriodDays` 为 `1`，一个会话的修改时间早于一天前，另一个会话刚刚修改
- **THEN** 启动后的第一次清理删除前一个会话并保留后一个会话

#### Scenario: The configuration changes while running
- **WHEN** 运行中把 `cleanupPeriodDays` 改为 `0`，之后再改回正整数
- **THEN** 改为 `0` 后的清理周期不再删除会话，改回后的下一个清理周期恢复删除

### Requirement: Archive reaches sessions that are not open in this process

归档、取消归档与删除 SHALL 对未在本进程打开的会话（服务重启后尚未加载，或已经关闭）同样生效，前提是该会话的转录仍然存在。

#### Scenario: Archive a closed session
- **WHEN** 会话已关闭（转录保留），依次调用 `archive_session(id, true)` 与 `archive_session(id, false)`
- **THEN** 归档后默认列表不含该会话而 `include_archived = true` 的列表包含它，取消归档后默认列表重新包含它
