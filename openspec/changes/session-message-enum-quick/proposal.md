## Why

附件的落地方式有三个问题，已经在上下文模块的排查中确认：

1. **附件落盘后丢失身份。** 附件收集后立即按类型调用序列化服务，把结果写成一条带文本块的普通消息。落盘的只有渲染后的文本，附件的类型和原始内容没有保存，恢复会话后无法再按提供方重新渲染。
2. **同一种附件有两种落盘形态。** 注册了序列化服务的附件落盘为 `type=user` 加 `subtype=attachment` 的信封；没有服务的字符串附件落盘为 `type=attachment` 加顶层 `attachment` 载荷。读取侧各自写了一套临时代码来识别。
3. **会话消息的结构无法表达附件。** `Message` 是 `role + kind + content` 的平铺结构，附件和扩展只是内容块（`MessageBlock`）的两个变体，没有独立的身份；转录条目的 `message` 载荷是无类型的 JSON，内容块用 `type` 判别，和条目顶层的 `type` 同名但含义不同。

用户在对话中逐条确认了目标：

- `Message` 改成按 `type` 区分的枚举，取值为 system、user、assistant、tool、attachment、extension。
- `subtype` 是字符串，在附件和扩展上标注提供方类型。
- 内容块按 `part_type` 判别；附件和扩展是顶层类型，不再是内容块的类型。
- 附件只保存一份元数据，不存两份。
- 发给模型和发给前端是两件事：发给前端的 part 类型是固定的，附件消息带上片段类型、按固定规则得到 part；发给模型的消息需要转换，转换服务由提供方登记并缓存结果，没有登记的附件不转换、不发给模型。
- 请求组装调用的转换入口留在契约里，命名为 `serialize_attachment`：先查缓存，缓存没有再调用提供方登记的服务。
- 契约仓只放数据定义和接口签名，不包含任何函数体；对外接口都返回 `Result`。收集到的附件就是附件消息 `AttachmentMessage`，由提供方自己构造；构造和读取消息、转录条目的方法由 Core 以 trait 的形式提供。
- 收集到的附件都写入会话消息列表，包括请求组装时收集到的附件；是否只写一次由提供方自己控制。静态附件段只前置到本次请求。
- `date_change`、`token_usage`、`output_token_usage` 有各自的提供方：和其他附件走同一个收集入口，经同一个登记接口登记序列化服务。
- `is_mute` 为真的消息不让上层感知：不发消息事件，消息接口也不返回它。
- 不考虑老数据兼容。

## What Changes

契约仓（CodeAgentContracts，分支 `feat/session-message-enum`）：

- 会话 `Message` 从结构体改为枚举，公共字段集中到消息头；删除 `MessageRole` 和 `MessageKind`。
- 内容块 `MessageBlock` 去掉附件和扩展两个变体，并支持按 `part_type` 序列化。
- 删除单独的收集期附件结构和 `AttachmentType` 枚举：提供方收集附件时产出的就是附件消息 `AttachmentMessage`，它由消息头、提供方类型字符串、JSON 元数据和界面片段类型组成。
- 附件和扩展消息带上界面片段类型 `part_kind`；界面片段类型 `PartKind` 与消息接口返回的 part 类型一一对应。
- `AttachmentSerializeService` 接收整条附件消息，把它转成给模型的消息，并按提供方类型字符串登记；`ContextAttachmentsApi::serialize_attachment` 是请求组装的转换入口，先查缓存，没有缓存时只使用已登记的服务，不再有内置的字符串规则。这些接口都返回 `Result`，没有默认实现；只用于 Core 内部的写入错误类型移到 Core。
- 涉及的两个契约文件 `session/session/types.rs` 和 `transcript/transcript/types.rs` 不包含任何函数体：`Message` 按变体取值的方法、转录条目的构造函数、磁盘判别、用量换算、片段类型在接口协议里的取值都移到 Core；`MessageBlock` 直接派生序列化，`Text`、`Thinking`、`Image`、`Document` 改为只有一个字段的结构体变体，落盘格式不变。
- 转录消息条目改为与会话消息一一对应的枚举；会话的 init 记录改为独立条目；附件条目顶层的 `partKind` 保存界面片段类型。

CodeAgentCore（分支 `session-message-enum`）：

- `crates/core/contracts/context-management-contracts`：提供构造和读取消息、转录条目的扩展 trait，各提供方引入后用它构造附件消息，读取消息的代码引入后调用 `head`、`blocks` 等方法。
- context-management：按新结构重写会话消息的编解码、请求组装、token 统计、消息接口和附件模块；收集到的附件消息做出注入决策后原样写入会话，请求组装时收集到的附件同样写入会话；静态附件段只前置到本次请求，不进缓存；序列化服务的登记表和模型消息的缓存在 context-attachments 里维护，自留项的序列化服务在插件启动时经登记接口登记；消息接口不返回 `is_mute` 为真的消息。
- agent-runtime、agent-coordination、extension-context、hook-management、bootstrap 及各域测试：跟随 `Message` 结构调整；agent-runtime 为 `steer`、agent-coordination 为团队的三种附件、extension-context 为技能清单登记序列化服务。
- 消息接口和实时推送遇到附件消息时，按片段类型和元数据的固定规则得到 part；没有片段类型的附件不出现在接口里。

## Capabilities

### New Capabilities

- `session-message-enum`：会话消息按类型建模，附件元数据单份存储并按需派生，转录条目与会话消息一一对应。

### Modified Capabilities

无已发布的 openspec/specs 条目。

## Impact

- **涉及两个仓库。** CodeAgentCore 通过默认分支的 git 依赖引入契约仓，契约分支合入 master 后需要执行 `cargo update`。
- **契约基线。** 契约改动已随 CodeAgentContracts!68 合入默认分支（提交 `0381a00d`）。本变更的 `Cargo.lock` 把契约包指向默认分支的 `0381a00d`；CodeAgentCore 的 master 当前锁定 `f6584c2`，本变更的 `Cargo.lock` 只带入本次契约改动；会话打开的父会话断言已随 CodeAgentCore!335 进入 master，本变更跟随其调用处的签名。
- **改动范围。** 主要在 context-management；bootstrap、agent-runtime、agent-coordination、extension-context、hook-management 及各域测试需要跟随调整。不修改 core-wire 的线上类型。
- **不兼容。** 旧转录里信封形态的附件（`type=user` 加 `subtype=attachment`）以及内容块中的附件块、扩展块不再被识别；读取时无法识别的内容块会被跳过。
- **行为变化。** 没有登记序列化服务的附件不再按内置规则转成用户文本：它照常落盘，但不进入模型请求。请求组装时收集到的附件不再只进入本次请求，而是写入会话消息列表，每次组装都会发起收集，由提供方自己控制是否只写一次；团队存活状态附件在 leader 会话里每轮追加一条（已由用户确认）。消息接口不再返回 `is_mute` 为真的消息。
- **行为不变的部分。** `is_mute` 为真的消息照常留在会话消息列表里并进入模型请求，会话服务不发布它的消息事件；附件消息的 `is_mute` 在它的消息头里。
- **修正。** 只存在于本次请求里的附件消息（静态附件段、钩子追加的附件）没有 `uuid`，此前共用一个空的缓存键，同一会话里第二条及以后的这类附件会拿到第一条的转换结果；现在它们不进缓存，每条按自己的内容转换。
- **调用形式变化。** `MessageBlock::Text(text)` 改为 `MessageBlock::Text { text }`（`Thinking`、`Image`、`Document` 同理，后两者的字段名是 `value`）；读取消息的 `head`、`blocks` 等方法要先引入 `MessageExt`。
