## Purpose

规定会话标签的唯一归属、校验规则、保留字门控与归档通道，以及 `session.update` 对 `tag` 和 `time.archived` 的分发行为。

## ADDED Requirements

### Requirement: Tag is owned by session-meta-tag

会话标签 SHALL 是每会话至多一个值的字段，由 `session-meta-tag` 经 session-meta 读写；读取有效标签时 SHALL 采用与会话查询相同的口径，使旧转录投影出的标签同样可读。

#### Scenario: Set then clear
- **WHEN** 对会话依次调用 `set_tag("foo")`、`get_tag`、`set_tag(None)`、`get_tag`
- **THEN** 两次读取依次为 `Some("foo")` 与 `None`，会话查询返回的 `tag` 同步变化

### Requirement: Tag values are validated before writing

`set_tag` SHALL 在写入前规范化并校验标签：剥掉开头的连续 `#`、去除首尾空白，拒绝含控制字符的值、超过 64 个码点的值，以及小写比较后等于 `archived` 或 `all` 的保留字；校验失败 SHALL 返回 `MetaError::Rejected` 且不写入任何事实；规范化后为空的值 SHALL 与 `null` 一样移除标签。

#### Scenario: Accepted values
- **WHEN** 传入 `"foo"`、`"##foo"`、`"  foo  "` 或 64 个 `中`
- **THEN** 规范化结果依次为 `"foo"`、`"foo"`、`"foo"` 与原值

#### Scenario: Rejected values
- **WHEN** 依次传入 `"a\u{0007}b"`、65 个 `a`、`"archived"`
- **THEN** 拒绝原因依次为 `tag must not contain control characters`、`tag must not exceed 64 characters`、`tag is reserved: archived`

#### Scenario: Empty value removes the tag
- **WHEN** 会话已有标签并调用 `set_tag("")`
- **THEN** `get_tag` 返回 `None`

### Requirement: Reserved tag values are guarded for every writer

`session-meta-tag` SHALL 在 `pre/session-meta-change` 上校验字段名为 `tag` 的写入：写入方不是本组件且新值非法或为空时 SHALL 拦截；删除、恢复回填以及本组件自己的写入 SHALL 放行。

#### Scenario: Another writer uses a reserved value
- **WHEN** 其他写入方直接经 session-meta 写入 `tag = "archived"`
- **THEN** 写入被拒绝，拒绝原因为 `tag is reserved: archived`

#### Scenario: Another writer uses a valid value
- **WHEN** 其他写入方直接经 session-meta 写入 `tag = "foo"`
- **THEN** 写入成功，`get_tag` 返回 `Some("foo")`

### Requirement: Archive is a reserved tag written through one channel

`set_archived(id, true)` SHALL 把有效标签写成 `archived`；`set_archived(id, false)` SHALL 只在有效标签为 `archived` 时清除标签。有效标签为 `archived` 时 `set_tag` SHALL 被拒绝。

#### Scenario: Archive then unarchive
- **WHEN** 依次调用 `set_archived(true)`、`get_tag`、`set_archived(false)`、`get_tag`
- **THEN** 读取依次为 `Some("archived")` 与 `None`

#### Scenario: Tagging an archived session
- **WHEN** 会话已归档后调用 `set_tag("bar")`
- **THEN** 返回 `Rejected`，原因为 `archived sessions cannot be tagged`

### Requirement: Legacy tag slot does not outlive a tag write

标签组件写入或清除标签时，如果旧转录投影出的 `("session-archive", "tag")` 存在，SHALL 同时清除它。

#### Scenario: Clearing removes a legacy value
- **WHEN** 旧槽位的值为 `"old"`，随后调用 `set_tag(None)`
- **THEN** `get_tag` 返回 `None`

### Requirement: Tags reach sessions that are not open in this process

标签的写入与清除 SHALL 对未在本进程打开的会话（服务重启后尚未加载，或已经关闭）同样生效，不要求先打开会话；归档通道 `set_archived` SHALL 同样如此。

#### Scenario: Tag a session that was never opened
- **WHEN** 会话只有转录、在本进程没有活跃登记，依次调用 `set_tag("feat")`、`get_tag`、`set_tag(None)`、`get_tag`
- **THEN** 两次读取依次为 `Some("feat")` 与 `None`

### Requirement: session.update dispatches tag and time.archived

`session.update` SHALL 把 `tag` 交给 `session-meta-tag`（显式 `null` 表示移除），把 `time` 交给 `session-archive`（`archived` 有值即归档，缺省即取消归档），提交顺序为权限模式、标题、标签、归档；响应 SHALL 带写入后的实际值。标签服务或归档服务缺席时 SHALL 返回 500；`Rejected` 与 `NotActive` SHALL 映射为 400。wire 契约不接受显式的 `archived: null`，带它的请求在解析阶段即被拒绝。

#### Scenario: Tag is written
- **WHEN** 请求体为 `{"tag":"foo"}`
- **THEN** 响应 200，标签服务收到 `Some("foo")`，响应的 `tag` 为 `"foo"`

#### Scenario: Tag is removed
- **WHEN** 请求体为 `{"tag":null}`
- **THEN** 响应 200，标签服务收到 `None`

#### Scenario: Archive and unarchive
- **WHEN** 请求体依次为 `{"time":{"archived":1}}`、`{"time":{}}`
- **THEN** 归档服务依次收到 `archived = true`、`false`

#### Scenario: Explicit null archive time is rejected by the contract
- **WHEN** 请求体为 `{"time":{"archived":null}}`
- **THEN** 响应 400，归档服务没有收到调用

#### Scenario: Service is unavailable
- **WHEN** 请求体带 `tag` 或 `time`，而对应服务没有挂载
- **THEN** 响应 500

### Requirement: Archived sessions are filtered and stamped

会话列表 SHALL 在未指定 `includeArchived = true` 时剔除有效标签为 `archived` 的会话；会话响应 SHALL 在归档时输出 `time.archived`，其值等于该会话的 `time.updated`，未归档时省略该字段。

#### Scenario: Archived session visibility
- **WHEN** 会话已归档后分别用缺省参数与 `includeArchived = true` 列出会话
- **THEN** 缺省结果不含该会话，`includeArchived = true` 的结果包含该会话

#### Scenario: Archive time in the response
- **WHEN** 读取一个已归档会话与一个未归档会话
- **THEN** 前者的 `time.archived` 是与 `time.updated` 相等的数字，后者没有 `time.archived`
