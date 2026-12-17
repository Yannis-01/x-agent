# inspector 采集模型服务请求尝试的设计

## Context

inspector 位于 `session-controller` 的 `src/inspector/`，只在进程带 `--inspector <port>` 时启动。network 页面的数据来自 `capture/listeners.rs` 订阅的五个 Agent Runtime 事件，缓存在 `capture/store.rs` 的 `NetworkStore`（`Mutex<VecDeque<Record>>`，容量 100）。

模型服务 `cac-llm` 在适配器层按请求阶段发布事件（契约在 `cac-llm-contracts`）：

| 事件 | 类型 | 载荷 |
|---|---|---|
| `model-request/started` | 通知 | `model`、`attempt`、`request: ModelRequestView` |
| `model-request/retried` | 通知 | `model`、`attempt`（即将开始的序号）、`purpose`、`request` |
| `model-request/failed` | waterfall | 上述字段加 `call: Option<AdapterCall>`、`failure: ModelFailureView` |
| `post/model-request` | waterfall | `model`、`attempt`、`request`、`call`、`reply: ModelReplyView` |

约束：

- 只改 inspector（`session-controller`）。不改契约、`cac-llm`、`agent-runtime`；事件里没有的字段不展示，也不推断。
- 模型服务事件不带 run / turn / request 标识。只有 `failed` / `finished` / `retried` 可能通过 `call.metadata.session_id` 带会话标识；内核兼容路径下 `call` 为 `None`。
- `started` 与同一尝试的终态事件携带同一个 `request` 视图（`open_attempt` 里的 `view`），`attempt` 是本次逻辑调用的尝试序号。
- `cac-llm` 只在存在同名监听时才派发这些事件（`ModelHookBus::has_listeners`）。
- 责任田：用户已明确本次只改 inspector 组件。

### 横切约定

策略: 自主设计

- 插件只使用 `cordis-plugin-sdk`；监听经 `PluginRunContext` 注册。
- waterfall 事件用 `around` 监听，返回值必须是下游的原始决策。
- 日志不新增：inspector 不写日志。
- 测试放在 crate 的 `tests/unit/inspector/`，`src/` 不放内联用例。
- 生产代码不新增 `unwrap` / `expect`；数值字面量带类型后缀。
- 文件：单函数不超过 100 行，单文件不超过 1000 行。

### 知识路由

routed_skills: []

## Goals / Non-Goals

**Goals:**

- 模型请求报错在 network 页面可见：状态码、错误码、上游错误正文、失败类别。
- 每次实际出站尝试各有一条记录，包含真实的请求方法、路径、请求头和编码后的请求体。
- 被重试取代的失败尝试可见，并标注重试决策来源。

**Non-Goals:**

- 不把尝试记录关联到 Agent Runtime 记录（事件没有可用标识）。
- 不让 Agent Runtime 记录在回复开始前失败时离开 `waiting`（没有可订阅的事件）。
- 不展示事件未携带的字段：主机名、run / turn / request 标识、响应开始前的会话标识。
- 不改契约、模型插件或 Agent Runtime。

## Decisions

| # | 决策 | 理由 |
|---|---|---|
| D1 | 一次出站尝试是一条独立的 `attempt` 记录，与 Agent Runtime 的 `model` 记录并列存放在同一缓存 | `started` 不带会话标识，无法可靠关联到 loop 记录；独立记录不依赖猜测 |
| D2 | 尝试记录的配对键是 `(provider_id, model_id, attempt)` 加请求视图指纹 | `started` 与终态事件来自同一个 `view`，键相同即同一次尝试；并发同模型调用下只按序号配对会串扰 |
| D3 | 终态事件优先落在最早的未结束且键匹配的尝试上；没有匹配时独立成一条已结束的记录 | 报错必须可见，不能因为缺少 `started` 而丢失 |
| D4 | `failed` / `finished` 先记录事件载荷再调用 `next.run`；下游决策只补充 `retried` 和改写后的失败视图；返回值原样返回 | 下游订阅方抛错时载荷仍然到达；inspector 不改变任何决策 |
| D5 | 会话标识只在 `call.metadata.session_id` 存在时写入；用途、状态码等字段同理，JSON 省略缺失字段 | 拿不到就不写 |
| D6 | 两类记录共享容量，超出时淘汰最早的一条 | 页面承诺“最近 100 条” |
| D7 | 列表行显示实际方法与路径，状态徽标附带状态码；尝试序号大于 1 时显示；失败详情放在响应体 | 与“网络”页面的请求 / 响应语义一致 |

