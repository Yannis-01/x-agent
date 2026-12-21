## ADDED Requirements

### Requirement: 会话 JSON 投影不输出非法 null

会话端点（`session.list`、`session.get`、`session.fork`、`session.revert`）的会话对象投影 SHALL
仅在可选字段有值时输出 `tag`、`fileSize`、`messageCount`；无值时 SHALL 省略对应键而不是输出显式
`null`。

#### Scenario: 可选字段无值时省略
- **WHEN** 会话记录没有 tag、fileSize、messageCount
- **THEN** 响应 JSON 中不存在这三个键

### Requirement: `session.revert` 响应符合会话回退契约

`POST /api/v1|v2/session/{sessionID}/revert` 的成功响应 SHALL 为契约的
`SessionRevertResponse200`（裸 `Session`），回退详情 SHALL 嵌套在 `Session.revert` 中；
`revert` SHALL 包含 `messageID`、`operation`、`removedMessageIds`，请求带来 `partID` 时 SHALL
包含 `partID`；有文件变更时 `revert.diff` SHALL 为字符串，无文件变更时 SHALL 省略；响应 SHALL
可被客户端按 `Session` 契约反序列化，且不得出现顶层 `session` 包装字段。

#### Scenario: 回退响应可被契约反序列化
- **WHEN** 对已存在会话回退成功
- **THEN** 响应反序列化为 `Session`，`id` 为回退后的会话 ID，`revert.messageID` 与
  `revert.removedMessageIds` 正确，且不存在顶层 `session` 包装

### Requirement: `session.revert` 的 `feedback` 透传到 summarize 压缩

请求体 `feedback` SHALL 在 `operation` 为 `summarize` 或 `summarize_up_to` 时作为
`custom_instructions` 传入压缩请求；缺省或空时保持 `None`。

#### Scenario: summarize 回退携带反馈
- **WHEN** 请求 `operation=summarize` 且 `feedback="focus on auth"`
- **THEN** 捕获的压缩请求 `custom_instructions` 为 `"focus on auth"`

### Requirement: `session.turnDiffs` 支持 from/to 范围

`GET /session/{sessionID}/turn-diffs` SHALL 接受 `from` 与 `to`（均为 `>= 1` 的整数，1 起始闭区间）
并按原始 `turnIndex` 过滤结果；非法值或 `from > to` SHALL 返回 `400` 与
`session.invalid_request`。

#### Scenario: 按范围过滤轮次
- **WHEN** 会话有两轮有文件变更的轮次，请求 `from=2` 或 `from=2&to=2`
- **THEN** 只返回 `turnIndex=2` 的轮次；`to=1` 返回空数组；`from=0` 或 `from=3&to=2` 返回 `400`

### Requirement: v1 不提供 activate 端点

`POST /api/v2/session/{sessionID}/activate` SHALL 注册并返回布尔结果；v1 对应路径 SHALL 不注册，
与 v1 契约一致。

#### Scenario: 仅 v2 注册 activate
- **WHEN** session 插件挂载完成
- **THEN** v2 activate 路由存在，v1 activate 路由不存在

### Requirement: v2 summarize 响应投影压缩回执字段

`POST /api/v2/session/{sessionID}/summarize` 成功响应 SHALL 包含压缩回执已有的
`preTokens`、`messagesSummarized` 与 `trigger`；无数据来源的可选字段保持缺席。

#### Scenario: 成功摘要返回回执统计
- **WHEN** v2 summarize 成功提交两条消息的压缩
- **THEN** 响应 `messagesSummarized` 为 2，`trigger` 为 `manual` 或 `auto`

### Requirement: session.create 读取契约字段并持久化 metadata

`POST /session` SHALL 按契约名读取 `parentID` 与 `workspaceID`（兼容 `parentId`/`workspaceId`
别名），`metadata` 字段 SHALL 为对象类型，否则返回 `400`；创建成功响应在会话有工作区标识时
SHALL 返回 `workspaceID`。请求 `metadata` 对象的每个字段 SHALL 作为会话元数据持久化，并在
创建返回前可通过会话查询读到。

#### Scenario: 契约字段与 metadata 生效
- **WHEN** 创建请求带 `parentID`、`workspaceID` 和 `metadata={"desktop_session_id":"desktop-1"}`
- **THEN** 会话归属记录相应父会话与工作区，创建响应与会话详情的 `metadata` 包含该键值

#### Scenario: 非法 metadata 被拒绝
- **WHEN** 创建请求的 `metadata` 不是对象
- **THEN** 返回 `400` 与 `session.invalid_request`
