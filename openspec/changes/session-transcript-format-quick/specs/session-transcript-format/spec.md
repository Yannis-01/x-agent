## Purpose

规定转录条目的落盘形态：每条条目携带会话归属与写入端版本，用户提示、助手回复、工具结果、附件与扩展按消息协议落盘，内容块以 `type` 判别；读取侧按同一套形态还原会话消息，不兼容旧写法。

## ADDED Requirements

### Requirement: Every entry carries session id and writer version

转录追加入口 SHALL 为每一条写入的条目补齐顶层 `sessionId`（本次追加的会话 ID）与 `version`（写入端版本 `APP_VERSION`）；条目已带同名非空字符串时 SHALL 不覆盖。补全 SHALL 在转录服务层完成，后端不感知这两个键。

#### Scenario: User message entry carries session id and version
- **WHEN** 会话 `s-1` 追加一条用户消息
- **THEN** 该行顶层 `sessionId` 为 `s-1`，`version` 非空

#### Scenario: Init entry carries session id and version
- **WHEN** 新建会话写入 init 条目
- **THEN** init 行顶层 `sessionId` 等于会话 ID，`version` 非空

### Requirement: User prompt entry is written in message form

`type=user` 条目的 `message` SHALL 为 `{"id", "role": "user", "content"}`：`content` 在内容恰好是一个文本块时写成字符串，其余写成内容块数组（空内容写成空数组）；`id` 是消息标识，`synthesized` 只在为真时写。条目 SHALL NOT 写 `usage`、`isApiError`、`stopReason`、`modelResponseId`。

真实用户提示（`prompt_async` 输入）SHALL 在条目顶层带 `isUserPrompt: true`；判定为：消息不是合成的、元数据没有 `isCompactSummary = true`、文本不以 `<system-reminder>` 开头、来源细分不是 `command` / `hook_result`。工具结果、附件、合成轮间通知、中断说明、压缩摘要 SHALL NOT 带该字段。

#### Scenario: Prompt is written as string content
- **WHEN** 用户经 `prompt_async` 发送一段文本
- **THEN** 用户条目顶层 `isUserPrompt` 为 `true`，`message.role` 为 `user`，`message.content` 是这段文本

#### Scenario: Synthetic user message has no prompt flag
- **WHEN** 运行中写入一条轮间通知或中断说明
- **THEN** 该条目的 `message.synthesized` 为 `true`，顶层没有 `isUserPrompt`

### Requirement: Tool results are user entries

工具结果 SHALL 写成 `type=user` 条目，`message` 为 `{"id", "role": "user", "content": [{"type": "tool_result", "tool_use_id", "content"}…]}`；`is_error` 为真时内容块多带 `"is_error": true`。落盘 SHALL NOT 再有顶层 `type=tool`。工具调用只作为助手消息的 `tool_use` 内容块存在。

#### Scenario: Tool result round trips as a tool message
- **WHEN** 一条工具结果落盘后重新读取
- **THEN** 盘上没有 `type=tool` 行，该行 `message.content[0].type` 为 `tool_result`，读回得到工具结果消息

### Requirement: Assistant entry is written in message form

`type=assistant` 条目的 `message` SHALL 为 `{"id", "type": "message", "role": "assistant", "content": [内容块…]}`，`content` 恒为数组。产出这条回复的提供方与模型 SHALL 记在消息体的 `providerId` / `modelId`（有值时写），消息的其余扩展属性 SHALL 收在消息体的 `metadata` 对象里、不再平铺在条目顶层（静音标记与来源细分除外）。`usage` SHALL 为 `{"input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens", "output_tokens"}`，只在有值时写；`modelResponseId`、`stopReason` 只在有值时写，`isApiError` 只在为真时写。

#### Scenario: Assistant message records the model that produced it
- **WHEN** 一次模型回复落盘
- **THEN** 助手条目的 `message.providerId` 与 `message.modelId` 是本次请求实际使用的提供方与模型

#### Scenario: Extra attributes live under metadata
- **WHEN** 助手消息的消息头带其他扩展属性
- **THEN** 它们出现在 `message.metadata` 里，条目顶层不再有同名字段

#### Scenario: Assistant message keeps its model metadata
- **WHEN** 一次带用量的模型回复落盘
- **THEN** 助手条目的 `message.type` 为 `message`、`message.role` 为 `assistant`，`message.usage` 是四字段蛇形对象

### Requirement: Content blocks are discriminated by type

内容块 SHALL 以 `type` 判别，取值为 `text`、`thinking`、`tool_use`、`tool_result`、`image`、`document`；字段分别为 `text`、`thinking`、`id` + `name` + `input`、`tool_use_id` + `content` + 可选 `is_error`、`value`、`value`。判别字段 SHALL NOT 再是 `part_type`；读侧只认 `type`，无法识别的块与字段不全的块被跳过。

