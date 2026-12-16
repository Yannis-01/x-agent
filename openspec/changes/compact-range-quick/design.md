## Context

`compact-range` 在插件边界表中归上下文域的区间压缩能力（插件归属 `compact-range`）。仓内现状：

- 契约：`context-management-contracts` 的 `RangeSpec` 与 `CompactRangeService`
  （`codeagent.compact.range`，无 API 字段）；
- 业务桩：`session-management/src/codeagent/compact_range/mod.rs`，只导出适配器；
- 适配桩：`session-management/src/plugin/codeagent/compact_range.rs`，`InjectSpec::none()`，
  只 `provide(Arc::new(CompactRangeService))`；
- 装配：`crates/core/bootstrap/src/service/runtime_plugins.rs` 的 `mount_context` 未挂载。

请求上下文的转换点：`codeagent::context::request::adapter_messages` 把 `Vec<Message>` 转成
`Vec<AdapterMessage>`（合并同一消息 id 的 assistant 流式分块、丢弃边界消息、附件经
`ContextAttachmentsService` 转换）。`SessionApi` 已有 `get_session_messages`（带修订）与
`replace_message`（写一条 `replace` op 的转录条目），`MessageHead` 已有随转录持久化的
`id: MessageId`；`ContextPromptApi::register_section`、`ToolRuntimeService::register`、
`session` 生命周期事件（创建 / 恢复 / 关闭）均已存在。

### 横切约定

- 只改上下文责任田：`crates/core/plugins/context-management/`、本地契约
  `crates/core/contracts/context-management-contracts/` 与 `crates/core/bootstrap/`。
- `context` 不得依赖 `compact-range`：消息适配器 slot 放本地契约仓，`context` 实现、登记方
  反向注册；其余能力全部走服务注册或事件订阅。
- 日志只记诊断：会话 ID、区间端点、替换条数、错误分类；不记消息正文与摘要正文。
- 注释与文档使用中文；无法实现的部分就地写 `TODO(compact-range)` 并在收尾汇报。

## Goals / Non-Goals

**Goals**

- 本地契约 `context::message_adapter`：`MessageAdapter` trait、登记表 trait 与
  `MessageAdapterService`；`context` 实现并发布，转换点后按登记顺序把会话 ID、请求来源、
  `Message` 与 `AdapterMessage` 交给适配器（子代理来源不注入标签）。
- 消息 id：per-session `msg-N` 引用状态，user/assistant 消息尾部注入
  `<message-id>msg-N</message-id>`；会话创建 / 恢复后重建，关闭后移除。
- `range-compress` 工具：多区间、端点校验（存在 / 顺序 / 不重叠 / 不吞本轮调用 / tool 配对）、
  一次性写入替换消息、修订冲突重读重试、子 agent 拒绝。
- `compressRangeEnabled` 进程开关：关闭时标签、guidance 段与工具都不出现；开启时向
  `context-prompt` 注册 guidance 段。
- bootstrap 挂载与退役顺序补齐；工具在真实工具运行时中可发现、可调用。

**Non-Goals**

- 不实现设计稿的发送前投影与 stale usage 清理（改为一次写替换）。
- 不实现 PostToolUse 改写 tool_use 参数（本仓 hook 只支持输出改写，记 TODO）。
- 不接入设置文档字段（schema 在外部契约仓），开关用进程环境变量。
- 不改 `compact` 主流程、不改 `SessionApi` / `ContextApi` 契约。

## Decisions

### 契约与依赖方向

消息适配器 slot 放 `crates/core/contracts/context-management-contracts/src/context/message-adapter/`：

- `MessageAdapter::adapt(&SessionId, &Message, &mut AdapterMessage)`；
- `MessageAdapterRegistration::{register, unregister}`；
- `MessageAdapterService`（`codeagent.context.message-adapter`）。

`context` 插件实现 `MessageAdapterRegistration` 并发布服务；`compact-range` 声明可选依赖并登记
`MessageIdAdapter`。`context` 只认识契约，不认识任何登记方——满足「context 不依赖
compact-range」。

