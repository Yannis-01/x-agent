# 静默 fork 的事件可见性

> 状态：**已实现**（2026-12-21，已 rebase 到最新 master），随本文件一并提交代码与回归测试
> 关联：[SSE 事件总线](sse-event-bus.md) · [插件边界](plugin-boundaries.md)

## 1. 问题

静默 fork（`SubagentForm::SilentFork`）派生出的子会话只存在于进程内存：不写转录、不写
`agent-<id>.meta.json`、不登记任务、不出现在会话列表里（见
[fork.rs](../crates/core/plugins/execution-and-scheduling/subagent/src/subagent/execution/forms/fork.rs) 模块文档）。
但它的事件此前仍按普通会话发布到公开事件日志，于是：

- 客户端收到一个 `session.created`，点进去却是空会话（幽灵会话）；
- 之后每条 `message.updated` / `message.part.delta`（每个 token 一条）都会推给同一工作区的所有 SSE 订阅者；
- 这些事件永久占用 journal 的保留预算（默认 24 小时 / 2 GB），还会唤醒所有订阅者。

也就是说，静默 fork 只做到了**不落盘**，没有做到**对外不可见**。

## 2. 方案一句话

> 标记打在「会话绑定」上，不打在事件上；事件照常发，公共出口看到标记就不往外发。

```
任何插件发事件（只带会话 ID，它不需要知道"静默"）
        │
        ▼
   ┌──────────────────────┐
   │  公共出口             │  ← 只改出口，业务插件零改动
   │  拿会话 ID 查绑定     │
   └──────────────────────┘
        │                    │
   公开                    静默
        │                    │
   写 journal → SSE 推送    直接丢弃（不写日志、不推送）
```

「会话绑定」就是 `EventScopesService` 里的目录记录：每次打开会话写一条
`会话 ID → {工作区, 代次, 可见性}`。本次只往这条记录加了一个 `SessionVisibility` 字段。

## 3. 被否决的方案：会话 ID 加 `silent-` 前缀 + SSE 读侧过滤

三个层面都不成立。

### 3.1 会话 ID 的形状是硬契约

