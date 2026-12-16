# session-management 通知事件的统一命名与外层

## Context

`session-management` 插件把业务放在 `src/codeagent/<组件>/`，Cordis 接线放在 `src/plugin/codeagent/<组件>.rs`。组件发布的事件分两处定义：本仓 `crates/core/contracts/context-management-contracts`（压缩、元数据、回退、文件历史、worktree、cwd、用量、循环检测、waterfall 挂载点共 27 个），以及外部仓 CodeAgentContracts 的 `context-management-contracts`（`session/created`、`session/state-restored`、`session/next/closed`、`session/next/deleted`、`message/created` 共 5 个，经 `context-management-external-contracts` 引入）。

工作区已有统一外层的参考实现：`permission-contracts` 的 `public_notification!`（`Args = EventEnvelope<Properties>`，契约不生成标识）、`hook-management` 的 `plugin/hook_envelope.rs`（发布方生成 UUIDv7 布局标识与 RFC 3339 毫秒时间）。`core-domain-events::EventEnvelope<P>` 外层带 `uuid`、`type`、`timestamp`、`source`、`session_id`、`workspace`、`properties`，并明确「waterfall 不使用这个外层」。

### 横切约定

策略: 自主设计
参考源: `hook-management/src/plugin/hook_envelope.rs`（外层组装）；`permission-contracts/src/events.rs`（`Args = EventEnvelope<Properties>` 写法）；`hook-management-contracts/src/services.rs`（`hook-management/session.hook_execution` 命名）。

- 外部契约仓改动只在 `crates/context-management-contracts`，基于本仓 `Cargo.lock` 锁定的提交 `d25c69d` 开分支，避免夹带 master 其他变更。
- 本仓契约与插件改动只在 `context-management` 目录；订阅方按用户许可同步修改，只改事件接线，不改业务逻辑。
- 插件只使用 `cordis-plugin-sdk`；标识与时间戳在发布方生成，契约不读进程信息。
- 日志不新增字段；发布失败仍只记 warn。
- 测试放在 crate 的 `tests/`；数值字面量带类型后缀；生产代码不新增 `unwrap` / `expect`。

## Goals / Non-Goals

目标：`codeagent` 组件发布的全部 Cordis 事件采用 `session-management/<原名称>`；通知事件的会话归属从载荷内层移到统一外层；发布方用统一方式生成外层；订阅方用统一方式读取会话；对外 SSE 事件名与形状不变。

边界：不改 waterfall 事件的 `Args`；不改 `session/start`、`session/restored`、`session/activity-*`（不是 `codeagent` 组件发布）；不把 `cwd` 迁到外层 `workspace`（外层 `workspace` 语义是目录归属，`cwd: PathBuf` 是业务属性，保持原样）；不重构 `hook-management` 的外层组装（后续可在契约仓抽公共实现）。

## Decisions

### 文件结构

路径缩写仅用于本表：X=`CodeAgentContracts/crates/context-management-contracts`，C=`crates/core/contracts/context-management-contracts`，S=`crates/core/plugins/context-management/session-management`。标「新」的文件为新增。

