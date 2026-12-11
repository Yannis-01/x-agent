## 1. 会话消息枚举与附件元数据单份存储

文件及依据见 design.md 的文件结构表和 Test Design 表。契约仓的改动在 worktree `D:\Files\CodeAgentContracts-worktrees\session-message-enum\CodeAgentContracts`（分支 `feat/session-message-enum`）。

- [x] 1.1 Write tests for 契约（契约仓 `tests/message_shape.rs`）：会话消息的消息头与内容、内容块按 `part_type` 往返、转录条目按 `type` 序列化与往返、磁盘判别的新标签、附件的静音标记与界面片段类型、片段类型与接口 part 类型对应
- [x] 1.2 Implement 契约：`Message` 枚举与消息头、`MessageBlock` 去掉附件和扩展并支持序列化、附件消息 `AttachmentMessage`（`subtype` 加 `content`，带界面片段类型，`is_mute` 在消息头）、`AttachmentSerializeService` 接收整条附件消息并按提供方类型登记、`ContextAttachmentsApi::serialize_attachment`、`PartKind` 与附件消息的 `part_kind`、转录条目枚举与 init 条目；通过契约仓的格式化、测试和 clippy
- [x] 1.3 Write tests for 会话编解码与附件（session-management）：各变体的落盘形状与往返、未知内容块跳过、init 记录往返、`partKind` 的写入与还原、附件落盘并在恢复后进入模型请求、接口 part 按固定规则得到、序列化服务的登记与缓存规则
- [x] 1.4 Implement 会话核心：`codec.rs`、`message_api.rs`、`message_log.rs`、`registry.rs`、`view.rs`、`session_http.rs`
- [x] 1.5 Implement 上下文模块：`context_attachments`（序列化服务登记表、`serialize_attachment` 与缓存、自留项各有一个序列化服务并经登记接口登记）、`request.rs`、`hooks.rs`、`usage.rs`、token 统计、recap、下一步建议、标题、`transcript_jsonl`、`context_http.rs`，以及 context-management 内其余由编译错误定位的代码和测试
- [x] 1.6 Implement 其他业务域与 bootstrap（用户已授权，只改消息的构造和读取，并为本域的附件登记序列化服务）：agent-runtime（`steer`）、agent-coordination（`team_context`、`teammate_mailbox`、`teammate_heartbeat_status`）、extension-context（`skill_listing`）、hook-management、bootstrap 及其测试
- [x] 1.7 Verify：rustfmt、rustdoc、`cargo check --workspace --all-targets --locked`、`cargo test`、clippy `-D warnings`、测试布局与插件边界脚本
- [x] 1.8 补充黑盒测试（`tests/session_message_blackbox.rs`）：挂真实插件栈并使用真实 JSONL 文件，经公开的服务、HTTP 端点和磁盘文件验证每一种消息的落盘与重启恢复，以及分叉、回退、压缩、导出、消息端点、重启后的模型请求和端到端的一轮对话
- [x] 1.9 变基到 CodeAgentCore 的最新 master：把 master 新增的 session-history、file-backup、session-revert 及其测试迁移到消息枚举；任务通知的插队输入改为带 `is_mute` 的 `steer` 附件，写入会话时进入消息头
- [x] 1.10 再次变基并按用户确认的设计收口：master 新增的团队邮箱、存活状态附件改为文本附件并登记序列化服务；模型回复的用量改写到 `ConversationMessage.usage`；序列化服务的登记表回到 context-attachments；界面的 part 改为按 `part_kind` 的固定规则，不再登记
- [x] 1.11 变基到 master 的 `db61eaee`（会话输入历史、按操作 ID 调用接口的 SDK）：合并后的树上重新导出 OpenAPI、重新生成 Rust SDK，契约快照与生成的代码没有差异
- [x] 1.12 按用户确认的流程收口：请求组装的转换入口留在契约里并改名为 `serialize_attachment`（先查缓存，没有缓存再调用提供方登记的服务）；请求组装时收集到的附件 `append_message` 写入会话，静态段保持前置；自留项经收集事件产出、序列化服务经登记接口登记；消息接口不返回 `is_mute` 为真的消息；其他业务域只跟随接口改名
- [x] 1.13 契约仓去掉实现：删除单独的收集期附件结构，收集到的附件就是附件消息 `AttachmentMessage`；对外接口都返回 `Result`，去掉默认方法体和构造函数；构造消息的扩展 trait 放在 Core 的 `crates/core/contracts/context-management-contracts`，各提供方用它构造附件消息；只用于 Core 内部的写入错误类型移到 session-management；修正请求级附件共用空缓存键的问题并补回归测试
- [x] 1.14 两个契约文件不再有任何函数体：`Message` 按变体取值的方法、转录条目的构造函数、磁盘判别、用量换算、片段类型取值移到 Core 的扩展 trait；`MessageBlock` 改为派生序列化，`Text`、`Thinking`、`Image`、`Document` 改为结构体变体，全仓调用处跟随调整
- [x] 1.15 变基到 master 的 `533e8208`：契约分支改为基于 master 锁定的契约提交 `656aa3ba`；合并 master 新增的会话工作目录、文件回退、压缩预备、排队事件、续推的追加输入和公开事件插件等改动，并把这些新增代码和测试迁移到消息枚举
- [x] 1.16 按独立检视的结论收口（逐条核实后只做最小修改）：读取升级前写出的会话消息和 init 记录；附件的消息标识随条目落盘（顶层 `messageId`），重启后不重新编号；system 消息的来源细分落盘；`partKind`、`messageId` 不进入消息头的扩展元数据；回顾提示词照实渲染会话内容附件的文本；`Reasoning` 文本附件带起始时间，成为合法的线上片段
- [x] 1.17 补充真实服务的黑盒验证（`crates/core/bootstrap/tests/session_attachment_injection.rs`）：真实插件栈、真实技能目录和记录请求的回环模型，验证技能清单、跨日通知、团队名册和成员存活状态在模型请求、会话文件、消息接口和 `/context` 查询四个面上的表现
- [x] 1.18 变基后在 master `533e8208` 上重新验证并与 master 基线对比：全仓检查、7 个 crate 的测试、bootstrap 全量测试、clippy、rustdoc、格式与静态门禁；本机失败的用例逐项在 master 上复现，确认没有由本次改动引入的失败
- [x] 1.19 变基到 master 的 `9330c492`，契约分支变基到契约 master 的 `63611bff` 并随 CodeAgentContracts!68 合入默认分支（`0381a00d`），之后再变基到 Core master 的 `5c56e937`、`72b9ebc7`：init 条目带上 master 新增的父子关系类型 `parentType`（契约的 `SessionInitEntry` 与 `SessionInitEntryInput` 增加该字段，旧数据缺字段时读作未记录），合并 master 新增的子代理查询与转录、续推策略、跨重启派发台账、权限事件统一外层等改动；`Cargo.lock` 把契约包指向默认分支的 `0381a00d`，只带入本次契约改动；会话打开的父会话断言随 CodeAgentCore!335 进入 master，本变更跟随其调用处的签名
- [x] 1.20 变基后在 master `72b9ebc7`（契约默认分支 `0381a00d`）上重新验证并与 master 基线对比：全仓检查通过；7 个 crate 的测试 118 个目标共 2607 个测试通过；bootstrap 444 个通过、32 个失败，失败项与 master 在同一提交上的 32 个失败项完全相同（本机环境）；clippy 没有只出现在本分支的诊断；rustdoc `-D warnings` 的诊断与 master 相同；格式、静态门禁、OpenAPI 导出与 SDK 生成通过，生成的代码没有差异
