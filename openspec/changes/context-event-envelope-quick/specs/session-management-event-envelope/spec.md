## Purpose

规定 `session-management` 插件 `codeagent` 组件发布的 Cordis 事件的命名、统一外层，以及订阅方读取会话归属的方式。

## ADDED Requirements

### Requirement: codeagent events carry the session-management prefix

`session-management` 插件 `codeagent` 组件发布的每一个 Cordis 事件 SHALL 以 `session-management/` 为前缀，后接迁移前的原事件名；原事件名 SHALL 保持不变。对外 SSE 事件名 SHALL 不因该前缀改变。

#### Scenario: Notification event name

- **WHEN** 读取 `SessionCreatedEvent::NAME`、`CompactCompletedEvent::NAME`、`MessageRemovedEvent::NAME`
- **THEN** 分别为 `session-management/session/created`、`session-management/compact/completed`、`session-management/message/removed`

#### Scenario: Waterfall event name

- **WHEN** 读取 `CompactPreCompactEvent::NAME`、`SessionMetaChangePreEvent::NAME`
- **THEN** 分别为 `session-management/pre/compact`、`session-management/pre/session-meta-change`

### Requirement: notification events use the unified envelope without session id in properties

由 `codeagent` 组件通过 `emit` 发布的通知事件 SHALL 以 `EventEnvelope<T>` 作为 `Args`，其中 `T` 为迁移前的载荷去掉 `session_id` 字段；`T` 的其余字段 SHALL 与迁移前一致。发布时外层 `session_id` SHALL 为事件所属会话，`source` SHALL 为 `session-management`，`uuid` 与 `timestamp` SHALL 由发布方生成且同一进程内不重复。waterfall 事件的 `Args` SHALL 保持迁移前的类型。

#### Scenario: Envelope carries the session

- **WHEN** 会话 `s1` 关闭并发布 `SessionClosedEvent`
- **THEN** 订阅方收到的外层 `session_id` 为 `s1`，`properties` 含 `cwd` 与 `reason` 且不含 `session_id`

#### Scenario: Waterfall args unchanged

- **WHEN** 读取 `CompactPreCompactEvent::Args` 与 `SessionMetaChangePreEvent::Args`
- **THEN** 仍为 `PreCompactPayload` 与 `MetaChangePayload`，`MetaChangePayload` 仍含 `session_id`

#### Scenario: Post meta change uses session-less properties

- **WHEN** 元数据变更生效并发布 `SessionMetaChangePostEvent`
- **THEN** `Args` 为 `EventEnvelope<MetaChangeAppliedPayload>`，其 `properties` 含 `name`、`plugin_name`、`old_value`、`value`、`source`，会话标识在外层

### Requirement: subscribers read the session from the envelope

契约 SHALL 为 `EventEnvelope<P>` 提供 `SessionEventEnvelope::session_id() -> SessionId`。外层填写了会话时它 SHALL 返回该会话的类型化标识；没有填写时 SHALL 返回空标识。

#### Scenario: Subscriber resolves the session

- **WHEN** 订阅方在 `SessionCreatedEvent` 监听器里调用 `session_id()`
- **THEN** 得到发布方写在外层的会话标识，与发布前载荷里的 `session_id` 一致

### Requirement: public SSE projections keep their shape

`session-management` 对外投影 SHALL 继续发布迁移前的 SSE 事件名与载荷形状；需要会话标识的字段 SHALL 取自外层 `session_id`。

#### Scenario: Session closed projection

- **WHEN** 会话 `s1` 关闭
- **THEN** 对外仍发布 `session.deleted`，载荷中的 `sessionID` 为 `s1`
