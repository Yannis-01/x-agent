# SSE 总线信封路由统一 — Phase 1(契约 + 发布器 + 试点)Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 建立「插件 emit `EventEnvelope<Value>` → 插件注册路由映射 → journal 存信封 → 发送前翻译对外名/形」的统一通道,并以 `todo.updated` 端到端验证,旧格式记录回放不变。

**Architecture:** `EventMapping` 增加信封路由构造形态(闭包只做 scope 路由,载荷透传);`Notification` 携带信封,`Publisher` 以信封 uuid 作发布键、信封整只落 journal;读侧零改动(试点事件名与载荷均为直通)。试点之外的全部迁移属于后续阶段(见文末 Roadmap)。

**Tech Stack:** Rust, cordis-plugin-sdk / cordis-rs, core-domain-events `EventEnvelope`, core-contracts `PublicEventEnvelope` / `EventAppendInput`, agent-event-journal。

**Spec:** 本计划头部「设计决议」即规格;信封外层先例见 `openspec/changes/context-event-envelope-quick/design.md`。

### 设计决议(本计划的规格,执行者不得偏离)

1. 所有 SSE 事件的 Cordis `Event::Args` 统一为 `core_domain_events::EventEnvelope<serde_json::Value>`;发布方在 emit 前完成载荷定稿。
2. `EventMapping` 是注册路由器:闭包 `&EventEnvelope<Value> -> Option<NotificationScope>`,只读外层 session/workspace 决定路由,不重建载荷。
3. journal 存信封:journal 记录的 `envelope` 字段为真实 `PublicEventEnvelope`,发布键 = `{信封 uuid}:{接收者}`(按接收者幂等)。
4. 对外名与对外形状在 SSE 发送前翻译(方案 A):Phase 1 试点为直通(域名 == 公开名,载荷 == wire 形状),翻译表扩展属 Phase 2。
5. 信封合法性由 journal 既有校验兜底(uuid 36 位 v4/v7、RFC3339 时间戳、version "v1"、envelope 与 input 字段一致、visibility Public)。

## Global Constraints

- 提交标题 `[Feature] 一句话描述`;提交体按 `.gitmessage` 模板(六字段字面星号包裹,`*Refs / Closes：*` 可留空),结尾加 `Co-Authored-By: Claude Code <noreply@anthropic.com>`。
- 测试只放 `tests/`(单元测试在 `tests/unit/` 按源模块相对路径,经 `#[cfg(test)] #[path]` 挂入源模块;集成测试在 `tests/` 顶层);`src/` 禁止内联测试用例。
- Cordis 服务调用走 `get` + `call`/`call_async`;禁止 `lookup_service`/`try_service`/`peek_service`。
- 日志不记载荷、信封内容或 uuid 值。
- 每个任务提交前:`cargo check --workspace --all-targets --locked`、`python -B scripts/check_test_layout.py`、`python -B scripts/check_plugin_boundaries.py`。
- 外部仓(CodeAgentContracts)不改;本计划只动本仓 crate。

## Review Focus

1. 伪造信封(uuid 非 v4/v7、时间戳非 RFC3339、version ≠ "v1")→ journal 拒绝且不落盘 — Task 2 测试 `rejects_invalid_envelope`。
2. 闭包与信封不一致(payload 或 event_type 被篡改)→ 发布前拒绝 — Task 2 测试 `rejects_tampered_projection`。
3. 同一事实重发(同 uuid 同接收者)→ 按发布键去重,journal 不重复落盘 — Task 2 测试 `dedups_on_republish`。
4. 混合账本:旧记录(envelope None)与新信封记录读侧输出一致(仅 uuid 允许不同)— Task 4 测试 `mixed_journal_replays_consistently`。
5. 未绑定会话 → `InvalidContext`、不落盘、不 panic,与迁移前行为一致 — Task 3 集成测试既有断言(`journal.position() == 1`)保持通过。

---

### Task 1: 契约 — EventMapping 信封路由形态

**Files:**
- Modify: `crates/core/contracts/core-runtime-services/src/public_events.rs`
- Modify: `crates/core/contracts/core-runtime-services/Cargo.toml`(新增 `core-domain-events = { workspace = true }`、`serde_json`)
- Test: `crates/core/contracts/core-runtime-services/tests/unit/public_events.rs`(新建,经 `#[path]` 挂入)

**Interfaces:**
- Produces: `Notification` 新增公共字段 `pub envelope: Option<core_contracts::sse_event::PublicEventEnvelope>`(其余字段不变;Phase 2 迁移将改写大多数字面量构造)。
- Produces: `impl<E: Event<Args = EventEnvelope<Value>, Output = ()>> EventMapping<E>` 上的新构造:

