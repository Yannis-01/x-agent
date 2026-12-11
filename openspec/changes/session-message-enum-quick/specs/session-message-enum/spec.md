## Purpose

规定会话消息按类型建模后的结构与行为：`Message` 是按 `type` 区分的枚举，内容块按 `part_type` 判别，附件和扩展是顶层类型；附件只保存一份元数据，给模型的消息由提供方登记的序列化服务派生，给界面的 part 由消息上的片段类型和元数据按固定规则得到，两者都不落盘；转录条目与会话消息一一对应。

## ADDED Requirements

### Requirement: Session message is discriminated by type

会话契约的 `Message` SHALL 是枚举，变体为 `System`、`User`、`Assistant`、`Tool`、`Attachment`、`Extension`、`CompactBoundary`、`RevertBoundary`；契约 SHALL 不再提供 `MessageRole` 和 `MessageKind`。每条消息都有的信息（`id`、`uuid`、`timestamp`、`is_persist`、`is_mute`、`meta`）SHALL 放在消息头 `MessageHead` 中。Core SHALL 以扩展 trait 的形式提供按变体读取消息的方法：`head`、`head_mut`、`conversation`、`conversation_mut`、`provider` 和 `blocks`。

#### Scenario: Conversation message exposes its head
- **WHEN** 构造一条 id 为 `msg-1` 的 `Message::User`，内容是一个文本块
- **THEN** `head().id` 为 `msg-1`，`blocks()` 的长度为 1

#### Scenario: Non-conversation message has no blocks
- **WHEN** 对 `Message::Attachment`、`Message::CompactBoundary` 调用 `blocks()`
- **THEN** 返回空切片

### Requirement: Content blocks are discriminated by part_type

`MessageBlock` SHALL 只包含 `Text`、`Thinking`、`ToolUse`、`ToolResult`、`Image`、`Document` 六种内容块。内容块序列化到转录时 SHALL 以 `part_type` 作为判别字段，取值分别为 `text`、`thinking`、`tool_use`、`tool_result`、`image`、`document`，其余字段名 SHALL 与改动前一致；`Text`、`Thinking`、`Image`、`Document` 的字段分别为 `text`、`thinking`、`value`、`value`。这个格式 SHALL 由派生的序列化得到，契约仓不手写序列化实现。无法识别的 `part_type` 或字段不全的内容块 SHALL 反序列化失败，由调用方跳过。

#### Scenario: Text block serialization
- **WHEN** 序列化 `MessageBlock::Text { text: "a" }`
- **THEN** 结果为 `{"part_type":"text","text":"a"}`

#### Scenario: Tool use block serialization
- **WHEN** 序列化 `MessageBlock::ToolUse { id: "call-1", name: "Read", input: {} }`
- **THEN** 结果的 `part_type` 为 `tool_use`，`id` 为 `call-1`，`name` 为 `Read`

### Requirement: Attachment and extension are top-level message types

`Message::Attachment` SHALL 携带 `AttachmentMessage`，它由消息头和 `subtype: String`、`content: Value`、`part_kind: Option<PartKind>` 组成：`subtype` 标注提供方类型，`content` 是提供方给出的元数据，`part_kind` 是这条消息在界面上显示的片段类型。`Message::Extension` 的消息体形态与它相同。`MessageBlock` SHALL 不再包含附件和扩展变体。

#### Scenario: Attachment message carries subtype and content
- **WHEN** 构造 `Message::Attachment`，`subtype` 为 `steer`，`content` 为字符串 `用户插队输入的正文`
- **THEN** `provider()` 返回的 `subtype` 为 `steer`，`content` 为该字符串

### Requirement: Attachment metadata is stored once

提供方收集附件时产出的 SHALL 就是 `AttachmentMessage`，由提供方自己构造；契约 SHALL 不再提供独立的收集期附件结构。context-attachments SHALL 在附件消息通过注入决策后原样写入会话，`is_mute` 在消息头里，界面片段类型在 `part_kind` 里；消息头里空着的 `id`、`uuid`、`timestamp` SHALL 由会话服务在写入时补全。给模型的消息和给界面的 part SHALL 不写入会话。契约 SHALL 以字符串常量给出内置的提供方类型，SHALL 不再提供附件类型的枚举。