### 数据结构

```rust
// capture/attempt.rs
pub(crate) struct Attempt {
    pub(crate) id: u64,
    pub(crate) provider_id: Option<String>,
    pub(crate) model_id: String,
    pub(crate) attempt: u32,
    pub(crate) fingerprint: u64,
    pub(crate) method: String,
    pub(crate) path: String,
    pub(crate) query: Option<String>,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: Vec<u8>,
    pub(crate) body_truncated: bool,
    pub(crate) session_id: Option<String>,
    pub(crate) purpose: Option<String>,
    pub(crate) retry_source: Option<&'static str>,
    pub(crate) status_code: Option<u16>,
    pub(crate) failure: Option<Value>,
    pub(crate) reply: Option<Value>,
    pub(crate) retried: bool,
    pub(crate) started_at_ms: Option<u128>,
    pub(crate) started: Option<Instant>,
    pub(crate) completed_at_ms: Option<u128>,
    pub(crate) duration_ms: Option<u128>,
    pub(crate) events: Vec<Value>,
    pub(crate) revision: u64,
    pub(crate) state: &'static str, // "sent" | "failed" | "finished"
}
```

状态流转：

```
started ──────────────────────────────► sent
sent ──[retried，键匹配]──────────────► sent（retry_source = "hook"）
sent ──[failed，键匹配]───────────────► failed（failure、status_code、purpose、session_id）
sent ──[finished，键匹配]─────────────► finished（reply、purpose、session_id）
failed / finished ──[下游决策 retry]──► retried = true
[failed / finished 无键匹配]──────────► 直接生成已结束的记录
```

失败详情（响应体）：

```json
{
  "category": "permission_denied",
  "statusCode": 401,
  "errorCode": "invalid_api_key",
  "upstreamErrorCode": null,
  "rawError": "…",
  "headers": [["x-request-id", "…"]],
  "limitKind": "rate",
  "retryAfter": true,
  "retryAdvice": true,
  "switchRequested": false,
  "withheld": null,
  "recoveryHint": "rebind",
  "usage": { "inputTokens": 0, "outputTokens": 0, "cachedInputTokens": 0, "costMicros": 0 }
}
```

行内错误摘要按“类别 · HTTP 状态 · 错误码”拼接，缺失的部分省略，例如 `permission_denied · HTTP 401 · invalid_api_key`。

### 文件结构

| 文件 | 职责 | 依据 |
|---|---|---|
| `crates/core/plugins/session-controller/Cargo.toml` | 增加 `cac-llm-contracts` workspace 依赖 | spec §模型服务请求尝试采集 |
| `crates/core/plugins/session-controller/src/inspector/capture/attempt.rs` | 尝试记录、状态流转、配对、失败详情与视图 | D1–D3、D5 |
| `crates/core/plugins/session-controller/src/inspector/capture/attempt_listeners.rs` | 四个模型服务事件的监听与决策透传 | D4 |
| `crates/core/plugins/session-controller/src/inspector/capture/store.rs` | 共享容量、合并列表与详情查找、清空 | D6 |
| `crates/core/plugins/session-controller/src/inspector/capture/view.rs` | 摘要视图扩展 `kind`、`method`、`statusCode`、`attempt` | D7 |
| `crates/core/plugins/session-controller/src/inspector/capture/page.rs` | `source` 与 `note` 说明两类数据来源 | D7 |
| `crates/core/plugins/session-controller/assets/inspector-network.html` | 尝试记录的行、徽标、标签与请求头提示 | D7 |
| `crates/core/plugins/session-controller/tests/unit/inspector/attempt.rs` | 状态流转、配对、容量、缺失字段 | Test Design |
| `crates/core/plugins/session-controller/tests/unit/inspector/listeners.rs` | 模型服务事件经运行时到达缓存（走完整的 `listeners::mount`），决策原样返回 | Test Design |
| `crates/core/plugins/session-controller/tests/unit/inspector/assets.rs` | 页面资源包含尝试记录的样式与采集说明 | Test Design |

