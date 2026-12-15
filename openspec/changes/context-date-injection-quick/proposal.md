## Why

当前模型拿到的"今天"有两个来源：系统提示词 `env_info_simple` 里固定拼出的 `Today's date: YYYY-MM-DD`，以及上下文插件在跨日时写入会话的 `date_change` 静音附件（正文 `Today's date is now YYYY-MM-DD.`）。

- 日期放在系统提示词里，会话跨日后前缀不变，模型看到的是会话开始那天的旧日期；要刷新只能等附件，两个来源还会互相矛盾。
- `date_change` 只以进程内状态判断"是否已发布"，插件代次重建（重启/热重载）后进程内状态为空，只能靠扫描会话消息兜底，判定口径分散。
- 注入正文是裸文本，没有提醒模型"这是系统注入、不要向用户复述"，模型容易把"今天是几号"当成用户说过的内容。
- 首次注入与跨日注入共用一句 `Today's date is now ...`，会话第一天的通知读起来像"日期变了"，与事实不符。

## What Changes

- 系统提示词不再注入日期：`env_info_simple` 只保留工作目录；`CODEAGENT3_SIMPLE` 极简提示词同样去掉日期。
- 会话创建（`create_session` 返回前）由 context-attachments 写入一条静音 `date_change` 附件，正文是首日口径 `Today's date is YYYY-MM-DD.`，不出现"日期已变"。
- `session/created` 改为**等待订阅方完成**再返回创建结果（与 `session/next/deleted` 相同的 `parallel` 分发）：订阅方要在创建返回前跑 SessionStart hook、写创建期会话消息（例如日期附件），创建不等它们会让首轮"读修订再追加"与这些写入并发抢修订。
- 跨日判定改为查询会话里最后一条 `date_change` 附件：解析其正文中的本地日期，与今天不一致时才注入，正文是 `The date has changed. Today's date is now YYYY-MM-DD.`；同日不再注入。进程内状态退化为插件实例内的并发写入预留位，不再是判定依据。
- 面向模型的序列化统一用 `<system-reminder>` 包裹，并在正文后追加 `DO NOT mention this to user explicitly because they are already aware.`；落盘正文保持纯文本，界面与 `/context` 不受影响。
- 日期提醒对主线程与子代理会话都注入（系统提示词去掉日期后子代理同样失去来源）；用量类自留项仍只属于主线程。
- fork/恢复后的会话沿用历史里最后一条日期附件：同日不重复注入，跨日按变化口径补一条；没有日期附件的老会话在首次收集时补首日。

## Capabilities

### New Capabilities

- `session-date-injection`: 会话日期的注入面（首日附件、跨日变化附件、面向模型的 `system-reminder` 包裹）与不再写进系统提示词的约束。

### Modified Capabilities

无已发布的 openspec/specs 条目。

## Impact

- `crates/core/plugins/context-management/session-management`：
  - `codeagent/context_prompt/context_prompt.rs`：`env_info_simple`、`simple_prompt` 去掉日期。
  - `codeagent/context_attachments/self_retained.rs`：日期正文口径、最后一条附件日期解析、`system-reminder` 序列化。
  - `codeagent/context_attachments/mod.rs`：日期提醒放行到子代理会话，并发预留位改为插件实例字段。
  - `codeagent/session/{events,lifecycle,fork}.rs`：`SessionEventSink::created` 改为异步（创建等待订阅方）；`plugin/codeagent/session.rs` 以 `parallel` 分发 `session/created`。
- 测试：session-management 的附件收集/序列化/提示词用例，以及 bootstrap 真实服务黑盒用例。
- 不改外部契约（继续复用 `attachment_subtype::DATE_CHANGE`），不改会话文件格式、消息接口与 `/context` 的附件分类。
