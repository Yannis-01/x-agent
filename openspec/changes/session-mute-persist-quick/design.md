## Context

基线分支上，`Message` 已改为按类别区分的枚举（`User`/`Assistant`/`Tool`/`System`/`Attachment`/`Extension`/`CompactBoundary`/`RevertBoundary`），消息头 `MessageHead` 集中承载 `id`、`uuid`、`timestamp`、`is_persist`、`is_mute`、`meta`；`codec::message_entry` 按变体分别写信封或提供方条目，`codec::restored_head` 反向还原消息头。事件抑制与消息接口过滤已在基线实现，但 `restored_head` 仍把 `is_mute` 硬编码为 `false`，`message_entry` 也从不写这个标记，重启后静音消息就退化成普通消息。

用户要求静音标记落盘，使「不为外界感知」的语义跨重启成立。

### 横切约定

`TranscriptMessageInput` 的 `meta` 是 `#[serde(flatten)]`，元数据直接落在条目顶层，因此新增字段不需要改外部契约仓（CodeAgentContracts）的类型。新增解释性注释使用中文。日志、错误码、事件形状与接口形状均不变。

## Goals / Non-Goals

目标：静音标记随转录落盘，进程重启后仍然生效；不改变任何既有条目的序列化结果。

非目标：不改事件抑制与消息接口过滤（基线已实现）；不改模型上下文（仍包含静音消息）；不改导出、分支、历史与搜索等其它读取面；不改契约类型与数据库结构。

## Decisions

### 文件结构

| 文件 | 职责 | 依据 |
|---|---|---|
| crates/core/plugins/context-management/session-management/src/codeagent/session/codec.rs | `message_entry` 在统一的消息头元数据上写顶层 `isMute`；`restored_head` 经 `entry_is_mute` 读回；`message_meta` 的 `STRUCTURAL` 收录该键以免污染 `MessageHead.meta` | specs/session-messages/spec.md |
| crates/core/plugins/context-management/session-management/src/codeagent/session/message_api.rs | 模块文档补充「标记随条目落盘」 | 同上 |
| crates/core/plugins/context-management/session-management/tests/unit/codeagent/session/codec/tests.rs | 顶层键名、往返、附件类别、外部蛇形写法与 meta 不泄漏 | 同上 |
| crates/core/plugins/context-management/session-management/tests/integration/codeagent_session.rs | 关闭重开后标记保留（追加与 op 内联两条写入路径） | 同上 |

上表 Rust 相对路径均位于仓库根下。`plugin/codeagent/session_http.rs` 不改动：基线已经过滤静音消息并有 `muted_messages_are_not_listed` 覆盖。测试按仓库规则放在各 crate 与 `src/` 同级的 `tests/`。

### 落盘形态

条目顶层新增布尔字段 `isMute`，与基线既有顶层布尔 `isCompactSummary` 同形。只写 `true`；非静音不写该键，缺省即非静音，既有转录逐字不变。

写入点在 `message_entry` 拿到 `message.head()` 之后、按变体分派之前，因此八种变体（含 `System`、`Attachment`、`Extension`、两个边界）共用同一处逻辑，不需要每个分支重复。写入前先清掉 meta 里可能残留的 `isMute`/`is_mute`，保证「顶层出现 `isMute` 当且仅当消息静音」是唯一事实源。

### 读取形态

`restored_head` 用 `entry_is_mute` 取值：`isMute` 优先、兼容蛇形 `is_mute`、缺省 `false`。`message_meta` 的 `STRUCTURAL` 列表加入这两个键，使它们不会被当成扩展元数据收回 `MessageHead.meta`。

恢复链路不需要额外改动：追加条目与编辑类写入的内联消息都经 `project` 投影，最终都走 `restored_head`。

## Test Design

| 场景 | 输入及字面量期望 | 测试 |
|---|---|---|
| 顶层键名 | `is_mute=true` 的 user 消息；条目顶层 `isMute == true`，信封内不出现；非静音条目无该键 | codec::muted_message_is_marked_at_the_entry_top_level |
| 往返与 meta | 同上消息经 `project` 回来 `head().is_mute == true`，`meta` 不含 `isMute` | codec::mute_round_trips_and_stays_out_of_the_message_meta |
| 附件类别 | 静音文本附件；条目顶层同时有 `isMute` 与提供方字段，投影仍是 `Message::Attachment` | codec::a_muted_attachment_keeps_its_marker |
| 外部蛇形写法 | 盘上条目补 `is_mute: true`；投影为静音且不进 meta | codec::foreign_snake_case_mute_flag_is_honored |
| 追加后重开 | 追加 1 条普通 + 1 条静音，关闭重开后视图两条都在，标记保留 | a_muted_message_keeps_its_marker_after_the_transcript_reloads |
| op 内联后重开 | `insert_message` 写入静音消息，重开后仍静音 | a_muted_message_inserted_by_an_edit_keeps_its_marker_after_reload |

## Validation

执行 `cargo fmt -p codeagent-plugin-session-management --check`、`cargo clippy -p codeagent-plugin-session-management --all-targets`、`cargo doc -p codeagent-plugin-session-management --no-deps`、`cargo check -p codeagent-plugin-session-management --all-targets --locked`，以及 `cargo test -p codeagent-plugin-session-management` 全量回归。工作区全量 `cargo check --workspace --all-targets --locked` 依赖被忽略的生成物 `clients/agent-client-sdk/rust/src/gen/`，本轮环境未生成，以目标 crate 与 `core-bootstrap --lib` 覆盖。运行记录只写忽略的 `target/`。
