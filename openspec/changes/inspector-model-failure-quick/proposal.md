## Why

`--inspector` 的 network 页面只订阅 Agent Runtime 的 loop 事件：`LoopLlmRequestPreWaterfall` 建记录，`LlmReplyStarted` / `LlmChunkReceived` / `LlmBlockReceived` / `LlmReplyCompleted` 更新记录。

这些事件的语义是“一条助手消息的生命周期”，不是“一次模型请求的生命周期”：

- HTTP 非 2xx、连接失败、首包超时都在响应开始前失败。`cac-llm` 给 Agent Runtime 的流只有一个 `Chunk::Finish(Err)`，没有 `Chunk::Start`。
- 没有响应开始，`ReplyEventEmitter` 不发布 `LlmReplyStarted`；它的 `finish` 在“未发布过开始事件”时直接返回，也不发布 `LlmReplyCompleted`。
- inspector 的记录因此永远停在 `waiting`，没有错误、没有状态码。模型服务内部重试后被取代的失败尝试同样不可见。

状态码、错误码、上游错误正文和每次尝试只存在于模型服务（`cac-llm`）已经发布的事件里：`model-request/started`、`model-request/retried`、`model-request/failed`、`post/model-request`。inspector 目前没有订阅它们。

## What Changes

- inspector 增订阅上述四个模型服务事件，按“尝试”记录每次实际出站请求：请求方法、路径、查询串、请求头、编码后的请求体，以及终态（`failed` / `finished`）、状态码、错误码、上游错误正文、是否被重试取代。
- `model-request/failed` 与 `post/model-request` 是带决策的 waterfall：inspector 用 `around` 监听，先记录事件载荷，再原样返回下游决策。
- 事件没有携带的标识不展示：模型服务事件不带 run / turn / request 标识，部分事件也不带会话标识；尝试记录不与 Agent Runtime 记录合并，也不推断关联。
- 两类记录共享原有容量（最近 100 条），页面列表与详情同时展示两类记录。

## Capabilities

### New Capabilities

- `inspector`: 模型服务请求尝试采集（在已有 inspector 能力上新增需求）。

### Modified Capabilities

无已发布的 openspec/specs 条目。

## Impact

- 只改 `crates/core/plugins/session-controller`：`Cargo.toml` 增加 `cac-llm-contracts` 的 workspace 依赖（契约已存在），`src/inspector/` 的采集、缓存、视图与监听，`assets/inspector-network.html`，以及 `tests/unit/inspector/` 下的测试。
- 不改 `cac-llm-contracts`、`cac-llm`、`agent-runtime` 或其它插件。
- Agent Runtime 记录在回复开始前失败时仍停留在 `waiting`：Agent Runtime 在这种情况下不发布任何事件，inspector 无从得知。失败详情由同一次请求的尝试记录给出。
