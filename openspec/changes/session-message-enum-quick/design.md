## Context

需求见 `proposal.md`。本 change 同时修改契约仓和 CodeAgentCore，契约先行，CodeAgentCore 跟随新结构调整。

### 现状要点

- 会话 `Message` 是平铺结构（`role`、`kind`、`content` 及若干可选字段），见契约仓 `crates/context-management-contracts/src/session/session/types.rs` 的 `Message`；附件和扩展是 `MessageBlock` 的两个变体。
- 附件的处理链路在 `crates/core/plugins/context-management/session-management/src/codeagent/context_attachments/mod.rs`：收集后由 `attachment_message` 按 `AttachmentType` 调用序列化服务生成消息，再写入会话。注册了服务的附件落盘为 `type=user` 加 `subtype=attachment`，没有服务的字符串附件由内置规则落盘为 `type=attachment` 加顶层 `attachment`。
- 会话消息与转录条目的互转在 `src/codeagent/session/codec.rs`：写入用 `message_entry`，读取用 `project`（按原始 JSON 的 `type`、`subtype`、`message.role` 判断）。`block_value` 同时用于转录写入和对外通知。
- 会话的 init 记录现在是一条 `type=system`、`is_meta=true` 的消息条目，`message` 里放工作目录、权限模式等字段，不是内容块。
- v2 操作记录是 `type=system`、`subtype=v2op` 的消息条目，没有 `message`。
- 请求组装把会话消息转成模型消息的入口是 `src/codeagent/context/request.rs` 的 `adapter_messages`。

### 横切约定

策略: 自主设计
参考源: 无；行为依据是本 change 的规格和对话中确认的设计。

- 契约仓的改动在 worktree `D:\Files\CodeAgentContracts-worktrees\session-message-enum\CodeAgentContracts`（分支 `feat/session-message-enum`），改动已合入契约 master（CodeAgentContracts!68，提交 `0381a00d`）。
- CodeAgentCore 的改动在 worktree `.agents/worktrees/session-message-enum`（分支 `session-message-enum`）。`Cargo.lock` 把全部契约包指向契约分支的提交；本机联调通过进程级的 git `url.<本地路径>.insteadOf` 配置把契约仓库地址重定向到契约 worktree，不修改任何清单。
- 不修改 Cordis 的实现，不绕过 `InjectSpec`；业务调用使用 `get` 返回的 `ServiceRef` 和 `call`。
- 不修改 core-wire 的线上类型。附件在接口上表现为 user 消息，它的 part 由消息上的片段类型和元数据按固定规则得到，形状用 core-wire 的 `Part` 校验。
- 旧转录只做读取兼容，不做迁移：升级前写出的会话消息（内容块以 `type` 判别）和 init 记录（`isMeta` 为真、会话上下文在 `message` 里）照常读取，读出的消息与按新格式写入的一样；旧转录里 `type=attachment` 的附件条目、信封形态的附件、内容块里的附件块和扩展块不再识别。
- 测试放在各 crate 的 `tests/` 目录；数字字面量带类型后缀；提交前执行 rustfmt、rustdoc 和 clippy 检查。
- 修改范围：用户已授权修改 agent-runtime、agent-coordination、extension-context、hook-management 及其测试，限定为只改消息的构造和读取（消息格式），以及为本域的附件登记序列化服务，不改这些域的其他流程代码。
- `is_mute` 的消息不让上层感知：会话服务不发布它的消息事件，消息接口也不返回它；消息本身照常留在会话消息列表里，组装模型请求时照常读取。

### 知识路由

tags: []
routed_skills: []

本机没有安装 RustBot pack（`tools/rustbot-pack/dispatch`）和 `rb-knowledge-routing`，本次不做知识路由。

## Goals / Non-Goals

**Goals:**

- 会话 `Message` 成为按 `type` 区分的枚举，附件和扩展是顶层类型。
- 附件只保存一份元数据；给模型的消息和给界面的 part 都由元数据派生，不落盘。
- 转录条目和会话消息一一对应：条目顶层 `type` 区分消息类别，`subtype` 标注提供方，内容块用 `part_type` 判别。
- 给模型的消息与给界面的 part 是两件事，分开处理：前者由提供方登记序列化服务并缓存结果，后者按固定规则得到、不需要登记。
- 收集到的附件都写入会话消息列表，包括请求组装时收集到的附件；发给模型的转换入口留在契约里。

**Non-Goals:**

- 不迁移旧转录；只为会话消息和 init 记录保留读取兼容（见横切约定）。
- 不限制每次请求需要转换的附件数量；自留项每轮追加一条，数量随会话长度增长，这次不处理。
- 不修改 core-wire，不生成或修改 SDK 的公开类型。
- 不在 context 里为组装期收集到的附件做去重；是否只写一次由各提供方自己控制。
- 不实现随锁文件带入的契约新接口的业务行为：工具清单按请求模型延迟加载、父会话断言下打开会话的精确定位，由各自的 Core 改动落地；本变更只跟随接口做机械适配（见「契约仓基线」）。

## Decisions

### D1 会话消息按类型建模

`Message` 改为枚举，变体就是消息的 `type`。每条消息都有的信息放在消息头 `MessageHead`，字段与现在 `Message` 的公共字段相同。

```rust
#[derive(Clone, Debug)]
pub enum Message {
    System(ConversationMessage),
    User(ConversationMessage),
    Assistant(ConversationMessage),
    Tool(ConversationMessage),
    Attachment(AttachmentMessage),
    Extension(ExtensionMessage),
    CompactBoundary(BoundaryMessage),
    RevertBoundary(BoundaryMessage),
}

#[derive(Clone, Debug)]
pub struct MessageHead {
    pub id: MessageId,
    pub uuid: String,
    pub timestamp: String,
    pub is_persist: bool,
    pub is_mute: bool,
    pub meta: BTreeMap<String, Value>,
}

#[derive(Clone, Debug)]
pub struct ConversationMessage {
    pub head: MessageHead,
    /// 来源的细分，例如 command、hook_result；普通输入和回复没有。
    pub subtype: Option<String>,
    pub content: Vec<MessageBlock>,
    pub model_response_id: Option<String>,
    pub usage: Option<NormalizedTokenUsage>,
    pub synthesized: bool,
    pub is_api_error: bool,
    pub stop_reason: Option<String>,
}

#[derive(Clone, Debug)]
pub struct AttachmentMessage {
    pub head: MessageHead,
    /// 提供方类型。
    pub subtype: String,
    /// 提供方给出的元数据；内容是字符串时表示纯文本。
    pub content: Value,
    /// 在界面上显示的片段类型；为 `None` 时不出现在界面上。
    pub part_kind: Option<PartKind>,
}

/// 扩展消息的内容：与附件消息的结构相同。
pub type ExtensionMessage = AttachmentMessage;

#[derive(Clone, Debug)]
pub struct BoundaryMessage {
    pub head: MessageHead,
}
```