```rust
pub fn envelope(
    name: &'static str,
    outputs: &'static [&'static str],
    visibility: EventVisibility,
    route: impl Fn(&EventEnvelope<Value>) -> Option<NotificationScope> + Send + Sync + 'static,
) -> Self
```

投影语义:`route(envelope)` 为 `Some(scope)` 时返回恰好一条 `Notification { event_type: E::NAME, scope, parent_session_id: None, payload: envelope.properties.clone(), envelope: Some(public_envelope(envelope)) }`;`None` 时零条。`outputs` 应为 `[E::NAME]`(由 `subscribe` 的声明类型检查在运行时兜底)。
- Produces(本 crate 私有):`fn public_envelope(envelope: &EventEnvelope<Value>) -> PublicEventEnvelope` — 逐字段复制 uuid/type/timestamp/source/meta/version/session_id/workspace/properties,`visibility` 固定 Public,`version` 缺省时写 `"v1"`。

- [ ] **Step 1: 写失败测试**

`tests/unit/public_events.rs`:`#[path]` 挂入 `src/public_events.rs` 底部(`#[cfg(test)] #[path = "../tests/unit/public_events.rs"] mod tests;`)。测试自建一个 `Event`(NAME = "test.envelope",Args = `EventEnvelope<Value>`)、一个记录型 `PublicEventMappingRegistrar`(调 `ErasedMapping::subscribe(context, &publisher)`,publisher 为记录 `(Notification, EventVisibility)` 的 mock `PublicEventPublisher`)。用 `cordis_rs::Runtime` 挂 registrar、`context.dispatch::<E>` 发一条带 uuid/timestamp/session_id 的信封,断言 mock 捕获到:1 条 Notification;`event_type == "test.envelope"`;`payload == envelope.properties`;`envelope` 为 Some 且 uuid/type/session_id 与所发信封一致;`scope == NotificationScope::Session { "s1" }`。再发一条 `route` 返回 None 的信封,断言捕获数不变。

- [ ] **Step 2: 运行确认失败**

Run: `cargo test -p core-runtime-services --lib public_events`
Expected: 编译失败(`EventMapping::envelope` 不存在、`Notification` 无 `envelope` 字段)。

- [ ] **Step 3: 实现契约改动**

`Notification` 加字段;实现 `EventMapping::envelope` 与私有 `public_envelope`(借 `serde_json::to_value` 不需要——payload 已是 Value,直接 clone)。随后全仓机械补字段:`grep -rln "Notification {" crates/` 命中的每个构造字面量补一行 `envelope: None,`(约 13 个文件 50 处,含各插件 `tests/` 内的构造;以 `cargo check --workspace --all-targets` 收敛)。

- [ ] **Step 4: 运行确认通过**

Run: `cargo test -p core-runtime-services --lib public_events && cargo check --workspace --all-targets --locked`
Expected: 新测试 PASS,全仓编译通过。

- [ ] **Step 5: 提交**

标题 `[Feature] 公开事件契约增加信封路由映射形态`,正文按 `.gitmessage` 模板(验证方式勾单元测试,覆盖场景填路由与透传,异常/边界填 route None 与未声明输出),结尾 `Co-Authored-By: Claude Code <noreply@anthropic.com>`。

### Task 2: Publisher 信封透传与发布键

**Files:**
- Modify: `crates/core/plugins/interfaces-and-services/sdk-integration/src/plugin/public_events.rs`
- Test: `crates/core/plugins/interfaces-and-services/sdk-integration/tests/unit/plugin/public_events/tests.rs`(新建,`#[cfg(test)] #[path = "../../tests/unit/plugin/public_events/tests.rs"] mod tests;` 挂入 `src/plugin/public_events.rs` 底部)

**Interfaces:**
- Consumes: Task 1 的 `Notification.envelope` 字段与语义。
- Produces: `Publisher::publish` 行为变更(私有实现,外部接口不变):
  - `notification.envelope` 为 `Some(envelope)` 时:先校验 `envelope.r#type == notification.event_type` 且 `envelope.properties == notification.payload`,不符返回 `EventAppendError::InvalidContext`;按 scope 解析接收 binding(沿用既有逻辑);对每个 binding 克隆信封并把 `session_id` 设为该接收者(Process 作用域要求信封 `session_id` 为 `None`);发布键 = `format!("{}:{}", envelope.uuid, 接收者会话或 "process")`;`EventAppendInput { event_type: envelope.r#type.clone(), session_id: 接收者, parent_session_id: notification.parent_session_id.clone(), payload: envelope.properties.clone(), envelope: Some(克隆后的信封) }` 经 `binding.publish_input` 发出;不再消耗 `sequence`。
  - `envelope` 为 `None` 时:走既有 identity:sequence 路径,行为不变。