## Test Design

| 场景 | 输入及字面量期望 | 测试 |
|---|---|---|
| 开始后失败 | `started` 后同键 `failed`：`category = PermissionDenied`、`status_code = 401`、`error_code = "invalid_api_key"`、`raw_error = "denied"`；列表 1 条，`kind = "attempt"`，`state = "failed"`，`statusCode = 401`，`error = "permission_denied · HTTP 401 · invalid_api_key"`，响应体含 `"rawError": "denied"` | `ut_attempt_failed_pairs_with_started` |
| 没有开始的失败 | 只收到 `failed`；列表 1 条 `failed` 记录，`statusCode = 401`，不含 `startedAt` | `ut_attempt_failed_without_started_is_still_recorded` |
| 开始后成功 | `started` 后同键 `finished`，`finish = EndTurn`；`state = "finished"`，响应体含 `"finish": "end_turn"` | `ut_attempt_finished_pairs_with_started` |
| 重试决策 | `failed` 后下游决策 `retry_call = Some(…)`；`retried = true`，`state` 仍为 `failed` | `ut_attempt_marks_retry_decision` |
| 按请求配对 | 两次 `started` 请求体不同，只对第二次 `failed`；第一条 `state = "sent"`，第二条 `state = "failed"` | `ut_attempt_pairs_by_request_identity` |
| hook 重试 | 同键 `retried`；`retrySource = "hook"` | `ut_attempt_marks_hook_retry` |
| 会话缺失 | `failed` 的 `call = None`；详情不含 `sessionId` | `ut_attempt_omits_missing_session` |
| 会话存在 | `failed` 的 `call.metadata.session_id = Some("session-9")`；详情 `sessionId = "session-9"` | `ut_attempt_keeps_reported_session` |
| 容量共享 | 容量 2：1 条 Agent Runtime 记录后 2 条尝试；总数 2，Agent Runtime 记录被淘汰 | `ut_capacity_is_shared_across_kinds` |
| 清空 | `clear()` 后两类记录都为空 | `ut_clear_drops_attempts_too` |
| 事件到达缓存 | 经 Cordis `Runtime` 发 `ModelRequestStartedEvent` 与 `ModelRequestFailedEvent`；缓存出现 `failed` 尝试，`statusCode = 401` | `ut_model_service_events_reach_the_store` |
| 决策透传 | `ModelRequestFailedEvent` waterfall 的下游决策 `retry_call = Some(…)`；waterfall 返回值的 `retry_call.is_some()` 为真，尝试记录 `retried = true` | `ut_waterfall_decisions_pass_through` |
| 页面资源 | 网络页包含 `sent` / `finished` 徽标样式与模型服务采集说明；脚本引用的元素 id 均存在 | `network_page_documents_attempt_capture` |

## Risks / Trade-offs

- 同一模型、同一尝试序号、请求内容完全相同的并发调用可能互换终态。只影响本地调试视图的归属，不影响模型调用。
- 注册监听后 `cac-llm` 会为每次失败和成功终态多派发一次 waterfall，仅在开启 inspector 时发生。
- Agent Runtime 记录在回复开始前失败时仍显示 `waiting`，需要看相邻的尝试记录；这是 Agent Runtime 不发布事件造成的，本次不处理。

## Migration Plan

- 仅 inspector 内部改动，无迁移。回滚时整组提交一起回退。