- 删除 `MessageRole` 和 `MessageKind`。原来的 `role: Tool` 对应 `Tool` 变体，`kind: Attachment` 对应 `Attachment` 变体，`Command` 和 `HookResult` 对应会话消息的 `subtype`，两个边界对应两个边界变体。
- 读取消息的方法放在 Core：`MessageExt` 提供访问消息头的 `head`、`head_mut`，以及按变体取内容的 `conversation`、`conversation_mut`、`provider` 和 `blocks`。`blocks` 对非会话消息返回空切片。
- 现在的 `role` 和 `kind` 判断改为匹配变体，不再提供按角色取值的派生方法。
- 契约仓只放数据定义和接口签名，没有任何函数体：消息类型没有构造函数，没有手写的 `Default` 实现，没有按变体取值的方法，序列化全部由派生得到。
- 构造和读取消息的便捷方法放在 Core 的 `crates/core/contracts/context-management-contracts` 里，以扩展 trait 的形式提供，使用方引入后按 `AttachmentMessage::text(..)`、`message.head()` 的形式调用：
  - `MessageHeadExt::new`：写入转录、不静音的消息头；
  - `ConversationMessageExt::new(content)`、`BoundaryMessageExt::new`；
  - `AttachmentMessageExt`：`new(subtype, content)`、`text(subtype, text)`（界面片段类型为 `Text`）、`with_part_kind`、`with_is_mute`；
  - `MessageExt`：`head`、`head_mut`、`conversation`、`conversation_mut`、`provider`、`blocks`；
  - 转录条目的 `EntryTypeExt`（`from_disk`、`disk_tag`）、`MessagePayloadExt`、`UsagePayloadExt`、`PartKindExt`，以及 `ConversationEntryInputExt`、`SystemEntryInputExt`、`ProviderEntryInputExt`、`SessionInitEntryInputExt` 的 `new`。
  契约里声明的 trait 不能在 Core 里给契约的类型实现，所以这些 trait 的声明和实现都在 Core；三个提供方所在的插件都已经依赖这个 crate。

### D2 内容块按 `part_type` 判别

```rust
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "part_type", rename_all = "snake_case")]
pub enum MessageBlock {
    Text { text: String },
    Thinking { thinking: String },
    ToolUse { id: ToolUseId, name: String, input: Value },
    ToolResult { tool_use_id: ToolUseId, content: Value, #[serde(default)] is_error: bool },
    Image { value: Value },
    Document { value: Value },
}
```

- 去掉 `Attachment` 和 `Extension` 两个变体。
- 序列化时判别字段是 `part_type`，取值为 `text`、`thinking`、`tool_use`、`tool_result`、`image`、`document`；其余字段名和现在一致（`text`、`thinking`、`id`、`name`、`input`、`tool_use_id`、`content`、`is_error`、`value`）。
- 序列化和反序列化由派生得到，契约仓不手写实现。派生要求判别字段写进对象，所以 `Text`、`Thinking`、`Image`、`Document` 是只有一个字段的结构体变体（`Text { text }` 等），不再是元组变体。与改动前相比，落盘的内容块只有判别字段名不同（`type` 改为 `part_type`），其余字段不变。
- 会话插件读取内容块时同时接受两种判别字段：块里没有 `part_type` 而带 `type` 时按 `type` 解析，所以升级前写出的会话消息仍能读回。
- 反序列化遇到无法识别的 `part_type` 或字段不全的块时失败，由调用方跳过该块，不再有兜底类型。
- 对外通知继续使用 `block_value`，块里的判别字段仍是 `type`，和 core-wire 的 `Part` 一致。`block_value` 去掉附件和扩展两个分支。

### D3 附件只存一份元数据，其余数据按需派生

| 数据 | 来源 | 是否落盘 |
|---|---|---|
| 元数据 `content` 与界面片段类型 `part_kind` | 提供方构造附件消息时给出 | 落盘，是唯一的一份；`part_kind` 写在条目顶层的 `partKind`，没有时不写 |
| 给模型的消息 | 提供方在 context-attachments 上登记的序列化服务，从附件消息转换得到（D4） | 不落盘；转换结果缓存在内存里 |
| 给界面的 part | `part_kind` 与 `content` 按固定规则得到（D5） | 不落盘，不缓存，不需要登记 |

- 提供方收集附件时产出的就是 `AttachmentMessage`，不再有单独的收集期附件结构；`is_mute` 在它的消息头里。删除 `AttachmentType` 枚举，内置的提供方类型在契约里定义为字符串常量：`steer`、`date_change`、`output_token_usage`、`token_usage`、`team_context`、`teammate_mailbox`、`teammate_heartbeat_status`、`skill_listing`。提供方用 `AttachmentMessage::text(subtype, text)` 构造内容为文本、界面片段类型为 `Text` 的附件消息。
- 运行时自己产生的附件（任务通知）用 `with_is_mute(true)` 构造：它照常落盘、留在会话视图里，但会话服务不发布它的消息事件，与 `is_mute` 原有的语义一致。
- 附件消息通过注入决策后原样写入会话，没有「附件转消息」这一步；消息头里空着的 `id`、`uuid`、`timestamp` 由会话服务在写入时补全。`SessionWriteError` 只在 Core 的写入路径里使用，从契约仓移到 session-management。
- 收集到的附件都写入会话消息列表，不论是在生命周期的收集时机收集到的，还是在请求组装时收集到的。请求组装读取最新修订时的顺序是：先发起组装期收集，把收集到的附件用 `append_message` 追加到会话，再读取写入后的消息视图。同一附件是否只写入一次由提供方自己控制（例如看到会话里已有自己的附件时不再产出），context 不做去重。读取指定修订是精确快照，不发起收集。
- 只有静态附件段和钩子追加的附件是请求级内容：它们同样是 `Message::Attachment`，排在会话消息之前，只进入本次请求的消息列表，不写入会话。它们没有 `uuid`，转换结果不进缓存（见 D4）。
- 恢复会话后的去重判断改为：当前视图里是否已有相同 `subtype` 和相同 `content` 的附件消息。

