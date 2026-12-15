# 会话日期注入设计

## Context

模型需要知道"今天是几号"，当前有两个来源：

- `ContextPrompt::env_info_simple`（`session-management/src/codeagent/context_prompt/context_prompt.rs`）把日期拼进系统提示词的动态段：`Working directory: {cwd}\nToday's date: {today}`。`CODEAGENT3_SIMPLE` 极简模式走 `simple_prompt`，同样带日期。
- context-attachments 的自留项 `date_change`（`session-management/src/codeagent/context_attachments/self_retained.rs`）：收集时按进程级 `DATE_STATE` 与会话消息判定是否跨日，跨日写一条静音附件，正文 `Today's date is now {today}.`，由 `DateChangeSerializer` 原样转成用户侧文本发给模型。

现状问题：

- 系统提示词是会话级缓存的前缀，跨日后不会重算，模型在长会话里看到的是旧日期；与附件并存时两个来源可能互相矛盾。
- "今天是否已发布"以进程内状态为主、会话消息为辅：插件按代次重建时进程内状态为空，同日通知可能重复写入；而进程内状态与消息两侧的判定口径不一致，难以推理。
- 首次注入和跨日注入共用 `Today's date is now ...` 正文：会话第一天的附件读起来像"日期已经变过"。
- 注入正文是裸文本，没有告诉模型"这是系统注入、不要向用户复述"。

`session/created` 原本是 `emit` 通知型事件：发射方不等异步 observer，订阅方的写盘与随后首轮的"先读修订、再以该修订追加"并发时会撞 `StaleRevision`。它应当改为与 `session/next/deleted` 相同的等待语义：以 `parallel` 分发并等全部订阅方完成后再返回创建结果。订阅方里有 Setup / SessionStart hook，它们本就要在创建返回前把事情做完，创建等待它们是正确行为。

## 横切约定

策略: 自主设计

- 责任田：`context-management`（含本地 `context-management-contracts`）与 `bootstrap`；本次只改 `session-management` 与测试。
- 继续复用外部契约里的 `attachment_subtype::DATE_CHANGE`，不改契约仓；会话文件格式、消息接口、`/context` 的附件分类保持不变。
- 附件正文落盘为纯文本；`system-reminder` 包裹只在"附件转模型消息"的序列化层加，避免把提醒标记写进会话内容。
- 静音附件（`is_mute=true`）不发布消息事件、不出现在消息接口，界面不渲染；日志只记事件名、会话标识和错误分类。
- 测试放在 crate 的 `tests/`；生产代码不新增 `unwrap` / `expect`；数值字面量带类型后缀。

## Goals / Non-Goals

**Goals:**

- 系统提示词不再注入日期，日期只经附件进入模型请求。
- 会话创建（`create_session` 返回前）写入首日日期附件，正文 `Today's date is YYYY-MM-DD.`，不出现"日期已变"的措辞。
- 每次会话打开/运行时，以会话里最后一条 `date_change` 附件为准：同日不注入，跨日注入变化通知。
- 注入给模型的日期提醒统一用 `<system-reminder>` 包裹并强调 `DO NOT mention this to user explicitly because they are already aware.`。
- 并发写入只落一条；写入失败下次时机可重试。

**Non-Goals:**

- 不改 `date_change` 的 `subtype`；不新增附件类型，不改 `/context`、消息接口与会话文件的形状。
- 不改 `token_usage` 自留项与注入预算/去重策略。
- 不改极简模式"附件整体关闭"的开关语义（极简模式因此不再有日期，属于该模式的既定取舍）。
- 不改会话恢复事件、fork 复制历史的既有行为；fork 会话按复制来的日期附件判定。

## Decisions

