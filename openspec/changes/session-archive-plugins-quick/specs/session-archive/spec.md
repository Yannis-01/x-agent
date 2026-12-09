## Purpose

规定 `session-archive` 的归档、删除编排、删除端点归属与过期清理行为。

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

### Requirement: Deletion endpoint is registered by session-archive

`DELETE /api/v{1,2}/session/{session_id}` SHALL 由 `session-archive` 注册；会话插件不再注册该端点。成功时 SHALL 返回 `true`，会话不存在或重复删除 SHALL 返回 404，ID 形状非法 SHALL 返回 400。

#### Scenario: Route ownership
- **WHEN** 同时挂载会话插件与 `session-archive`
- **THEN** 会话插件注册列出、查询、读取消息各两个版本的端点，`DELETE` 的 v1 与 v2 路由存在

### Requirement: Expired sessions can be cleaned on request

`cleanup_expired_sessions(older_than)` SHALL 列出全部会话（含归档），删除 `time.updated` 早于截止时刻的会话，并返回清理与失败的数量；它 SHALL 不被自动定时触发。

#### Scenario: Only old sessions are removed
- **WHEN** 两个会话的修改时间分别早于和晚于截止时刻
- **THEN** 只有早于截止时刻的会话被删除，返回的清理数量为 1