### D4 给模型的消息：序列化服务登记在 context-attachments 上

```rust
pub trait AttachmentSerializeService {
    /// 给模型的消息；返回 `Err` 表示这条附件不发给模型。
    fn serialize_attachment(
        &self,
        attachment: &AttachmentMessage,
    ) -> Result<AdapterMessage, SessionError>;
}
```

`ContextAttachmentsApi` 的方法都返回 `Result`，都没有默认实现：

- `register_attachment_serialize_service(subtype, service)`：按提供方类型字符串登记序列化服务。登记表保存在 context-attachments 服务里；同一类型重复登记返回 `SessionError::InvalidInput`，已经登记的服务不被替换；没有注销接口。
- `serialize_attachment(session_id, attachment) -> Result<AdapterMessage, SessionError>`：请求组装遇到附件消息和扩展消息时调用的入口，接收整条附件消息。先查缓存；缓存没有时按附件消息的 `subtype` 找到已登记的服务并调用它的 `serialize_attachment`，把成功的结果写入缓存。没有登记的服务时返回 `Err(SessionError::InvalidInput)`，不对内容做内置转换。
- `collect_attachments(payload) -> Result<Vec<AttachmentMessage>, SessionError>`：分发一次收集，返回注入决策后的附件消息，不写会话。
- `static_attachments(context) -> Result<Vec<AttachmentMessage>, SessionError>`：组装请求级的静态附件段；静态段的生成函数同样返回 `Result`，某一段求值失败时跳过这一段，其余段照常返回。

- 缓存：context-attachments 为每个会话维护「消息 uuid 到模型消息」的映射，只缓存转换成功的结果。没有登记服务或转换失败的附件不缓存，之后登记的服务对这条消息生效；没有 `uuid` 的附件消息只存在于本次请求里，不进缓存，每条按自己的内容转换。每次组装请求时删除当前视图里已经不存在的 uuid；会话关闭时清空该会话的映射。
- 请求组装时，context 单元对 `Attachment` 和 `Extension` 消息调用 `serialize_attachment`；取不到 context-attachments 服务时，附件不发给模型。
- 登记方是各附件的提供方，登记发生在各自的插件启动时，都经同一个登记接口：
  - context-attachments 为三个自留项（`date_change`、`token_usage`、`output_token_usage`）各登记一个序列化服务；新建的服务不预置任何序列化服务；
  - agent-runtime 为 `steer` 登记；
  - agent-coordination 为 `team_context`、`teammate_mailbox`、`teammate_heartbeat_status` 登记；
  - extension-context 为 `skill_listing` 登记。
- 自留项的产出和其他提供方走同一条路：context-attachments 订阅 `context/attachments` 收集事件，在其余订阅方累加完之后把自己的附件追加到结果里，所以自留项排在动态收集的附件之后。自留项只在生命周期的三个收集时机产出，组装期收集不产出。
- 内容是文本的附件使用同一种序列化服务：字符串正文作为一条角色为 `User` 的文本消息，空串或非字符串内容返回 `Err(SessionError::InvalidInput)`。团队的三种附件在收集时就把载荷渲染成文本，附件只保存这段文本。
- 契约没有注销接口，插件的新一代 `apply` 会再次登记同一类型：各提供方把重复登记的 `InvalidInput` 按幂等处理，保留第一次登记的服务。

### D5 给界面的 part：按固定规则得到

界面一侧的 part 类型是固定的，所以不登记、不缓存，由附件消息上的 `part_kind` 和 `content` 直接得到：

- `PartKind` 定义在转录契约里，由会话契约再导出，取值与消息接口返回的 part 类型一一对应：`text`、`subtask`、`reasoning`、`file`、`tool`、`step-start`、`step-finish`、`snapshot`、`patch`、`agent`、`retry`、`compaction`。
- 消息接口和实时推送遇到附件消息或扩展消息时，按下面的规则得到它唯一的一条 part：
  - 消息没有 `part_kind`：这条消息不出现在接口里；
  - `content` 是对象：对象的字段就是 part 的字段；
  - `content` 是字符串且 `part_kind` 为 `Text` 或 `Reasoning`：part 的文本就是这段字符串；
  - 其他组合：不出现在接口里。
- `id`、`sessionID`、`messageID`、`type` 由接口规则补齐（`id` 为「消息标识加序号」，`type` 为 `part_kind`），`content` 里的同名字段以补齐的值为准。
- 拼出的 part 必须能按 core-wire 的 `Part` 反序列化，否则这条消息不出现在接口里。附件的原始 `content` 不出现在接口返回中。
- 提供方在收集附件时用 `part_kind` 声明这条附件在界面上显示成什么；它随附件消息写入转录条目顶层的 `partKind`，重启后不需要任何登记就能照常显示。
- `is_mute` 为真的消息不让上层感知：消息接口跳过它，它的内容不出现在返回里。会话服务的消息读取不做过滤，因为组装模型请求要读取它；实时推送一侧本来就靠不发布 `message/created` 达到同样的效果。

### D6 转录条目与会话消息一一对应