| # | 决策 | 理由 |
|---|---|---|
| D1 | `env_info_simple` 只保留 `Working directory`；`simple_prompt` 同步去掉日期 | 系统提示词是稳定前缀，日期放进去跨日即过期；单一来源（附件）才能保证"模型看到的今天"与会话一致 |
| D2 | 首日附件在 `create_session` 返回前写入，正文 `Today's date is {today}.` | 满足"会话创建时以 attachment 注入第一次日期"；首日不能出现"The date has changed" |
| D2a | `session/created` 改为 `parallel` 分发并等待全部订阅方（与 `session/next/deleted` 一致），创建等待完成后再返回 | hook 与创建期写入本就应该在创建返回前完成；异步 observer 不被等待时，其写盘会与首轮"读修订再追加"并发导致 `StaleRevision`（实测失败） |
| D2b | 日期附件仍由 context-attachments 订阅 `session/created` 后经 `SessionService` 写入 | 产出与序列化留在附件插件；创建等待语义由会话侧提供，不引入新的创建期事件或旁路写入 |
| D3 | 跨日判定改为解析会话里最后一条 `date_change` 正文中的 `YYYY-MM-DD` | 判定依据落在会话日志上，插件重启、fork、恢复都不需要额外状态；与需求"查询最后一条 date_change 的 attachment"一致 |
| D4 | 跨日正文 `The date has changed. Today's date is now {today}.` | 与首日正文区分：只有真正跨日才说"日期已变" |
| D5 | 面向模型的序列化统一包裹 `<system-reminder>`，并追加 `DO NOT mention this to user explicitly because they are already aware.` | 提醒模型这是系统注入、不要向用户复述；落盘正文保持纯文本，界面与查询面不受影响 |
| D6 | 进程内预留位改为插件实例字段，只保留"当天写入预留位"语义，不再作为是否注入的判定 | 保留并发时机下只落一条的能力；判定统一由消息侧承担，口径单一；实例重建后预留位自然清空，不把上一代次的结论带进来 |
| D7 | 创建期与轮次级共用同一条判定（同日不写、更早写变化、没有写过首日）；轮次收集保留为兜底 | 覆盖新会话、fork/恢复的会话、升级前已存在的会话；创建期订阅缺席时首轮仍能补上 |
| D8 | 日期提醒对子代理会话同样产出，用量类自留项仍只属于主线程 | 系统提示词去掉日期后子代理同样失去日期来源；`token_usage` 的"每轮一次、只对主线程"语义不受影响 |
| D9 | 预留位抢占失败时跳过本次写入（沿用现状） | 同一日期并发收集时只有一份落盘；写入失败释放预留，后续时机补发 |

### 序列化约定

`DateChangeSerializer` 产出：

```
<system-reminder>
{落盘正文}
DO NOT mention this to user explicitly because they are already aware.
</system-reminder>
```

首日与跨日只在 `{落盘正文}` 上不同；`token_usage` 等其它自留项不受影响，仍按原文本直出。

### 判定与写入时序

1. 判定（`last_date_change_date`）：读取会话消息里最后一条 `DATE_CHANGE` 附件的日期；等于今天 → 无内容；空 → 首日正文；更早 → 跨日正文。
2. 创建期（`session/created`）：会话登记完成、init 写入之后，以 `parallel` 分发并等待订阅方；context-attachments 在此按第 1 步判定写入静音日期附件，写失败只记 warn，不让创建失败。`create_session` 返回时附件已在会话里。
3. 轮次级兜底（`self_retained_for` / `date_change`）：创建期订阅缺席或会话由恢复/fork 打开时，首个收集时机按同一判定补一条；写入走 `write_messages` 的当天预留位（`reserve_date`），抢不到就跳过。
4. 创建期与兜底共用同一判定，因此同一天不会重复；创建期写入先完成后，首轮收集读到今天的日期直接跳过。

## 实现要点

- `self_retained.rs`：
  - 新增 `date_reminder_content(today, last: Option<NaiveDate>) -> Option<String>` 的正文拼装与 `last_date_change_date(messages)` 解析（按非数字/非连字符切分后 `NaiveDate::parse_from_str`）。
  - `date_change` 去掉对 `DATE_STATE` 的读取，只按消息判定。
  - `DateChangeSerializer` 改为包裹 `system-reminder`；`TokenUsageSerializer` 保持原样。
- `context_attachments/mod.rs`：`self_retained_for` 只挡组装期收集；日期提醒对主线程与子代理都产出，`token_usage` 按 `main_thread` 继续只在主线程产出；并发预留位从进程级静态改为插件实例字段。
- `self_retained.rs`：新增 `on_session_created(session_id)`，创建期与轮次级共用 `date_reminder_content`；创建期写入走 `write_messages`（静音、预留位）。
- `codeagent/session/events.rs`：`SessionEventSink::created` 改为返回 `BoxFuture<'a, ()>`；`codeagent/session/lifecycle.rs` 在 `register_created` 里 `.await`，`codeagent/session/fork.rs` 同样等待。
- `plugin/codeagent/session.rs`：`CordisEventSink::created` 用 `ctx.parallel` 分发并等待，订阅方失败只记 warn。
- `plugin/codeagent/context_attachments.rs`：订阅 `session/created`（observer），调用 `on_session_created` 写日期附件；保留 `context/attachments` 的轮次产出。
- `context_prompt.rs`：`env_info_simple(opts)` 只格式化工作目录；`simple_prompt(cwd)` 去掉日期参数与文本。

## 测试与验证

### 与 `context_assembly` 装配流程的对照

`context_management/context_assembly.md:62–74` 定义的附件装配流程下，本变更的四类语义：