| 文件 | 职责 | 依据 | 归属任务 |
|---|---|---|---|
| X/src/session/session/events.rs | 5 个外部载荷去掉 `session_id` | D2 | 1.1 |
| X/src/session/service/session/events.rs | 5 个外部事件改名、`Args = EventEnvelope<T>` | D1、D2 | 1.1 |
| X/Cargo.toml | 新增 `core-domain-events` 依赖 | D2 | 1.1 |
| C/src/event_envelope.rs（新） | `SessionEventEnvelope` 读取辅助与 `EventEnvelope` 再导出 | D3 | 2.1 |
| C/src/lib.rs | 导出辅助模块 | D3 | 2.1 |
| C/src/**/events.rs、types.rs | 19 个通知事件改名、`Args = EventEnvelope<T>`、载荷去 `session_id`；新增 `MetaChangeAppliedPayload`；8 个 waterfall 事件改名 | D1、D2、D4 | 2.1 |
| C/tests/event_names.rs | 断言新事件名与 `Args` 外层 | D1 | 2.1 |
| S/src/codeagent/event_envelope.rs（新） | 发布方组装外层（标识、时间、来源、会话） | D5 | 3.1 |
| S/src/codeagent/{compact,compact_auto,compact_reactive,context}/… | 业务发射点改为外层 | D5 | 3.1 |
| S/src/codeagent/{session,file_backup,session_meta,session_revert}/events.rs | 端口签名把 `session_id` 提到参数 | D5 | 3.1 |
| S/src/plugin/codeagent/{session,file_backup,session_meta,session_meta_cwd,session_revert,session_worktree,context_loopdetect}.rs | 适配层用外层发布、按外层订阅 | D5 | 3.1 |
| S/src/plugin/codeagent/session/public_events.rs | SSE 投影改读外层 | D6 | 3.1 |
| S/tests/**、订阅方 crate 的 src 与 tests | 发布与订阅用例改用外层 | D2、D3 | 3.2、3.3 |
| Cargo.lock | 契约仓包指向新提交 | D7 | 4.1 |

### D1. 事件名加 `session-management/` 前缀

`NAME = "session-management/" + 原名称`，原名称一个字符不改，便于对照与检索：`session/created` → `session-management/session/created`，`compact/completed` → `session-management/compact/completed`，`pre/compact` → `session-management/pre/compact`。对外 SSE 事件名（`session.created`、`compact_boundary` 等）是另一套协议，不改。

### D2. 通知事件 `Args = EventEnvelope<T>`，`T` 去掉 `session_id`

27 个 `emit` 事件的 `Args` 改为 `EventEnvelope<T>`，`T` 是原载荷类型去掉 `session_id` 字段后的形态；类型名保持不变（`SessionClosedPayload` 仍是 `SessionClosedPayload`），避免为改一个字段引入一批同义类型。去掉后没有字段的原样保留为空结构体（`SessionDeletedPayload`、`FileHistoryUpdatedPayload`），给后续扩展留位置，序列化为 `{}`。

`cwd`、`previous_directory`、`worktree_path` 等路径字段是业务属性，不迁到外层 `workspace`：外层 `workspace` 是「事件属于哪个目录」的归属字符串，而这些字段带 `PathBuf` 语义且订阅方直接使用。

### D3. 订阅方从外层读取会话

`EventEnvelope` 是契约仓类型，本仓契约为 `EventEnvelope<P>` 提供扩展 trait `SessionEventEnvelope`，`session_id() -> SessionId`：外层填写了会话时返回类型化标识，没有填写时返回空标识（与 `SessionId::default` 一致，发布方总是填写）。再导出 `EventEnvelope`，订阅方 crate 不必各自新增 `core-domain-events` 依赖。

### D4. `post/session-meta-change` 使用独立的属性类型

`MetaChangePayload` 同时是 `pre/session-meta-change`（waterfall，`Args` 不变，订阅方需要 `session_id`）和 `post/session-meta-change`（通知）的载荷。为 post 新增 `MetaChangeAppliedPayload`（`MetaChangePayload` 去掉 `session_id`），并提供 `From<MetaChangePayload>`，适配层在发布 post 时转换；pre 不动。

### D5. 发布方统一组装外层

插件内新增 `codeagent::event_envelope`：`envelope_for::<E, _>(session_id, properties) -> E::Args`，要求 `E: Event<Args = EventEnvelope<P>, Output = ()>`，事件名取 `E::NAME`，`source` 固定 `session-management`，`session_id` 写外层。标识与时间沿用 `hook_envelope.rs` 的 UUIDv7 布局与 RFC 3339 毫秒实现（契约仓暂无公共实现，后续抽到 `core-domain-events` 后替换）。

业务模块里直接持有 `PluginRunContext` 的发射点（`compact`、`compact_auto`、`compact_reactive`、`context/usage`）调用该辅助；通过端口发布的组件把 `session_id` 作为端口方法的独立参数（`SessionEventSink`、`MetaEventPort`、`RevertEventPort`；`FileBackupEvents` 已是如此），适配层统一组装。这样测试里的记录型假件仍能直接断言会话与属性，不依赖外层细节。

同一模块提供 `unpack(envelope) -> (SessionId, P)` 供订阅方取回外层会话与业务属性（二者都取得所有权，便于搬进异步块）；`SessionEventSink`、`MetaEventPort`、`RevertEventPort`、`CwdEventSink` 与 worktree 宿主端口的事件方法都把 `session_id` 作为独立参数。

### D6. SSE 投影从外层取会话

`public_events.rs` 的 `EventMapping` 投影改为接收 `&EventEnvelope<P>`：`sessionID`、通知作用域与会话登记取外层会话，其余字段取 `properties`。SSE 载荷形状与事件名不变。

### D7. 契约仓提交与锁定

契约仓基于 `d25c69d` 开分支提交并推送；本仓 `Cargo.lock` 中所有 CodeAgentContracts 包统一改指向新提交（树等于 `d25c69d` 加本次改动，不夹带其他变更）。合入 master 后由依赖刷新回到默认分支。

## Risks / Trade-offs

- 外部契约仓的 5 个载荷去掉 `session_id` 是对契约使用方的破坏性变更：CodeAgentCore 内订阅方本次一并改完；CodeAgentTUI、CLI 等其他使用方需要在升级契约时同步改用外层会话。
- 外层组装与 `hook_envelope.rs` 存在重复：两处各自受插件边界约束，公共实现需落在契约仓，列为后续项。
- 事件名变化影响以字符串订阅或记录事件名的排障工具；工作区内没有按字符串订阅这些事件的代码，日志不记录事件名。

## Migration Plan

契约仓先合入；本仓在同一提交里完成发布方与全部订阅方迁移，不存在两个事件名并存的中间态。无数据迁移：事件不落盘。

## Open Questions

无。