- 契约层唯一实现 [validation.rs:40](../crates/core/contracts/context-management-contracts/src/validation.rs#L40)：
  必须是 36 字符、`8-4-4-4-12` 全十六进制，否则返回 `TranscriptError::BackendUnavailable`；
  转录布局在拼路径前强制调用（[layout.rs:27](../crates/core/plugins/context-management/session-management/src/codeagent/transcript_jsonl/layout.rs#L27)）。
- HTTP 端点用它拒绝非法 ID：[session_view.rs:19](../crates/core/plugins/context-management/session-management/src/plugin/codeagent/session_view.rs#L19)。
- 静默 fork 的子会话 ID **同时就是子代理标识**：
  [fork.rs:332](../crates/core/plugins/execution-and-scheduling/subagent/src/subagent/execution/forms/fork.rs#L332) `AgentId::from(child_session_id)`、
  [fork.rs:363](../crates/core/plugins/execution-and-scheduling/subagent/src/subagent/execution/forms/fork.rs#L363) `RuntimeAgentId::from(...)`；
  代理文件名校验只允许 `[0-9a-fA-F-]`（[layout.rs:38](../crates/core/plugins/context-management/session-management/src/codeagent/transcript_jsonl/layout.rs#L38)）。

更危险的是会形成**半套契约**：创建路径不校验形状
（[lifecycle.rs:129](../crates/core/plugins/context-management/session-management/src/codeagent/session/lifecycle.rs#L129)），
且 `POST /session` 允许客户端自带 ID
（[session.rs:141](../crates/core/plugins/session-controller/src/api/session.rs#L141)）。
于是不落盘的静默会话带前缀能"跑通"，一旦有代码碰转录、文件备份、媒体或元数据就炸，
**可见性还会变成由不可信输入决定**：任何客户端给自己会话命名 `silent-xxx` 就能把事件静默掉。

### 3.2 SSE 层没有会话级视图，过滤位置不存在

- 事件日志的读取视图只有 `{global, workspace}`（[lib.rs:59](../crates/common/event-journal/src/lib.rs#L59)）；
  `sse_stream` 按工作区读，根本不看 session。
- 出口有两条，必须都改：日志回放
  （[sse_stream.rs:154-204](../crates/core/plugins/interfaces-and-services/sdk-integration/src/plugin/sse_event_bus/sse_stream.rs#L154-L204)）
  和实时预览广播
  （[sse_stream.rs:290-298](../crates/core/plugins/interfaces-and-services/sdk-integration/src/plugin/sse_event_bus/sse_stream.rs#L290-L298)、
  [service.rs:172](../crates/core/plugins/interfaces-and-services/sdk-integration/src/plugin/sse_event_bus/service.rs#L172)）。
  预览那条不写日志、不推进游标，最容易漏。
- 游标语义要重定义：被过滤的记录必须推进 `position`/`scanned`（参考
  [sse_stream.rs:174-189](../crates/core/plugins/interfaces-and-services/sdk-integration/src/plugin/sse_event_bus/sse_stream.rs#L174-L189) 的
  `InvalidEnvelope` 分支），否则回放自旋；推进后客户端看到的是"有洞的序号"。
- 成本一点没省：token 级增量照样落 journal、照样唤醒订阅者。
- 每个出口都要重复一遍：SDK 投影、各协议兼容适配器、将来任何新客户端。
- 语义矛盾：journal 里仍留有"永不该被看到"的事件，而静默形态的承诺是**不落盘、不可见**。

## 4. 采纳方案：绑定级可见位 + 出口判定

### 4.1 原则

1. **状态放在已有的权威位置。** 静默性已经存在：`SessionEntry.disable_persistence`
   （[fork.rs:340](../crates/core/plugins/execution-and-scheduling/subagent/src/subagent/execution/forms/fork.rs#L340)），
   查询入口 `SessionApi::is_persistence_disabled`
   （[lifecycle.rs:703](../crates/core/plugins/context-management/session-management/src/codeagent/session/lifecycle.rs#L703)）。
2. **判定只发生在公共出口**，业务插件不改发布代码。
3. **不反查业务存储。** 出口只读「宿主签发的绑定」（事件目录），这正是该目录的既有职责
   （[public_events.rs:47](../crates/core/plugins/interfaces-and-services/sdk-integration/src/plugin/public_events.rs#L47)）。

### 4.2 两条出口

| 出口 | 谁的事件走这里 | 位置 | 抑制形态 |
|---|---|---|---|
| ① 映射层 | 会话、权限、任务、工具等几乎所有插件 | `sdk-integration/.../public_events.rs` `Publisher::publish_envelope` | 直接 `Ok(())`（与"对内可见的信封静默跳过"同形，见 [core-runtime-services/public_events.rs:250-253](../crates/core/contracts/core-runtime-services/src/public_events.rs#L250-L253)） |
| ② 内核 durable | 模型消息、流式增量、回合、审批 | `agent-kernel/src/publish/sink.rs` `publish_durable` | 抑制回执 `journal_identity: None`（与"未登记类型"同形，见 [sink.rs:251-262](../crates/core/plugins/execution-and-scheduling/agent-kernel/src/publish/sink.rs#L251-L262)） |

出口② 走 `SseEventSink → SsePublicationBus → 作用域绑定 → 桥接 → 总线`，**绕过映射层**，
所以不能只改出口①。

### 4.3 为什么不在总线入口统一判

`accept` 必须返回 `EventAppendReceipt { event: ServerEvent }`
（[service.rs:373-420](../crates/core/plugins/interfaces-and-services/sdk-integration/src/plugin/sse_event_bus/service.rs#L373-L420)），
没有"已抑制"变体。在入口抑制要么伪造 `ServerEvent`，要么修改外部契约仓的 receipt 类型。
放在出口上，每个出口都有现成的抑制形态，**不动契约仓**。

## 5. 实现（按落地顺序）

### 5.1 可见性类型与绑定字段

`crates/core/contracts/core-runtime-services/src/event_scopes.rs`：

```rust
/// 会话事件对公开事件日志的可见性，由会话所有者在绑定时声明。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SessionVisibility {
    /// 普通会话：事件照常写入公开事件日志并推送给客户端。
    #[default]
    Public,
    /// 静默会话（不落盘）：事件只属于进程内，不写入公开日志，也不推给客户端。
    Silent,
}

impl SessionVisibility {
    /// 是否允许事件进入公开事件日志。
    pub const fn is_public(self) -> bool { matches!(self, Self::Public) }
}

pub struct EventOrigin {
    // ... 原有字段
    /// 会话可见性；只有会话级绑定才可能是 `Silent`。
    pub visibility: SessionVisibility,
    // ... 原有字段
}
```

绑定上的入口：

```rust
impl EventScopeBinding {
    /// 会话可见性；不是会话级绑定时为 `Public`。
    pub fn visibility(&self) -> SessionVisibility { self.origin.visibility }

    /// 标记这条绑定的会话可见性；派生绑定（turn/agent/tool）自动继承。
    pub fn with_visibility(mut self, visibility: SessionVisibility) -> Self { ... }
}
```

`EventScopeRegistry::bind_session` 增加 `visibility` 参数；可见性是会话级事实，同一代次内
不允许被另一个调用方隐式改写（不一致按错误报告）。

### 5.2 目录实现

`crates/core/plugins/infrastructure/plugin-framework/src/plugin/event_scopes.rs`：

```rust
let binding = workspace
    .session(session.to_owned(), generation)
    .with_visibility(visibility);
```

同代次重复绑定时返回既有绑定；`workspace` / `process` 绑定保持默认的 `Public`。

### 5.3 会话插件盖章

`SessionEventSink::bind_scope` 增加 `disable_persistence: bool`（领域层的既有概念，不引入传输
类型），由 Cordis 适配器折算成可见性：

```rust
let visibility = if disable_persistence {
    SessionVisibility::Silent
} else {
    SessionVisibility::Public
};
scopes.bind_session(session, &workspace.to_string_lossy(), generation, visibility)?;
```

三个绑定点都传入条目上的真实值（`lifecycle.rs` 的 `register_created`、`register_in_memory`、`open`），
其中 `register_in_memory` 正是静默 fork 的唯一登记入口。

### 5.4 出口①：映射层

`sdk-integration/src/plugin/public_events.rs` 的 `publish_envelope`：会话级信封在解析绑定后，
`!visibility.is_public()` 直接 `Ok(())`，不再写日志。

幽灵 `session.created` 由此一并消失：它走的正是会话级信封，无需改会话插件的映射。

### 5.5 出口②：内核

`agent-kernel/src/publish/sink.rs` 增加宿主注入的谓词：

```rust
/// 判定会话是否静默（不落盘）：静默会话的持久事件不写 journal。
pub fn with_silent_sessions(
    mut self,
    silent_sessions: Option<Arc<dyn Fn(&str) -> bool + Send + Sync>>,
) -> Self;

/// 事件所属的会话是否静默：登记簿缺席或事件未登记会话时按普通会话处理。
fn is_silent_event(&self, event: &DurableEvent) -> bool;
```

`publish_durable` 在白名单闸门之后判定，命中则返回三个 journal 字段为空的抑制回执。

注意：内核发布时 `EventAppendInput.session_id` 是 `None`（会话归属由 `SsePublicationBus`
按工作区绑定解析），因此判定取的是 `LoopHostContexts` 里该 Turn／Run 登记的会话，而不是入参字段。

`AgentKernelEventSinkConfig` 增加 `silent_sessions` 字段；`core-bootstrap-agent-kernel` 用当前这代
会话服务装配谓词（`SessionApi::is_persistence_disabled`），agent-kernel 插件本身不依赖会话业务类型。

### 5.6 `cd` 改绑保持可见性

上游新增了 `cd` 之后按同代次改绑作用域的路径
（`session-management/src/plugin/codeagent/session_meta_cwd.rs`）。改绑前读出原绑定的可见性，
释放后以同一可见性重新绑定（失败回滚同样带可见性），否则静默会话 `cd` 一次就会变成对外可见。

## 6. 改动清单

| 层 | 文件 | 改动 |
|---|---|---|
| 契约 | `core-runtime-services/src/event_scopes.rs` | `SessionVisibility`、`EventOrigin.visibility`、`bind_session` 参数、`visibility()` / `with_visibility()` |
| 目录实现 | `plugin-framework/src/plugin/event_scopes.rs` | 落值 + 同代次一致性检查 |
| 会话 | `session-management`：`session/events.rs`、`plugin/codeagent/session.rs`、`session/lifecycle.rs`、`plugin/codeagent/session_meta_cwd.rs` | `bind_scope` 增加 `disable_persistence`，三个绑定点传值；`cd` 改绑沿用可见性 |
| 映射出口 | `sdk-integration/src/plugin/public_events.rs` | `publish_envelope` 早退 |
| 内核出口 | `agent-kernel/src/publish/sink.rs`、`plugin/event_sink.rs`；`bootstrap-agent-kernel/src/lib.rs` | 谓词注入 + durable 判定 |

生产代码约 100 行。

## 7. 验证

### 7.1 新增回归

| 位置 | 用例 | 断言 |
|---|---|---|
| `core-bootstrap-runtime`（`event_scopes`） | `session_visibility_is_declared_once_and_inherited` | 静默绑定可见性为 `Silent`；`turn/agent/tool` 派生绑定继承；同代次改写可见性报错；默认来源为 `Public` |
| `sdk-integration`（`public_events`） | `silent_session_envelope_is_not_journaled` | 静默会话信封发布后 journal 位置不变、工作区视图为空 |
| `agent-kernel`（`sdv_publication`） | `silent_session_publishes_no_durable_facts` | 抑制回执三字段为空、journal 不增长 |
| `agent-kernel`（`sdv_publication`） | `public_session_keeps_its_durable_facts` | 普通会话照旧写 journal（防误伤） |
| `session-management`（`integration`） | `an_in_memory_fork_writes_no_transcript_and_copies_the_source_view`（扩充） | 静默 fork 绑定时 `disable_persistence = true`；源会话为 `false` |

### 7.2 实际执行结果（rebase 后的提交状态）

- `cargo test -p codeagent-plugin-agent-kernel --test sdv_publication`：8 passed
- `cargo test -p codeagent-plugin-sdk-integration --lib silent`：2 passed（含新增用例）
- `cargo test -p core-bootstrap-runtime --lib session_visibility`：3 passed
- `python -B scripts/check_test_layout.py`、`check_plugin_boundaries.py`：通过
- 受 `bind_session` 签名影响的调用点全部同步（含上游新增的 `agent_kernel_sink`、
  `queue_projection`、`codeagent_session_meta_cwd` 测试）
- `session-management` 的 `integration` 目标在 rebase 后无法编译：该 crate 的测试引用了
  `codeagent_plugin_session_state`，但 Cargo.toml 未声明该 dev-dependency（见 §8）。
  静默 fork 的绑定位断言在 rebase 前（旧基线）跑过 6 passed，接线本身未变。

## 8. 本 checkout 的基线问题（与本次改动无关）

- `clients/agent-client-sdk/rust/src/gen/` 与 `contracts/openapi/*.json` 均未纳入版本管理，
  默认检出无法编译 `codeagent-sdk`。本次先跑
  `python -B scripts/export_openapi.py` 与 `python -B scripts/generate_rust_sdk.py --from-source`
  生成（两者都在 `.gitignore` 内）。
- 最新 master 上 `session-management` 与 `agent-kernel` 的部分测试目标引用了
  `codeagent_plugin_session_state`，但对应 `Cargo.toml` 没有该 dev-dependency，导致
  `--all-targets` 与这两个 crate 的部分测试目标无法编译。本次未改动这些文件。
- `cargo fmt --all` 在本机报 `os error 206`（路径过长，AGENTS.md 已记录）；逐文件 `rustfmt --check`
  显示存量差异不止一处，因此本次只按既有风格整理新增行，未对存量做全文件重排。

## 9. 风险与开放问题

- **绑定代次**：可见性随绑定建立，同一代次内不可变；`cd` 改绑显式沿用，其它改绑路径若出现，
  需要同样沿用。
- **内核判定依赖宿主登记簿**：`LoopHostContexts` 缺失或事件未登记 Turn／Run 时按普通会话处理，
  即"宁可多发、不误吞"。
- **入口一致性**：目前会话级公开事件只有映射层与内核两条路径；将来若新增第三条，需要一并判定。
- **契约归属**：`EventOrigin` / `EventScopeRegistry` 在本仓 `core-runtime-services`，不涉及外部契约仓；
  若将来把可见位下沉到 `EventAppendInput` 或信封，则属于跨仓变更。

## 10. 关键位置索引

| 概念 | 位置 |
|---|---|
| 可见性类型与绑定字段 | `core-runtime-services/src/event_scopes.rs` |
| 目录落值与一致性检查 | `plugin-framework/src/plugin/event_scopes.rs` |
| 静默 fork 的登记与 `disable_persistence` | `subagent/.../fork.rs`、`session/lifecycle.rs` |
| `cd` 改绑沿用可见性 | `session-management/src/plugin/codeagent/session_meta_cwd.rs` |
| 静默性查询 | `lifecycle.rs:703`、`session.rs:474` |
| 映射层出口 | `sdk-integration/src/plugin/public_events.rs` |
| 内核出口 | `agent-kernel/src/publish/sink.rs`、`bootstrap-agent-kernel/src/lib.rs` |
| SSE 回放与预览 | `sse_event_bus/sse_stream.rs`、`sse_event_bus/service.rs` |