- **老会话（没有任何 `date_change` 附件）**：首个收集时机按首日口径补一条 `Today's date is ...`，不出现变化正文；用例 `the_first_date_attachment_does_not_announce_a_change`。
- **分叉**：fork 复制源会话历史（含已有 `date_change`），创建期与轮次收集共用同一"最后一条附件日期"判定：同日跳过、更早补变化正文；用例 `a_logged_date_for_today_suppresses_the_notice`、`a_logged_date_from_an_earlier_day_announces_the_change`，fork 路径由 `bootstrap/tests/session_fork.rs` 覆盖。
- **无附件模式**：`CODEAGENT3_DISABLE_ATTACHMENTS` 或 `CODEAGENT3_SIMPLE` 命中 `attachments_disabled()` 时，创建期与收集期都直接返回，不注入任何附件；用例 `disabled_env_short_circuit_writes_nothing`。
- **同日去重**：创建期写入与轮次收集共用 `date_reminder_content` 与 `last_date_change_date`，同一天只保留一条；用例 `date_change_is_not_repeated_across_collection_phases`、`session_creation_writes_the_first_date_wording`。

| 面 | 用例 | 断言 |
|---|---|---|
| 提示词 | `codeagent_context_prompt.rs::env_info_simple_only_carries_the_working_directory`（更新既有期望） | 内置段没有 `Today's date`，仍含工作目录 |
| 提示词 | `codeagent_context_prompt/sections.rs::simple_mode_returns_minimal_prompt_with_cwd` | 极简提示词只含产品名与工作目录 |
| 自留项 | `codeagent_context_attachments/collection.rs::the_first_date_attachment_does_not_announce_a_change` | 空会话首次收集：正文 `Today's date is {today}.`、静音 |
| 自留项 | `...::a_logged_date_for_today_suppresses_the_notice` | 消息里已有今天的 `date_change`：不再写入 |
| 自留项 | `...::a_logged_date_from_an_earlier_day_announces_the_change` | 消息里是昨天的 `date_change`：写入 `The date has changed. Today's date is now {today}.` |
| 自留项 | `...::subagent_source_only_skips_usage_attachments` | 子代理收集写日期提醒，但不写 `token_usage` |
| 创建期 | `...::session_creation_writes_the_first_date_wording` | 创建期写入首日正文、静音 |
| 创建期 | `...::session_creation_skips_a_logged_date_for_today` / `...::session_creation_announces_a_change_for_an_earlier_log` | 已有今天的日期不重复；更早一天给变化正文 |
| 创建期黑盒 | `session_message_blackbox.rs::session_creation_writes_the_date_attachment_before_returning` | `create_session` 返回后视图里已有日期附件 |
| 创建期黑盒 | `session_message_blackbox.rs::session_creation_waits_for_created_subscribers` | 慢订阅方在 create 返回前完成写入 |
| 真实服务黑盒 | `bootstrap/tests/session_attachment_injection.rs` | create 返回后会话文件已有一条 `date_change` |
| 序列化 | `codeagent_context_attachments/render_cache.rs`（更新既有期望） | 模型消息是 `<system-reminder>…DO NOT mention…</system-reminder>`，正文仍进缓存 |
| 请求装配 | `codeagent_context/request.rs::session_attachment_message_reaches_the_request_as_user_text`（更新期望） | 请求里的日期文本带 `system-reminder` 包裹 |
| 生命周期 | `codeagent_context_attachments_loop.rs`（更新过滤条件） | 主线程一次 Run 只出现一条日期提醒 |
| 真实服务黑盒 | `bootstrap/tests/session_attachment_injection.rs` | 会话文件里只有一条 `date_change`（纯文本正文）、模型请求里是包裹后的提醒、消息接口看不到它 |

验证命令：`openspec validate context-date-injection-quick --strict`、`cargo fmt --all --check`、`cargo check --workspace --all-targets --locked`、`cargo clippy --workspace --all-targets --locked -- -D warnings`（确认无新增）、`cargo test -p codeagent-plugin-session-management`、`cargo test -p core-bootstrap --test session_attachment_injection`、`python -B scripts/check_plugin_boundaries.py`、`python -B scripts/check_test_layout.py`。

## Risks

- `session/created` 现在等待全部订阅方：创建会等 Setup / SessionStart hook 与创建期写入完成，创建耗时增加 hook 执行时间（这是需求要求的语义）。订阅方失败只记 warn，不影响创建结果。
- 初始附件写入失败只记 warn：会话照常创建，首轮收集会再补一次。
- fork 会话复制了历史日期附件：同日跳过、跨日补变化通知，均按最后一条附件的日期判定，不会重复。
- 有会话在同一天被回退/裁剪掉日期附件时，下次收集会重新补一条首日正文；属于可接受的恢复行为。
- 本仓 `cargo doc -D warnings` 在若干未改动文件（`context_history_prune/pressure.rs`、`context_persist/mod.rs`、`session/codec.rs`、`session_meta_cwd.rs`、`session_statusline.rs`）已有链接告警，不属于本次改动引入的问题。