- 条目顶层的 `type` 取值增加 `tool` 和 `extension`。
- `TranscriptMessage` 和 `TranscriptMessageInput` 改为按 `type` 区分的枚举，变体为 `System`、`User`、`Assistant`、`Tool`、`Attachment`、`Extension`，各类的载荷如下：
  - 会话消息（system、user、assistant、tool）：`message` 是有类型的结构，包含 `id`、`content`、`modelResponseId`、`usage`、`synthesized`、`isApiError`、`stopReason`，不再包含 `role`。`usage` 的四个字段在转录里保持驼峰写法。`System` 的 `message` 可以为空，供 v2 操作记录使用。
  - 附件和扩展：顶层 `subtype` 是提供方类型，顶层 `content` 是元数据，顶层 `messageId` 是消息标识，带有界面片段类型时顶层再加 `partKind`，原来的 `attachment` 字段不再使用。消息标识随条目落盘，恢复时沿用，不按位置重新编号，客户端在重启前拿到的 `messageID` 仍指向同一条附件，以它为锚点分叉也能命中。
- 链信息和扩展元数据仍然平铺在条目顶层，字段名不变。
- 会话的 init 记录改为独立条目：`type` 为 `system`，`subtype` 为 `init`，工作目录、权限模式、工作区、父会话和版本直接放在条目顶层。`Entry`、`EntryInput` 增加对应的变体，`EntryType` 增加 `SessionInit`，磁盘判别增加 `("system", Some("init"))`。
- 两个边界在转录里仍写成 `type` 为 `system`、`subtype` 为 `compact_boundary` 或 `revert_boundary` 的条目，`message` 只带消息标识，内容为空。
- 会话消息的 `subtype`（`command`、`hook_result`）仍写在条目顶层的 `subtype`。system 消息的来源细分同样写在顶层 `subtype`，但 `init`、两个边界和 `v2op` 是保留值，不作为来源细分写入。
- 升级前写出的 init 记录（`type` 为 `system`、`isMeta` 为真、没有顶层 `subtype`、会话上下文在 `message` 里且 `message.subtype` 为 `init`）读作 init 记录：会话上下文取 `message` 里的同名字段，它同样不进入分叉基线和消息视图。
- 会话插件读取转录时按条目顶层的 `type` 和 `subtype` 判断，不再读取 `message.role`；条目顶层除结构字段（类别标签、链信息、消息体、init 记录的身份字段、`partKind`、`messageId`）以外的非空字段都收回消息头的扩展元数据。
- 消息头的扩展元数据与转录条目的标志字段（`MessageFlags`）同名时，以元数据的值为准：契约的条目输入结构把 `meta` 排在 `flags` 之后。
- 转录重放时 init 条目始终排在最前，不参与消息编辑；会话插件读取 init 记录时只读第一条。

### D7 落盘示例

user 消息：

```json
{ "type": "user", "uuid": "…", "parentUuid": "…", "timestamp": "…",
  "message": { "id": "msg-3", "content": [ { "part_type": "text", "text": "帮我看看这个文件" } ] } }
```

附件消息：

```json
{ "type": "attachment", "subtype": "steer", "content": "用户插队输入的正文", "partKind": "text", "messageId": "msg-4",
  "uuid": "…", "parentUuid": "…", "timestamp": "…" }
```

init 记录：

```json
{ "type": "system", "subtype": "init", "cwd": "…", "permissionMode": "default",
  "workspaceId": null, "parentSessionId": null, "version": "…" }
```

### 文件结构

契约仓（路径相对 `crates/context-management-contracts/`）：

| 文件 | 职责 | 依据 | 归属任务 |
|---|---|---|---|
| `src/session/session/types.rs` | `Message` 枚举、消息头、`AttachmentMessage`（带 `part_kind`）、`MessageBlock` 及其派生的序列化；没有构造函数、按变体取值的方法和 `Default` 实现 | `specs/session-message-enum/spec.md:7-38` | 1.2 |
| `src/context/context-attachments/types.rs` | 删除收集期附件结构，只保留内置提供方类型常量、静态段的上下文和句柄 | 同上 `:39-50` | 1.2 |
| `src/context/context-attachments/api.rs`、`events.rs` | 序列化服务接收整条附件消息并返回 `Result`；接口都返回 `Result`，没有默认实现；收集事件的累加器是 `AttachmentMessage` | 同上 `:51-84`、`:85-98` | 1.2 |
| `src/context/context/events.rs`、`context-token-meter/api.rs`、`service/context-attachments/events.rs` | 钩子追加的附件、按类型估算的附件、收集事件的返回值改为 `AttachmentMessage` | 同上 `:39-50` | 1.2 |
| `src/transcript/transcript/types.rs` | 消息条目枚举、init 条目、`PartKind` 与 `partKind`；只保留数据定义，条目的构造函数、磁盘判别、用量换算和片段类型取值移到 Core | 同上 `:93-135` | 1.2 |
| `src/pending_deps.rs` | `ToolUseId` 支持序列化 | 同上 `:19-30` | 1.2 |
| `tests/message_shape.rs`（新增） | 消息形状、转录条目形状、往返、片段类型与接口 part 类型对应；只用结构体字面量和序列化 | 同上 `:7-135` | 1.1 |

Core 的契约聚合层（路径相对 `crates/core/contracts/context-management-contracts/`）：

| 文件 | 职责 | 依据 | 归属任务 |
|---|---|---|---|
| `src/session/message_ext.rs`（新增） | 构造消息的扩展 trait（消息头、会话消息、附件消息、边界消息）和按变体读取消息的 `MessageExt` | 同上 `:7-50` | 1.12 |
| `src/transcript/transcript_ext.rs`（新增） | 构造转录条目的扩展 trait、条目的磁盘判别、用量换算、片段类型在接口协议里的取值 | 同上 `:93-135` | 1.12 |
| `tests/message_ext.rs`、`tests/transcript_ext.rs`（新增） | 构造出来的消息默认写入转录；附件消息可以带静音标记和界面片段类型；按变体读取消息；磁盘标签往返；构造出来的条目与字面量的序列化结果相同；用量往返 | 同上 `:7-50`、`:93-135` | 1.12 |

CodeAgentCore（路径相对 `crates/core/plugins/context-management/session-management/`，另注明的除外）：