- [ ] **Step 1: 写失败测试**

测试按 `tool-task-list/tests/public_events.rs:62-134` 的挂载模式在本 crate 内搭 `Runtime` + `EventScopesPlugin` + `SseEventBusPlugin`(临时 journal)+ `PublicEventAdaptersPlugin`,绑一个会话,再经 `PublicEventMappingService` 登记一条 Task 1 的信封路由映射(测试事件 NAME = "test.envelope")。五个用例:
1. `publishes_envelope_with_uuid_key`:发信封 → journal 恰 1 条记录,`records[0].event.envelope` 为 Some 且 uuid/session_id 与所发一致;重复发布同一信封(同 uuid 同会话)→ journal 仍 1 条(重发拿回原回执,`journal.position()` 不变)。
2. `rejects_invalid_envelope`:uuid 改成 36 位但版本位非 4/7(如全 `0`,仅第 15 位字符替换)→ publish 返回 Err,`journal.position()` 不变。
3. `rejects_tampered_projection`:构造 `Notification` 使 payload 与信封 properties 不等 → Err InvalidContext,不落盘。
4. `broadcasts_workspace_envelope`:Workspace scope 下两个已绑定会话 → 2 条记录,各带自己 session_id、共享同一 uuid。
5. `preserves_legacy_path`:envelope None 的旧式 Notification(直接 append 或旧映射)照旧落盘,记录 envelope 为 None。

- [ ] **Step 2: 运行确认失败**

Run: `cargo test -p codeagent-plugin-sdk-integration --lib plugin::public_events`
Expected: 用例 1-4 失败(信封未透传/键为 identity:sequence/无校验)。

- [ ] **Step 3: 实现信封发布路径**

在 `Publisher::publish` 顶部按 Interfaces 分支实现;校验失败早退;复用既有 binding 解析与错误映射。不做任何日志字段新增(拒绝原因只走返回值)。

- [ ] **Step 4: 运行确认通过**

Run: `cargo test -p codeagent-plugin-sdk-integration --lib plugin::public_events && cargo test -p codeagent-plugin-sdk-integration`
Expected: 新用例 PASS,crate 其余测试不回归。

- [ ] **Step 5: 提交**

标题 `[Feature] 公开事件发布器透传信封并以信封标识去重`,模板正文,结尾署名行同前。

### Task 3: 试点 — tool-task-list 迁移信封事件

**Files:**
- Modify: `crates/core/plugins/tools-and-extensions/tool-task-list/src/events.rs:52-56`(`TodoUpdated::Args` 改 `EventEnvelope<Value>`)
- Create: `crates/core/plugins/tools-and-extensions/tool-task-list/src/plugin/event_envelope.rs`
- Modify: `crates/core/plugins/tools-and-extensions/tool-task-list/src/plugin.rs`(mod 声明、`CordisTodoEvents::updated` 组装信封)
- Modify: `crates/core/plugins/tools-and-extensions/tool-task-list/src/plugin/public_events.rs`(改路由映射)
- Test: `crates/core/plugins/tools-and-extensions/tool-task-list/tests/public_events.rs`(改写);同 grep 命中的其他 `TodoUpdated` 分发点(`tests/contract.rs`、`tests/plugin.rs`、`tests/support/fixture.rs` 中如有)

**Interfaces:**
- Consumes: Task 1 `EventMapping::envelope`、Task 2 信封发布路径。
- Produces: `plugin/event_envelope.rs` 的 `pub(super) fn envelope(properties: &TodoUpdatedProperties) -> EventEnvelope<Value>` — type 取 `TodoUpdated::NAME`,source 常量 `"tool-task-list"`,session_id 取 `properties.session_id`,uuid/timestamp 复制 `hook-management/src/plugin/hook_envelope.rs` 的 UUIDv7 布局与 RFC3339 毫秒实现(journal 校验要求 uuid[14] ∈ '4'|'7')。

- [ ] **Step 1: 改写集成测试(先失败)**

`tests/public_events.rs` 的 `registers_todo_mappings_and_publishes_public_events`:分发处改为构造 `EventEnvelope<Value>`(uuid/timestamp 走 `plugin` 内新辅助或测试内同构实现,`session_id` 填入外层);保留既有公开载荷断言逐字节不变(`records[0].event.event_type == "todo.updated"`、payload 等于现行 JSON);新增断言 `records[0].event.envelope` 为 Some 且 `session_id == "bound"`;未绑定会话的分发后 `journal.position() == 1` 断言保持。

- [ ] **Step 2: 运行确认失败**

Run: `cargo test -p codeagent-plugin-tool-task-list --test public_events`
Expected: 编译失败(`TodoUpdated::Args` 仍是 `TodoUpdatedProperties`)。