收集到的附件 SHALL 都写入会话消息列表，不论它是在生命周期的收集时机还是在请求组装时收集到的。同一附件是否只写入一次 SHALL 由提供方自己控制，context 不做去重。静态附件段 SHALL 只进入本次请求，排在会话消息之前，不写入会话。

#### Scenario: Steer is persisted as metadata
- **WHEN** 运行中收到一条插队输入 `继续`，并且它通过了注入决策
- **THEN** 会话视图里新增一条 `Message::Attachment`，`subtype` 为 `steer`，`content` 为 `继续`

#### Scenario: Attachments collected at request assembly are written to the session
- **WHEN** 请求组装时收集到一条附件
- **THEN** 会话消息列表的末尾新增这条附件消息，随后的消息视图和模型请求里都有它

#### Scenario: Reading a revision does not collect attachments
- **WHEN** 请求组装读取的是指定的消息修订
- **THEN** 不发起收集，也不往会话里写入附件

#### Scenario: Attachment without a serializer is not sent to the model
- **WHEN** 会话里有一条附件消息，没有为它的 `subtype` 登记序列化服务
- **THEN** 组装请求得到的模型消息里没有这条附件

### Requirement: Attachment serializers are registered on context-attachments

`ContextAttachmentsApi` SHALL 提供 `register_attachment_serialize_service(subtype, service)` 和 `serialize_attachment(session_id, attachment)`，后者接收整条 `AttachmentMessage`，返回 `Result<AdapterMessage, SessionError>`。`AttachmentSerializeService` SHALL 提供 `serialize_attachment(attachment)`，同样接收整条 `AttachmentMessage`，把它转成给模型的消息；转换不了时返回 `Err`，这条附件不发给模型。`ContextAttachmentsApi::serialize_attachment` SHALL 先查缓存，缓存没有时调用该 `subtype` 已登记的序列化服务并缓存结果；没有登记服务时 SHALL 返回 `Err(SessionError::InvalidInput)`，不缓存，也不对内容做内置转换。只存在于本次请求里、没有 `uuid` 的附件消息 SHALL 不进缓存，每条按自己的内容转换。同一提供方类型重复登记时 SHALL 返回 `SessionError::InvalidInput`，已登记的服务保持不变。自留项（`date_change`、`token_usage`、`output_token_usage`）的序列化服务 SHALL 由 context-attachments 经同一个登记接口登记，SHALL 不在创建服务时预置。

#### Scenario: Registered serializer provides the model message
- **WHEN** 为 `subtype` 为 `team` 的附件登记了序列化服务，并对 `content` 为对象 `{ "team": "a" }` 的附件消息调用 `serialize_attachment`
- **THEN** 返回值等于该序列化服务对这条附件消息调用 `serialize_attachment` 的结果

#### Scenario: Unregistered string content is not converted
- **WHEN** 没有为 `steer` 登记序列化服务，并对 `content` 为字符串 `你好` 的附件消息调用 `serialize_attachment`
- **THEN** 返回 `Err(SessionError::InvalidInput)`，结果不进缓存

#### Scenario: Request-level attachments do not share a cache entry
- **WHEN** 同一会话的请求里有两条没有 `uuid`、`content` 不同的附件消息，提供方类型已登记序列化服务
- **THEN** 两条各自按自己的内容转换，缓存里没有它们的条目

#### Scenario: Duplicate registration is refused
- **WHEN** 同一提供方类型第二次登记序列化服务
- **THEN** 返回 `SessionError::InvalidInput`，`serialize_attachment` 使用的仍是第一次登记的服务

#### Scenario: Serializer result is cached per session and message
- **WHEN** 同一会话里同一条附件消息被转换两次，期间该消息仍在会话视图中
- **THEN** 序列化服务只被调用 1 次

