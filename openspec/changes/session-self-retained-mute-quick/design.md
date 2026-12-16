## Context

`context-attachments` 的自留项（设计 §1597）由本插件自己产出，经 `context/attachments` 收集事件追加到收集载荷，随后原样写入会话；每个提供方类型各有一个序列化服务，启动时经登记接口登记，把附件转成发给模型的用户侧文本。基线的自留项有三类：`date_change`、`token_usage`（默认关闭，`CODEAGENT3_ENABLE_TOKEN_USAGE_ATTACHMENT`）、`output_token_usage`。

`MessageHead` 集中承载 `id`、`uuid`、`timestamp`、`is_persist`、`is_mute`、`meta`。静音语义在基线已经完整落地：`is_mute` 的消息不发布 `message/created` 与 `message/removed`，消息接口（`GET /session/{id}/message`）不返回它；它照常按 `is_persist` 落盘、仍在会话视图里、上下文组装时照常发给模型，标记随转录落盘（`session-mute-persist-quick`）。`/context` 查询走会话视图，不看静音标记。

用户要求删掉 `output_token_usage` 附件，并把 `date_change` 改成静音，让前端不渲染它。

## Goals / Non-Goals

目标：`output_token_usage` 不再有任何生产方，自留项只剩 `date_change` 与 `token_usage`；`date_change` 写进会话时带 `is_mute`，界面不再出现 `Today's date is now ...` 这条用户发言，模型侧的注入行为不变。

非目标：不改静音语义本身（事件抑制、接口过滤、落盘形态都已由基线提供）；不改 `token_usage` 的开关与形态；不改 `context/attachments` 收集链路与消息写入链路；不改事件形状、接口形状与数据库结构；不改 CodeAgentContracts 仓——`attachment_subtype::OUTPUT_TOKEN_USAGE` 常量仍留在契约里（外部仓，本仓只停止使用它）。

## Decisions

### 文件结构

| 文件 | 职责 | 依据 |
|---|---|---|
| crates/core/plugins/context-management/session-management/src/codeagent/context_attachments/self_retained.rs | `self_retained` 不再产出 `output_token_usage`；删除该提供方函数与序列化服务，`register_serializers` 只登记两个序列化服务；`date_change` 返回静音附件 | specs/session-self-retained/spec.md |
| crates/core/plugins/context-management/session-management/tests/codeagent_context_attachments/collection.rs | 三条自留项断言：跨日通知一条且静音、输出用量 0 条、`token_usage` 默认关闭 0 条 | 同上 |
| crates/core/plugins/context-management/session-management/tests/codeagent_context_attachments/render_cache.rs | 自留项序列化与缓存：只覆盖 `date_change` 与 `token_usage`，缓存条数减一 | 同上 |
| crates/core/plugins/context-management/session-management/tests/codeagent_context_attachments.rs | `is_self_retained` 过滤表去掉已移除的提供方类型 | 同上 |
| crates/core/bootstrap/tests/session_attachment_injection.rs | 黑盒：跨日通知进模型请求、会话文件与 `/context`，但不出现在消息接口 | 同上 |
| crates/core/plugins/context-management/session-management/src/codeagent/file_backup/file_backup.rs | 轮次边界注释的附件举例改引用仍存在的提供方类型 | 文档一致性 |
| crates/core/plugins/context-management/session-management/tests/codeagent_file_backup.rs、crates/core/bootstrap/tests/integration/revert_context_http.rs | 附件夹具改用 `token_usage`，不再引用已移除的提供方类型 | 文档一致性 |

上表 Rust 相对路径均位于仓库根下。测试按仓库规则放在各 crate 与 `src/` 同级的 `tests/`。

### 移除输出用量附件

`output_token_usage` 的产出、序列化服务与登记一并删除：`self_retained` 的轮次起点分支只留 `token_usage`；`OutputTokenUsageSerializer` 与 `register_serializers` 里的第三项去掉，登记数组长度由 3 改为 2。`meter()` 仍然被 `token_usage` 使用，保持不动；`ContextTokenMeterApi::get_last_api_usage` 仍被 `/context` 报告使用，不在本变更内删除。

契约仓里的 `attachment_subtype::OUTPUT_TOKEN_USAGE` 常量保留：它是外部仓的公开常量，本仓无权改动，而且旧转录里可能仍存在该类型的附件条目，读取侧按 `subtype` 字符串比较，保留常量不产生误导。为此 `context_recap` 的噪声表继续收录 `output_token_usage`，让旧会话的回顾窗口仍把它当状态噪声过滤。

### 跨日通知静音

`date_change` 产出 `AttachmentMessage::text(DATE_CHANGE, content).with_is_mute(true)`。`part_kind` 保持 `Text`——序列化服务读的是 `content`，界面片段类型只影响消息接口的呈现，静音后该附件本就不经消息接口返回。

写入路径不需要改动：附件经收集事件回传后由 `append_message` 写入会话，静音标记在消息头里，会话服务据此跳过消息事件发布；消息接口按 `head().is_mute` 过滤；`/context` 的附件清单与会话视图照旧包含它，模型侧注入行为不变。

`has_date_change` 的跨日去重按 `subtype` 与内容比对，与静音标记无关，保持不动。

## Test Design

| 场景 | 输入及字面量期望 | 测试 |
|---|---|---|
| 自留项产出 | 一轮的三个收集时机各收集一次；跨日通知 1 条且 `head().is_mute == true`，`output_token_usage` 0 条，`token_usage` 默认 0 条 | codeagent_context_attachments::usage_attachments_are_injected_once_per_turn_at_turn_start |
| 自留项序列化 | 登记后 `date_change` 与 `token_usage` 的文本附件都转成角色为 `User` 的文本；缓存 2 条；结构化内容转换失败且不缓存；重复登记被拒绝 | codeagent_context_attachments::render_cache::the_plugins_own_text_attachments_are_sent_as_user_text |
| 黑盒注入面 | 跨日通知出现在模型请求与会话文件（顶层 `partKind=text`），不出现在消息接口；`/context` 的附件分类仍为 `["date_change"]` | bootstrap::session_attachment_injection::skill_listing_and_date_notice_reach_the_model_and_the_session_surfaces |
| 团队用例回归 | 领队会话的 `/context` 附件分类仍为 `["date_change", "teammate_heartbeat_status"]` | bootstrap::session_attachment_injection::team_roster_and_heartbeat_reach_the_model_and_the_session_surfaces |

## Validation

`openspec validate session-self-retained-mute-quick --strict`；`cargo fmt -p codeagent-plugin-session-management --check`；`cargo clippy -p codeagent-plugin-session-management --all-targets`；`cargo check -p codeagent-plugin-session-management --all-targets --locked`；`cargo test -p codeagent-plugin-session-management`；`cargo test -p core-bootstrap --test session_attachment_injection`（黑盒，起真实服务）。

工作区全量 `cargo check --workspace --all-targets --locked` 依赖被忽略的生成物 `clients/agent-client-sdk/rust/src/gen/`，本轮环境未生成，以目标 crate 加 `core-bootstrap` 覆盖。运行记录只写忽略的 `target/`。