| 文件 | 职责 | 依据 | 归属任务 |
|---|---|---|---|
| `src/codeagent/session/codec.rs` | 按 `Message` 变体编码转录条目（含 `partKind`）；按顶层 `type`、`subtype` 还原；init 记录的读写 | 同上 `:93-135` | 1.4 |
| `src/codeagent/session/message_api.rs`、`message_log.rs`、`registry.rs` | 通过消息头访问公共字段 | 同上 `:7-38` | 1.4 |
| `src/codeagent/session/view.rs`（新增） | 附件消息到接口 part 的固定规则，消息接口和实时推送共用 | 同上 `:77-92` | 1.4 |
| `src/plugin/codeagent/session_http.rs` | 消息接口使用 `view` 的映射；跳过 `is_mute` 为真的消息 | 同上 `:77-107` | 1.4 |
| `src/codeagent/context_attachments/mod.rs`、`self_retained.rs`、`injection.rs`、`static_sections.rs`、`src/plugin/codeagent/context_attachments.rs` | 收集到的附件消息原样写入会话；序列化服务登记表、`serialize_attachment` 与缓存；自留项各有一个序列化服务，启动时经登记接口登记，产出走收集事件；`SessionWriteError` 从契约仓移到这里 | 同上 `:39-98` | 1.5 |
| `src/codeagent/context/request.rs`、`hooks.rs`、`usage.rs` | 请求组装按变体转换，附件经 `serialize_attachment` 进入模型消息，转换失败的附件不进入请求；组装期收集到的附件写入会话，静态段只前置到请求 | 同上 `:43-81` | 1.5 |
| `src/codeagent/context_token_meter/context_token_meter.rs`、`stats.rs` | 按变体统计，附件元数据按字符串或 JSON 估算 | 同上 `:7-38` | 1.5 |
| `src/codeagent/context_recap/context_recap.rs`、`context_prompt_suggestion/context_prompt_suggestion.rs`、`session_meta_title/session_meta_title.rs` | 按变体筛选参与统计的消息 | 同上 `:7-38` | 1.5 |
| `src/codeagent/transcript_jsonl/format.rs`、`replay.rs` | 识别 init 条目和新的条目 `type` | 同上 `:93-135` | 1.5 |
| `src/plugin/codeagent/context_http.rs` | 附件明细接口改为读取附件消息 | 同上 `:39-50` | 1.5 |
| `tests/unit/codeagent/session/codec/tests.rs` | 编解码往返、落盘形状、`partKind` 的写入与还原 | 同上 `:93-135` | 1.3 |
| `tests/session_attachment_blackbox.rs` | 附件落盘、恢复后进入模型请求 | 同上 `:39-76` | 1.3 |
| `crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/session_append_invoke.rs` | 工具结果构造成 `Message::Tool` | 同上 `:7-38` | 1.6 |
| `crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/queue/steering/listener.rs`、`serializer.rs`（替换 `codec.rs`） | 插队输入产生文本附件；为 `steer` 登记序列化服务 | 同上 `:51-76` | 1.6 |
| `crates/core/plugins/execution-and-scheduling/agent-coordination/src/team/attachments/mod.rs`、`team_context.rs`、`mailbox.rs`、`heartbeat.rs` | 团队的名册、邮箱、存活状态附件改为文本附件，并登记序列化服务 | 同上 `:39-76` | 1.6 |
| `crates/core/plugins/tools-and-extensions/extension-context/src/plugin.rs` | 技能清单改为文本附件，并登记序列化服务 | 同上 `:39-76` | 1.6 |
| `crates/core/plugins/tools-and-extensions/hook-management/src/plugin/tool_runtime.rs` | 上下文提醒消息按变体构造 | 同上 `:7-38` | 1.6 |
| `crates/core/bootstrap/src/service/context_events.rs`、`startup.rs` | 实时推送使用 `view` 的映射 | 同上 `:77-92` | 1.6 |
| `tests/plugin/attachment_view.rs`（新增） | 接口 part 按固定规则得到 | 同上 `:77-92` | 1.3 |
| `tests/codeagent_context_attachments/render_cache.rs`（新增） | 模型消息的转换、登记与缓存规则，包括请求级附件不共用缓存 | 同上 `:51-84`、`:85-98` | 1.3 |
| `tests/session_message_blackbox.rs`（新增） | 黑盒验证：真实插件栈加真实 JSONL 文件，覆盖每一种消息的落盘与重启恢复，以及分叉、回退、压缩、导出、消息端点、重启后的模型请求和端到端的一轮对话 | 同上 `:7-135` | 1.8 |
| `tests/support/loop_model.rs` | 记录型模型增加带完成分片的变体，让真实运行时把模型回复写入会话 | 同上 `:7-38` | 1.8 |
| `crates/core/bootstrap/tests/session_attachment_injection.rs`（新增） | 真实服务的黑盒验证：起 `LocalService`（全部内置插件、真实技能目录），用记录请求的回环模型跑一轮，核对技能清单、跨日通知、团队名册和成员存活状态在模型请求、会话文件、消息接口和 `/context` 查询里的表现 | `crates/core/bootstrap/tests/integration/session_fork.rs`（服务的启动与原始 HTTP 请求的写法） | 1.17 |

其余引用 `MessageRole`、`MessageKind`、`MessageBlock::Attachment`、`MessageBlock::Extension`、`AttachmentType` 或按字段读取 `Message` 的代码和测试，由编译错误定位后按同一规则调整，归入任务 1.5（context-management、bootstrap）或 1.6（其他业务域）。

## Test Design