### Requirement: Contract carries no implementation

契约仓 SHALL 只包含数据定义和接口签名，不包含函数体：没有构造函数，没有按变体读取消息的方法，没有手写的序列化实现，trait 方法没有默认实现。`ContextAttachmentsApi`、`AttachmentSerializeService` 和静态附件段的生成函数 SHALL 都返回 `Result`。构造和读取消息、转录条目的方法（构造消息与条目、按变体读取消息、条目的磁盘判别、用量换算、片段类型在接口协议里的取值）SHALL 由 Core 以扩展 trait 的形式提供，使用方引入后调用。

#### Scenario: Collecting without a default implementation
- **WHEN** 一个类型实现 `ContextAttachmentsApi` 但没有实现 `collect_attachments`
- **THEN** 编译失败

#### Scenario: Reading a message by variant
- **WHEN** 引入 Core 提供的 `MessageExt`，对一条 `Message::User` 调用 `head` 和 `blocks`
- **THEN** 得到它的消息头和内容块；对 `Message::Attachment` 调用 `blocks` 得到空切片，调用 `provider` 得到附件消息

#### Scenario: Cache is pruned and cleared
- **WHEN** 组装请求时某条已缓存的附件消息已经不在会话视图中
- **THEN** 它的缓存条目被删除
- **WHEN** 该会话关闭
- **THEN** 该会话没有任何缓存条目

### Requirement: Interface parts follow a fixed rule

消息接口和实时推送遇到附件消息或扩展消息时，SHALL 按固定规则得到它的 part：消息没有片段类型时这条消息 SHALL 不出现在接口里；元数据是对象时，对象的字段就是 part 的字段；元数据是字符串且片段类型为 `Text` 或 `Reasoning` 时，part 的文本就是这段字符串；`id`、`sessionID`、`messageID`、`type` 由接口规则补齐。拼出的 part 不是接口协议里合法的 part 时 SHALL 被丢弃。界面片段的类型 SHALL 与消息接口返回的 part 类型一一对应。

#### Scenario: Text attachment becomes one text part
- **WHEN** 会话里有一条片段类型为 `Text`、`content` 为字符串 `先看这个` 的附件消息
- **THEN** 消息接口里这条消息是一条 user 消息，带有 1 个文本 part，part 的 `type` 为 `text`，`text` 为 `先看这个`

#### Scenario: Attachment without a part kind is hidden
- **WHEN** 会话里有一条没有片段类型的附件消息
- **THEN** 消息接口的返回里没有这条消息

#### Scenario: Content that does not fit the part kind is dropped
- **WHEN** 会话里有一条片段类型为 `File`、`content` 为字符串 `a.txt` 的附件消息
- **THEN** 消息接口的返回里没有这条消息

### Requirement: Muted messages are hidden from the message endpoint

`is_mute` 为真的消息 SHALL 不让上层感知：会话服务 SHALL 不发布它的 `message/created` 与 `message/removed`，消息接口 SHALL 不返回它。消息本身 SHALL 照常留在会话消息列表里，组装模型请求时 SHALL 照常读取它。

#### Scenario: Muted message is not listed
- **WHEN** 会话里有两条普通消息，中间夹着一条 `is_mute` 为真的消息
- **THEN** 消息接口返回这两条普通消息，返回里没有静音消息和它的内容

#### Scenario: Muted attachment still reaches the model
- **WHEN** 会话里有一条 `is_mute` 为真的附件消息，并且为它的 `subtype` 登记了序列化服务
- **THEN** 组装请求得到的模型消息里有这条附件

### Requirement: Transcript entries mirror session messages