### 文件结构

| 文件 | 职责 |
|---|---|
| `session-management/src/codeagent/context/message_adapter.rs` | 登记表实现（同名覆盖、快照后求值） |
| `session-management/src/codeagent/context/request.rs` | 成对转换 `(Message, AdapterMessage)` 后求值适配器 |
| `session-management/src/plugin/codeagent/context.rs` | 创建并发布 `MessageAdapterService` |
| `session-management/src/codeagent/compact_range/config.rs` | `compressRangeEnabled` 开关 |
| `session-management/src/codeagent/compact_range/state.rs` | per-session `msg-N` 引用状态与 rebuild/reset |
| `session-management/src/codeagent/compact_range/message_id.rs` | id 标签注入适配器 |
| `session-management/src/codeagent/compact_range/compress.rs` | 工具定义、区间校验、多区间提交、重试、子 agent 拒绝 |
| `session-management/src/codeagent/compact_range/guidance.rs` | 系统提示词 guidance 段 |
| `session-management/src/plugin/codeagent/compact_range.rs` | 适配器：门控、反向注册、事件订阅、退役清理 |
| `bootstrap/src/service/runtime_plugins.rs` | `mount_context` 挂载 `compact-range` 并传根 tool scope |
| `session-management/tests/integration/codeagent_compact_range.rs` | 标签 / guidance / 开关的端到端 |
| `session-management/tests/integration/codeagent_compact_range_tool.rs` | 真实工具运行时里的注册、调用与关闭即不可见 |
| `session-management/tests/integration/session_compact_range_blackbox.rs` | 真实会话/转录插件栈 + 真实模型请求：恢复、整段压缩、回退、区间压缩后的 msg-N 与上下文 |
| `session-management/tests/support/real_process.rs` | 真实插件栈的「进程」夹具（boot / restart / run_turn / 请求标签） |
| `session-management/tests/unit/codeagent/compact_range/` | 配置、引用状态、标签、工具校验与重试 |

### 区间与提交

- 输入 `{ranges:[{startId,endId,summary}], topic?}`；端点先按 `msg-N` 解析，解析不到按原始
  消息标识兜底。
- 校验：端点存在、`start<=end`、互不重叠、`end < 本轮调用消息`、区间内 tool_use/tool_result
  成对；任一失败返回结构化工具错误且不写会话。
- 提交：按起点倒序逐段 `replace_message`，用上一条回执的修订推进乐观校验；修订冲突只重试
  未提交区间（最多 3 次），且要求目标消息内容与首次规划一致（内容已变则拒绝用旧摘要覆盖）。
  已提交区间在回执里返回；仍有未提交区间时返回 `partial` 并列出已生效区间，不谎报整体失败。
- 替换消息是 `synthesized` 的 user 消息（`compress-{startLabel}-{endLabel}`，meta
  `isCompressedRange=true`），正文 `Compressed range\n{summary}`。

### 开关与 guidance

- `CompactRangeConfig::from_env()` 得到三态：`DISABLE_COMPRESS_RANGE` → `Disabled`（用户设置
  不能覆盖）；`CODEAGENT3_COMPRESS_RANGE` 显式开/关 → `Enabled` / `Disabled`；都未设置 →
  `Default`。读取经 `crate::env_access` 声明的环境服务完成。
- 用户设置项 `compressRangeEnabled`（登记进会话插件的配置目录，默认 false）只覆盖 `Default`
  状态；`Enabled` / `Disabled` 不受设置影响（`ConfigSchemaRegistry` / `SettingsProvider` 缺席
  时 `Default` 按关闭处理）。
- 关闭时只发布服务；开启时登记消息适配器、注册 guidance 段、注册工具，退役时逐一撤销。
- guidance 段名 `compress_range_guidance`，priority 50，静态文本，说明 `msg-N` 与工具用法。