| 依据 | 测试 | 期望值 |
|---|---|---|
| `spec.md` 会话消息按类型区分 | `crates/core/contracts/context-management-contracts/tests/message_ext.rs::message_exposes_its_head_and_body_by_variant` | `Message::User` 的 `head().id` 等于修改后的 id，`blocks()` 的长度为 1；`Message::Attachment` 的 `provider()` 返回 `subtype` 和 `content`，`blocks()` 为空，`conversation()` 为 `None`；边界消息的 `blocks()` 为空、`provider()` 为 `None` |
| `spec.md` 内容块按 part_type 判别 | 契约仓 `tests/message_shape.rs::message_block_round_trips_with_part_type`、`tool_result_without_the_error_flag_reads_as_a_success`、`unknown_part_type_fails_to_deserialize` | `Text { text: "a" }` 序列化为 `{"part_type":"text","text":"a"}`，`ToolUse` 序列化后 `part_type` 为 `tool_use`，反序列化得到原值；`tool_result` 缺少 `is_error` 时读回为 `false`；无法识别的 `part_type` 反序列化失败 |
| `spec.md` 转录条目与会话消息一一对应 | 契约仓 `tests/message_shape.rs::transcript_message_serializes_by_type` | 附件条目的 `type` 为 `attachment`、`subtype` 为 `steer`、`content` 为元数据；user 条目的 `message` 里没有 `role`，`message.content[0].part_type` 为 `text` |
| 同上 | 契约仓 `tests/message_shape.rs::transcript_message_round_trips`、`provider_entry_carries_the_part_kind` | 序列化再反序列化后变体、`subtype`、`content` 相同；带有片段类型的附件条目顶层有 `partKind`，没有片段类型时不写这个字段 |
| 同上 | 契约仓 `tests/message_shape.rs::entry_type_from_disk_knows_new_tags` | `("tool", None)` 和 `("extension", None)` 得到 `TranscriptMessage`；`("system", Some("init"))` 得到 `SessionInit` |
| `spec.md` 附件只保存一份元数据 | `crates/core/contracts/context-management-contracts/tests/message_ext.rs::attachment_can_be_muted`、`attachment_declares_the_part_it_shows_as` | 用 `with_is_mute(true)` 构造的附件消息，消息头的 `is_mute` 为真且照常写入转录；`AttachmentMessage::text` 的内容是字符串、界面片段类型为 `Text`，`new` 构造的附件消息没有界面片段类型 |
| `spec.md` 界面的 part 按固定规则得到 | 契约仓 `tests/message_shape.rs::part_kinds_are_the_part_types_of_the_message_api` | `PartKind` 的每个取值都等于 core-wire 消息接口里某一种 part 的 `type` |
| `spec.md` 转录条目与会话消息一一对应 | `tests/unit/codeagent/session/codec/tests.rs::attachment_is_stored_as_metadata_once`、`attachment_keeps_its_part_kind_on_disk`、`tool_message_is_stored_with_type_tool`、`compact_boundary_is_stored_as_a_system_entry_with_a_boundary_subtype` | 附件消息的条目 `type` 为 `attachment`、`subtype` 为提供方类型、`content` 为元数据且没有 `message`；带有片段类型的附件条目顶层 `partKind` 为 `file`，没有时不写，还原后回到消息上；工具结果的条目 `type` 为 `tool` 且 `message` 里没有 `role`；压缩边界的条目 `type` 为 `system`、`subtype` 为 `compact_boundary`，往返后消息标识不变 |
| 同上 | `tests/unit/codeagent/session/codec/tests.rs::conversation_message_round_trips_through_the_transcript_entry`、`extension_is_stored_as_its_own_type` | 消息编码后再还原，变体、消息头和内容相同；扩展消息的元数据回到消息头 |
| 同上 | `tests/unit/codeagent/session/codec/tests.rs::unreadable_parts_are_skipped_on_read` | 含未知 `part_type` 的条目还原后只保留能识别的内容块 |
| 同上 | `tests/unit/codeagent/session/codec/tests.rs::init_entry_is_a_standalone_entry_and_round_trips` | `init_entry` 的 JSON 中 `type` 为 `system`、`subtype` 为 `init`，没有 `message`；`project` 返回 `Projected::Init`，工作目录和权限模式与构造时一致 |
| 同上 | 契约仓 `tests/message_shape.rs::session_init_entry_serializes_flat_fields`、`entry_metadata_wins_over_empty_flags`；`crates/core/contracts/context-management-contracts/tests/message_ext.rs::message_head_is_persisted_and_not_muted`、`conversation_and_boundary_messages_take_a_persisted_head` | init 条目的字段平铺在顶层；`MessageHead::new()` 的 `is_persist` 为 `true`、`is_mute` 为 `false`，用 `ConversationMessage::new`、`BoundaryMessage::new`、`AttachmentMessage::new` 构造的消息都带着这样的消息头；元数据里的 `isCompactSummary` 不会被标志字段的空值覆盖 |
| `spec.md` 契约仓不带实现 | `crates/core/contracts/context-management-contracts/tests/transcript_ext.rs::entry_type_from_disk_knows_new_tags`、`disk_tags_round_trip_for_every_non_message_entry`、`part_kind_names_match_the_serialized_part_types`、`message_payload_keeps_the_content_and_defaults_the_rest`、`entry_inputs_are_built_with_the_given_parts_and_default_flags`、`usage_round_trips_between_the_transcript_and_the_meter`、`a_built_entry_serializes_as_the_same_json_as_a_literal_one` | `from_disk` 识别消息标签、init、两个边界和未知标签；每个非消息条目的磁盘标签都能判别回它自己，消息条目没有磁盘标签；`PartKind::as_str` 与它序列化后的取值相同；构造的消息内容和条目带着给定的部分，其余字段取默认值；用量在转录和计量之间往返不变；构造出来的附件条目序列化后的 `type`、`subtype`、`content` 与字面量构造的相同 |
| `spec.md` 附件只保存一份元数据 | `tests/session_attachment_blackbox.rs::an_attachment_message_is_persisted_as_a_type_attachment_entry_and_survives_a_restart` | 写入会话的是 `Message::Attachment`，`content` 等于输入正文；关闭并重新打开会话后，请求里的模型消息包含这段文本 |
| 同上 | `tests/codeagent_context_attachments/render_cache.rs::structured_content_without_a_serializer_is_not_sent_and_not_cached`、`string_content_without_a_registered_serializer_is_not_sent` | `content` 为对象或字符串、且没有登记序列化服务时，`serialize_attachment` 返回 `SessionError::InvalidInput`，不进入缓存；之后登记的序列化服务对同一条消息生效 |
| `spec.md` 序列化服务登记在 context-attachments 上 | `tests/codeagent_context_attachments/render_cache.rs::request_level_attachments_without_a_uuid_are_converted_each_time` | 两条没有 `uuid`、内容不同的附件消息各自按自己的内容转换，第三条重复第一条时结果与第一条相同；缓存里没有它们的条目 |
| `spec.md` 序列化服务登记在 context-attachments 上 | `tests/codeagent_context_attachments/render_cache.rs::the_plugins_own_text_attachments_are_sent_as_user_text` | 新建的真实 context-attachments 服务不转换 `date_change`；经登记接口登记自留项的序列化服务后，`date_change`、`token_usage`、`output_token_usage` 的文本附件作为角色为 `User` 的文本消息发给模型；再次登记被拒绝 |
| 同上 | `tests/codeagent_context_attachments/render_cache.rs::registering_the_same_subtype_twice_is_refused` | 同一提供方类型第二次登记返回 `SessionError::InvalidInput`，之后 `serialize_attachment` 使用的仍是第一次登记的服务 |
| 同上 | `tests/codeagent_context_attachments/render_cache.rs::model_message_cache_follows_session_view` | 调用序列化服务 1 次后，同一附件再次转换不再调用；视图里删除该消息并重新组装后，缓存条目被删除；会话关闭后该会话没有缓存 |
| `spec.md` 附件只保存一份元数据（组装期收集写入会话） | `tests/codeagent_context/request.rs::request_context_appends_assembled_attachments_to_the_session` | 请求组装读取最新修订时先发起组装期收集，收集到的附件成为会话消息列表末尾的一条 `Message::Attachment`；请求里依次是静态段、原有的会话消息、这条附件；载荷带上窗口、输入与输出上限 |
| 同上 | `tests/codeagent_context/request.rs::assembled_attachments_are_written_once_by_their_provider` | 连续两次组装都发起收集；提供方看到会话里已有自己的附件后不再产出，会话里只有一条组装期附件 |
| 同上 | `tests/codeagent_context/request.rs::get_request_context_at_a_revision_does_not_collect_attachments` | 读取指定修订时不发起组装期收集，会话里不新增附件 |
| 同上 | `tests/codeagent_context_attachments_loop.rs::a_real_run_collects_every_hook_point_and_injects_them_into_the_request` | 真实插件栈下一次 Run 触发四个收集时机；四个时机收集到的附件按收集顺序都写入会话，模型请求里依次是用户输入提交附件、轮次开始附件、组装期附件 |
| 同上 | `crates/core/plugins/execution-and-scheduling/agent-coordination/tests/unit/team/attachments/team_context/tests.rs::the_serializer_sends_the_roster_text_as_one_user_message`、`a_second_generation_re_registers_after_the_serializers_stay_behind` | 名册附件经登记的序列化服务变成一条角色为 `User` 的文本消息；新一代重复登记不叠加新的序列化服务，静态段仍然只登记一次 |
| 同上 | `crates/core/plugins/execution-and-scheduling/agent-runtime/tests/unit/v2/queue/steering/serializer.rs::steer_text_is_sent_to_the_model_as_user_text`、`content_without_text_is_not_sent_to_the_model` | 插队输入的文本作为一条角色为 `User` 的文本消息发给模型；没有文本的内容不发给模型 |
| 同上 | `crates/core/plugins/tools-and-extensions/extension-context/tests/plugin.rs::the_listing_is_plain_text_sent_to_the_model_as_one_user_side_text_message`、`a_second_serializer_registration_for_skill_listings_is_refused` | 技能清单附件的内容是清单文本，经登记的序列化服务作为一条用户侧文本消息发给模型；第二次登记被拒绝 |
| `spec.md` 界面的 part 按固定规则得到 | `tests/plugin/attachment_view.rs::a_text_attachment_is_listed_with_one_text_part` | 片段类型为 `Text`、内容为字符串的附件在消息接口里是一条 user 消息，带有 1 个文本 part，`id`、`sessionID`、`messageID`、`type` 由接口规则补齐，返回里没有别的字段 |
| 同上 | `tests/plugin/attachment_view.rs::an_object_attachment_carries_its_fields_into_the_part` | 片段类型为 `File`、内容为对象的附件，对象的字段成为文件 part 的字段 |
| 同上 | `tests/plugin/attachment_view.rs::attachments_without_a_usable_part_are_not_listed`、`identity_fields_in_the_content_are_replaced` | 没有片段类型、内容与片段类型不匹配的附件不出现在接口里，内容也不泄露；内容里的标识字段以接口规则补齐的值为准 |
| `spec.md` 会话消息按类型区分、转录条目与会话消息一一对应 | `tests/session_message_blackbox.rs::every_message_kind_keeps_its_shape_on_disk_and_after_a_restart` | 真实会话文件的第一条是 init 记录；九类消息各自的条目形状与 D7 一致（`type`、`part_type`、顶层 `subtype` 与元数据、附件和扩展没有 `message`），文件里没有 `role`、`kind`、`partType`；重启后视图与重启前逐条相同 |
| 同上 | `tests/session_message_blackbox.rs::a_fork_carries_every_message_kind_and_survives_a_restart`、`a_rewind_before_a_restart_stays_rewound_after_it`、`a_compacted_session_reads_boundary_then_summary_after_a_restart` | 分叉出的会话带全部消息并在重启后可读，父会话不变；回退后盘上保留原条目并多一条回退操作，重启后仍是回退后的视图；压缩在盘上是一条压缩操作，重启后视图为压缩前两条、压缩边界、摘要 |
| `spec.md` 附件只保存一份元数据、序列化服务登记在 context-attachments 上 | `tests/session_message_blackbox.rs::the_model_request_after_a_restart_follows_the_stored_messages` | 重启后的模型请求依次是用户输入、助手回复、钩子结果、工具调用和工具结果；没有登记序列化服务的附件（即使内容是字符串）与扩展消息不进入请求；之后为 `steer` 和 `file` 登记序列化服务，这两条落盘的附件按各自的转换结果进入请求 |
| 同上 | `tests/session_message_blackbox.rs::export_after_a_restart_lists_the_conversation_and_the_attachment_references` | 重启后导出的文件包含对话文本，并在引用一节列出落盘的附件 |
| `spec.md` 界面的 part 按固定规则得到 | `tests/session_message_blackbox.rs::the_message_endpoint_shows_a_persisted_attachment_by_its_stored_part_kind` | 带片段类型的附件落盘时在条目顶层写 `partKind`；重启后不做任何登记，它在消息接口里显示为一条文本 part，没有片段类型的附件不出现在接口里 |
| `spec.md` 序列化服务登记在 context-attachments 上 | `tests/session_message_blackbox.rs::a_turn_reaches_the_model_again_after_a_restart` | 真实运行时跑一轮后，盘上依次是 init、日期附件、用户输入、轮次开始附件、助手回复、轮次结束附件；重启后为收集器产出的附件登记序列化服务，再跑一轮，第一次模型请求带着这段对话（附件按用户文本），新输入排在最后 |
| 同上 | `tests/codeagent_context_attachments_loop.rs::a_real_run_collects_every_hook_point_and_injects_them_into_the_request` | 见上表「附件只保存一份元数据」 |
| `spec.md` 转录条目与会话消息一一对应 | `tests/session_message_blackbox.rs::a_transcript_written_before_this_change_is_still_read_after_a_restart` | 会话文件换成升级前的写法（init 是 `isMeta` 为真的系统记录，内容块以 `type` 判别）后重启：视图、消息接口和模型请求里是四条内容完整的对话，会话的工作目录和工作区来自旧 init 记录；升级前的 `type=attachment` 附件条目不在视图里 |
| 同上 | `tests/session_message_blackbox.rs::an_attachment_keeps_its_message_id_across_a_restart` | 附件条目顶层带 `messageId`；重启后视图里每条消息的标识与重启前相同；以附件的标识为锚点分叉，分叉出的会话带着直到这条附件为止的消息 |
| `spec.md` 附件只保存一份元数据、序列化服务登记在 context-attachments 上、界面的 part 按固定规则得到 | `crates/core/bootstrap/tests/session_attachment_injection.rs::skill_listing_and_date_notice_reach_the_model_and_the_session_surfaces` | 起真实服务（全部内置插件、真实技能目录、记录请求的回环模型）跑一轮：模型请求里依次是技能清单、跨日通知、用户输入；会话文件的第一条是 init，跨日通知是 `partKind` 为 `text` 的附件条目，技能清单不落盘；消息接口里有跨日通知的文本、没有技能清单；`/context` 查询的附件分类只有 `date_change` |
| 同上 | `crates/core/bootstrap/tests/session_attachment_injection.rs::team_roster_and_heartbeat_reach_the_model_and_the_session_surfaces` | 领队会话经协调器的接口建队并派生一名成员（成员的第一轮工作随之开始），再跑一轮：模型请求里先有名册、后有成员存活状态；存活状态作为附件条目落盘，名册不落盘；消息接口里有存活状态的文本、没有名册；`/context` 查询的附件分类是 `date_change` 和 `teammate_heartbeat_status` |
| `spec.md` 静音消息不出现在消息接口 | `tests/plugin/attachment_view.rs::muted_messages_are_not_listed` | 两条普通消息中间夹一条 `is_mute` 为真的附件消息，消息接口只返回两条普通消息，返回里没有静音消息的内容 |
| 同上 | `tests/codeagent_session.rs::a_muted_message_does_not_emit_message_created`、`tests/codeagent_context_attachments/lifecycle.rs::a_muted_attachment_is_written_as_a_mute_message` | 静音消息留在会话视图里、不发布 `message/created`；`is_mute` 为真的附件照常写入会话，`is_mute` 进入消息头 |