转录契约的消息条目 SHALL 是按顶层 `type` 区分的枚举，变体为 `System`、`User`、`Assistant`、`Tool`、`Attachment`、`Extension`。会话消息条目的 `message` SHALL 是有类型的结构，包含 `id`、`content`、`modelResponseId`、`usage`、`synthesized`、`isApiError`、`stopReason`，SHALL 不包含 `role`；`message.content` 里的内容块按 `part_type` 判别。附件条目和扩展条目 SHALL 把 `subtype`、`content` 和消息标识 `messageId` 写在条目顶层，消息带有界面片段类型时 SHALL 把它写在条目顶层的 `partKind`。会话的 init 记录 SHALL 写成 `type` 为 `system`、`subtype` 为 `init` 的独立条目，工作目录等字段直接放在条目顶层；磁盘判别 SHALL 把 `("system", Some("init"))` 识别为 `SessionInit`，把 `tool` 和 `extension` 识别为消息条目。会话消息的来源细分 SHALL 写在条目顶层的 `subtype`；system 消息的来源细分 SHALL 不使用 `init`、两个边界和 `v2op` 这几个保留值。会话插件读取转录时 SHALL 按条目顶层的 `type` 和 `subtype` 判断，SHALL 不再读取 `message.role`；读取内容块时，块里没有 `part_type` 而带 `type` 的 SHALL 按 `type` 解析；`type` 为 `system`、`isMeta` 为真、`message.subtype` 为 `init` 的升级前记录 SHALL 读作 init 记录，会话上下文取 `message` 里的同名字段。

#### Scenario: Attachment entry on disk
- **WHEN** 把 `subtype` 为 `steer`、`content` 为字符串 `继续` 的附件消息编码为转录条目
- **THEN** 条目的 `type` 为 `attachment`，`subtype` 为 `steer`，`content` 为 `继续`，没有 `message` 字段

#### Scenario: Part kind survives a restart
- **WHEN** 把一条带有界面片段类型的附件消息写入会话，重启后打开会话并读取消息接口
- **THEN** 这条消息在接口里仍然显示为对应类型的 part

#### Scenario: Tool result entry on disk
- **WHEN** 把一条工具结果消息编码为转录条目
- **THEN** 条目的 `type` 为 `tool`，`message` 里没有 `role`

#### Scenario: Compact boundary entry on disk
- **WHEN** 把一条压缩边界消息编码为转录条目
- **THEN** 条目的 `type` 为 `system`，`subtype` 为 `compact_boundary`

#### Scenario: Init entry on disk
- **WHEN** 构造会话的 init 记录
- **THEN** 条目的 `type` 为 `system`，`subtype` 为 `init`，没有 `message` 字段；读取后得到的工作目录和权限模式与构造时一致

#### Scenario: Every message variant round-trips
- **WHEN** 把八种变体的会话消息分别编码为转录条目再还原
- **THEN** 还原得到的变体、消息头和内容与编码前相同

#### Scenario: Unknown part types are skipped
- **WHEN** 读取一个 `message.content` 为 `[{"part_type":"text","text":"a"},{"part_type":"future","x":1}]` 的条目
- **THEN** 还原出的消息只有 1 个文本块

#### Scenario: Content blocks written before this change are read
- **WHEN** 读取一个 `message.content` 为 `[{"type":"text","text":"a"}]` 的条目
- **THEN** 还原出的消息有 1 个文本块，内容为 `a`

#### Scenario: Init record written before this change is read
- **WHEN** 读取一个 `type` 为 `system`、`isMeta` 为 `true`、没有顶层 `subtype`、`message.subtype` 为 `init` 且 `message.cwd` 为 `/w` 的条目
- **THEN** 它被识别为 init 记录，读出的工作目录为 `/w`，不作为消息进入会话视图

#### Scenario: Attachment keeps its message id
- **WHEN** 把一条消息标识为 `msg-2` 的附件消息写入会话，重启后打开会话
- **THEN** 盘上的附件条目顶层 `messageId` 为 `msg-2`，重启后这条附件的消息标识仍是 `msg-2`

#### Scenario: System message keeps its subtype
- **WHEN** 把一条来源细分为 `hook_result` 的 system 消息编码为转录条目再还原
- **THEN** 条目顶层的 `subtype` 为 `hook_result`，还原后的消息仍带着这个来源细分
