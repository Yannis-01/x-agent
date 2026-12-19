## Purpose

规定会话工作目录切换后，进程内缓存会话目录的会话事实登记表与对外事件标签保持一致，避免事件已路由到新工作区但载荷仍携带旧目录。

## ADDED Requirements

### Requirement: 会话目录事实跟随 cwd_change 同步更新

创建或恢复事件登记过目录事实的会话，收到 `session-management/session/cwd_change` 后，所有缓存会话目录的登记表 SHALL 把该会话的目录更新为事件载荷的 `directory`：`session-meta` 的 `SessionFactsIndex`、`session` 的 `SessionFactsCache`、`context` 的 `SessionPublicFactsIndex`。更新 SHALL 保留该会话的创建时刻、父子关系、标题等既有事实；未登记过的会话 SHALL 忽略更新，不新增条目。

#### Scenario: cd 到 B 后写元数据
- **WHEN** 会话在 A 目录创建并登记目录事实，`cd` 切换到 B 并成功发布 `cwd_change`，随后写入一条会话元数据
- **THEN** 发布的 `SessionMetaUpdatedEvent` 外层标签 `session_directory` 为 B，对外路由到 B 工作区；载荷包含本次元数据变更

#### Scenario: 关闭通知的目录标签
- **WHEN** 会话切到 B 后收到关闭 / 删除事件
- **THEN** 关闭 / 删除通知的目录标签为 B，不是创建时的 A

#### Scenario: 用量增量的目录标签
- **WHEN** 会话切到 B 后发布上下文用量增量
- **THEN** `ContextUsageEvent` 的目录标签为 B，父子关系标签不变

#### Scenario: 未登记会话的迟到目录事件
- **WHEN** 从未登记过事实的会话收到 `cwd_change`
- **THEN** 各登记表不新增条目，该会话仍没有目录标签