- [ ] **Step 3: 实现迁移**

`events.rs`:`type Args = EventEnvelope<Value>`(引入 `core_domain_events::EventEnvelope`、`serde_json::Value`);`TodoUpdatedProperties` 原样保留(wire 载荷需要 `sessionID`,试点不做载荷去重)。`plugin/event_envelope.rs`:按 Interfaces 实现。`plugin.rs`:`CordisTodoEvents::updated` 先 `serde_json::to_value(&event)` 再组装信封、`emit::<TodoUpdated, _>(&self.0, envelope)`(emit 辅助签名不变,Args 即信封)。`public_events.rs`:替换为 `EventMapping::<TodoUpdated>::envelope("todo_updated", &["todo.updated"], EventVisibility::Workspace, |envelope| Some(NotificationScope::Session { session_id: envelope.session_id.clone()? }))`。其余 grep 命中的分发点全部改为信封形态。

- [ ] **Step 4: 运行确认通过**

Run: `cargo test -p codeagent-plugin-tool-task-list && cargo test -p codeagent-plugin-sdk-integration`
Expected: 全部 PASS(含既有 `contract.rs`、`plugin.rs` 套件)。

- [ ] **Step 5: 提交**

标题 `[Feature] 待办事件迁移为信封路由公开投影`,模板正文,结尾署名行同前。

### Task 4: 混合账本回放兼容

**Files:**
- Test: `crates/core/plugins/interfaces-and-services/sdk-integration/tests/unit/plugin/sse_event_bus/mixed_replay.rs`(新建,`#[cfg(test)] #[path = "../../tests/unit/plugin/sse_event_bus/mixed_replay.rs"] mod mixed_replay_tests;` 挂入 `src/plugin/sse_event_bus.rs` 底部)

**Interfaces:**
- Consumes: `SseEventBusService::{append, journal, convert_output}`、`core_contracts::sse_event::{EventAppendInput, PublicEventEnvelope}`(含 `EventAppendInput::from_envelope`)、`sdk_integration_contracts::services::sse_output::SseOutputFrame::Data`。

- [ ] **Step 1: 写测试**

`mixed_journal_replays_consistently`:挂最小 `SseEventBusService`(临时 journal,`register_catalog("todo.updated", EventVisibility::Workspace)`);先 append 一条旧式记录(`EventAppendInput::new("todo.updated", Some("s1"), payload)`,envelope None),再 append 一条信封记录(`EventAppendInput::from_envelope(合法信封,`type "todo.updated"、同 payload、session "s1")`)。读回 journal 两条记录,各包成 `SseOutputFrame::Data{event: 记录的 envelope, fact_id: 事件 id, parent_session_id: None, global: false}` 过 `convert_output`:断言两帧的 `event` 类型与 `properties` 完全一致,仅 uuid 允许不同(旧记录读侧合成信封)。另断言信封记录的 `records[0].event.envelope` 为 Some、旧记录为 None。

- [ ] **Step 2: 运行(预期直接通过 — 兼容性守护测试)**

Run: `cargo test -p codeagent-plugin-sdk-integration --lib plugin::sse_event_bus::mixed_replay_tests`
Expected: PASS。若失败,说明 Task 1/2 破坏了旧路径,回头修实现而不是改测试。

- [ ] **Step 3: 全量门禁并提交**

Run: `cargo check --workspace --all-targets --locked && python -B scripts/check_test_layout.py && python -B scripts/check_plugin_boundaries.py && cargo test -p core-runtime-services -p codeagent-plugin-sdk-integration -p codeagent-plugin-tool-task-list`
Expected: 全部通过。
提交标题 `[Other] 增加混合账本回放兼容守护测试`,模板正文,结尾署名行同前。

---

## Roadmap(后续独立计划,不在本计划内)

- **Phase 2 — 逐插件迁移(49 条映射)**:各映射改 `EventMapping::envelope` 路由,整形函数(如 `reply_started_info`、`session_info`)迁入 sdk-integration 读侧 `EVENT_ADAPTERS`(表从 13 条扩到全覆盖,键为领域名);按业务域拆多份计划。
- **Phase 3 — ingress 退役(8 个领域事件)**:`EventMapping` 增加 progress 挂点承接 `AcceptedProgress` 实时预览;总线自挂监听删除;agent-runtime 事件信封统一到 `core_domain_events::EventEnvelope`;未绑定会话行为对齐(静默+原因 vs 报错);逐 token 热路径压测。
- **Phase 4 — 旁路退役**:hook 两条(退役 RuntimePublicEvents 三件套)、进程级 4 个(发射方改 emit 信封事件)、kernel 5 个(白名单投影器保留在 emit 前,`SsePublicationBus` 接缝删除,幂等交给信封 uuid)。
