## Purpose

规定会话日期的注入面：日期不再写进系统提示词，而是以静音 `date_change` 附件在会话创建时给出首日日期、跨日时给出变化通知，并在转模型消息时统一用 `system-reminder` 包裹。

## ADDED Requirements

### Requirement: System prompt carries no date

系统提示词 SHALL NOT 注入当天日期。内置段 `env_info_simple` SHALL 只包含工作目录；`CODEAGENT3_SIMPLE` 极简模式的提示词 SHALL 只包含产品名与工作目录。模型的"今天" SHALL 只来自会话里的日期附件。

#### Scenario: Built-in env section only carries the working directory
- **WHEN** 组装系统提示词（非极简模式）
- **THEN** 环境信息段包含工作目录，且不包含 `Today's date`

#### Scenario: Simple mode prompt has no date
- **WHEN** `CODEAGENT3_SIMPLE` 生效并组装系统提示词
- **THEN** 结果只有产品名与工作目录，且不包含日期

### Requirement: First date attachment at session creation

会话创建 SHALL 在 `create_session` 返回前向会话写入一条静音 `date_change` 附件，正文为 `Today's date is YYYY-MM-DD.`（本地日期），SHALL NOT 出现"The date has changed"之类的措辞。`session/created` SHALL 以 `parallel` 分发并等待全部订阅方完成，创建 SHALL 在其完成后才返回；订阅方失败只记 warn，SHALL NOT 让创建失败。会话里已有当天的 `date_change` 附件时 SHALL 跳过写入。

轮次级收集 SHALL 保留为兜底：创建期订阅缺席、会话由恢复/fork 打开或升级前已存在时，首个收集时机按同一判定补上；同一天 SHALL NOT 重复。

#### Scenario: Creation returns with today's date in the session
- **WHEN** 调用 `create_session` 且会话里没有日期附件
- **THEN** 返回时会话视图与会话文件里已有正文为 `Today's date is {today}.` 的静音 `date_change` 附件，第一次模型请求包含它

#### Scenario: Creation waits for created subscribers
- **WHEN** 一个 `session/created` 订阅方在返回前异步写入会话消息
- **THEN** `create_session` 返回时该写入已经完成

#### Scenario: Repeated judgment is idempotent within a day
- **WHEN** 同一天内会话里已有正文日期为今天的 `date_change` 附件（例如 fork 复制的历史或创建期写入）
- **THEN** 不再写入新的日期附件

#### Scenario: Creation-time write failure does not fail creation
- **WHEN** 初始附件的写入失败
- **THEN** 会话照常创建，失败记 warn，后续轮次收集仍可补发

#### Scenario: Subagent sessions also get the date
- **WHEN** 子代理会话创建且会话里没有日期附件
- **THEN** 写入首日日期附件；`token_usage` 等只属于主线程的自留项仍不写入

### Requirement: Cross-day notice is decided by the last logged date

每次收集/会话打开时，context-attachments SHALL 查询会话里最后一条 `date_change` 附件并解析其正文中的 `YYYY-MM-DD` 本地日期。日期与今天相同 SHALL NOT 注入；日期早于今天 SHALL 注入一条正文为 `The date has changed. Today's date is now YYYY-MM-DD.` 的静音附件；会话里没有任何日期附件时 SHALL 按首日口径注入 `Today's date is YYYY-MM-DD.`。判定 SHALL 不依赖进程内状态；进程内状态只用于并发写入预留。

#### Scenario: Same day is not repeated after a restart
- **WHEN** 会话里最后一条日期附件的日期是今天，插件代次重建后再次收集
- **THEN** 不写入新的日期附件

#### Scenario: Earlier day produces the change wording
- **WHEN** 会话里最后一条日期附件的日期早于今天
- **THEN** 写入正文为 `The date has changed. Today's date is now {today}.` 的静音附件

#### Scenario: Legacy session without a date attachment
- **WHEN** 会话里没有任何 `date_change` 附件
- **THEN** 首次收集写入正文为 `Today's date is {today}.` 的静音附件

#### Scenario: Write failure is retried later
- **WHEN** 日期附件的写入失败
- **THEN** 释放当天预留位，后续收集时机可再次写入

### Requirement: Model-facing date reminders are system-reminder wrapped

日期附件转成模型消息时（序列化）SHALL 用 `<system-reminder>` 包裹，并在正文后强调 `DO NOT mention this to user explicitly because they are already aware.`。落盘的附件正文 SHALL 保持纯文本，消息接口、`/context` 查询与会话文件形状不变。

#### Scenario: Model sees the wrapped reminder
- **WHEN** 请求组装把一条 `date_change` 附件转成模型消息
- **THEN** 该用户侧文本以 `<system-reminder>` 包裹，并包含 `DO NOT mention this to user explicitly because they are already aware.`

#### Scenario: Persisted content stays plain
- **WHEN** 日期附件写入会话文件
- **THEN** 顶层 `content` 是纯文本正文，不含 `system-reminder` 标记

#### Scenario: The reminder is muted for the UI
- **WHEN** 日期附件写入会话
- **THEN** 它不发布消息事件、不出现在消息接口，但仍在模型请求与会话文件中