#### Scenario: Text block is written with type
- **WHEN** 一条文本块落盘
- **THEN** 盘上是 `{"type":"text","text":"…"}`

#### Scenario: Legacy part_type block is ignored
- **WHEN** 读取一条内容块判别字段为 `part_type` 的消息
- **THEN** 该块被跳过，消息只保留能识别的内容块

### Requirement: Attachment and extension payloads move inside message

`type=attachment` / `type=extension` 条目 SHALL 把提供方子类型、元数据与界面片段信息收进内层 `message`：`{"type": 提供方子类型, "content": …, "partKind"?, "messageId"?}`；顶层仍是 `type=attachment` / `type=extension`，消息头的扩展元数据（含 `isMute`）仍平铺在条目顶层。

#### Scenario: Attachment round trips after restart
- **WHEN** 一条附件消息落盘后重新打开会话
- **THEN** 条目 `message.type` 是提供方子类型，`message.partKind`、`message.messageId` 就位，恢复出的视图与写入前一致

### Requirement: System entries keep their envelope

`type=system` 的普通消息 SHALL 保持 `message: {"id", "content", …}` 信封，不加 `role`，只有内容块判别字段改为 `type`；init、压缩边界、回退边界、操作条目的结构 SHALL 不变。

#### Scenario: System message keeps its envelope
- **WHEN** 一条 system 消息落盘
- **THEN** 条目的 `message` 里没有 `role`，内容块判别字段是 `type`

### Requirement: Reading reconstructs messages by type and blocks

读取 SHALL 按顶层 `type` 分派：`user` 且 `content` 含 `tool_result` 块 → 工具结果消息，否则用户消息；`assistant` → 助手消息；`system` 按 `subtype` 区分 init、边界与普通消息；`attachment` / `extension` 从内层 `message` 读取提供方子类型与元数据。条目顶层的 `isUserPrompt` SHALL 视为结构字段，不收回消息头元数据；助手消息体的 `providerId` / `modelId` 与 `metadata` SHALL 收回消息头元数据。

#### Scenario: User entry without tool results reads as a user message
- **WHEN** 读取一条 `content` 只有文本块的用户条目
- **THEN** 得到用户消息，内容块是文本块

### Requirement: Legacy entry formats are not recognized

读取 SHALL NOT 识别旧写法：顶层 `type=tool`、`part_type` 内容块、驼峰 `message.usage` / `message.isApiError`、顶层 `subtype` + `content` 的附件。契约的磁盘判别 SHALL 去掉 `tool` 标签。

#### Scenario: Tool type is no longer a message type
- **WHEN** 用 `tool` 判别一条条目的类别
- **THEN** 判别结果是未知类型，该行不进入消息视图

### Requirement: Inline operation entries share the same shape

操作条目 `with` 里的内联消息 SHALL 由与直接追加相同的编码产出（含 `sessionId` 与协议化 `message`），读取内联条目时 SHALL 按同一套合法性规则校验（消息类型与 `message` 载荷）。

#### Scenario: Inline entry matches appended entry
- **WHEN** 替换操作把新消息内联进操作条目
- **THEN** 内联消息的 `type`、`message`、`sessionId` 与直接追加写出的条目一致

### Requirement: Transcript files carry the format version in their name

会话转录文件 SHALL 命名为 `<session_id>.v2.jsonl`，子代理转录 SHALL 命名为 `agent-<id>.v2.jsonl`；扫描、采纳、迁移与删除 SHALL 按同一后缀识别。

#### Scenario: Session transcript file name carries the version
- **WHEN** 会话 `s-1` 首次写入转录
- **THEN** 文件名为 `s-1.v2.jsonl`，子代理文件名为 `agent-<id>.v2.jsonl`

### Requirement: File format version is declared on the first entry

文件格式版本 SHALL 写在文件第一条条目的 `format` 字段上（取值见 `FORMAT_VERSION`），SHALL NOT 再单独占一行版本头。新建文件 SHALL 只创建空文件；写入侧在目标文件还没有任何条目时为本次写出的条目补 `format`，写失败时保留补写机会。branch 形态 fork 的基线指针 SHALL 自带 `format`；clone 形态 fork 与子代理转录的第一条写入条目同样带 `format`。非空文件的首条条目没有 `format` 时 SHALL 按「不支持的格式」拒绝读写。分支指针不占修订号。

#### Scenario: Ordinary session declares the version on its init entry
- **WHEN** 新建会话写入 init 条目
- **THEN** 该行带 `format: 2`，文件里没有独立的版本头行

#### Scenario: A pre-change file is rejected
- **WHEN** 读取一个首行是独立版本头、没有 `format` 字段的旧文件
- **THEN** 读取按不支持的格式失败，而不是读出半截历史