期望值来源：本 change 的规格和本文件的 D1 到 D7，没有外部权威源。

## Risks / Trade-offs

- **改动面大。** `Message` 是会话契约的基础类型，CodeAgentCore 里所有构造和读取会话消息的代码都要调整，大部分在 context-management，其他业务域的调整需要用户授权。
- **字符串内容不再自动发给模型。** 改动前没有登记序列化服务的字符串附件由内置规则转成用户文本；改动后提供方必须为自己产出的附件登记序列化服务，否则附件落盘、按 `part_kind` 显示在界面上，但不进入模型请求。本仓内置的提供方都已在插件启动时登记。
- **对象元数据的键序在重启后改变。** 落盘的行按固定键序写出，重启后读回的对象键有序，与内存里按插入顺序构造的对象在启用 `preserve_order` 的构建中不相等；比较元数据时要先排成同一种形状。
- **只存引用型元数据时的取舍。** 提供方如果只在 `content` 里存引用（例如文件路径），模型看到的是转换那一刻读到的内容，不是附件注入时的内容。这是提供方定义自己的 `content` 格式时要做的取舍。
- **未知内容块被跳过。** 外部工具写入的、本仓不认识的内容块在读取时丢失，这是去掉兜底类型的直接后果，已由用户确认。
- **组装期收集的附件写入会话。** 每次组装请求都会发起组装期收集，收集到的附件追加到会话消息列表。是否只写一次由提供方自己控制，没有控制的提供方每一轮都会多一条。本仓现在只有团队的存活状态（`teammate_heartbeat_status`）在组装期产出，它每次组装产出一条、不做只写一次的控制，leader 会话里每一轮都会追加一条；这一点已由用户确认保持现状。
- **消息接口不再返回静音消息。** 靠消息接口轮询的上层看不到 `is_mute` 为真的消息（例如运行时自己产生的任务通知）；模型请求不受影响。
- **消息头不再有 `Default`。** 契约里构造消息头只能用结构体字面量，要写入转录必须显式写 `is_persist: true`；本仓的代码统一用 Core 提供的 `MessageHeadExt::new`，它给出写入转录、不静音的消息头。
- **请求级附件不进缓存。** 静态附件段和钩子追加的附件只存在于本次请求里，没有 `uuid`。改动前它们共用一个空的缓存键，同一会话里第二条及以后的请求级附件会拿到第一条的转换结果；改动后它们每次按自己的内容转换。
- **契约仓基线。** 契约改动已随 CodeAgentContracts!68 合入默认分支（提交 `0381a00d`）。本变更的 `Cargo.lock` 把契约包指向默认分支的 `0381a00d`；CodeAgentCore 的 master 当前锁定 `f6584c2`，本变更的 `Cargo.lock` 只带入本次契约改动；会话打开的父会话断言已随 CodeAgentCore!335 进入 master，本变更跟随其调用处的签名。
- **升级前会话文件的读取范围。** 会话消息和 init 记录保持可读；升级前的附件条目读不回来，这些附件在恢复后的会话里不再出现，也不再进入模型请求。
