# 模型请求 waterfall hook 设计

## Context

`cac-llm` 的 `HttpsModelProvider` 同时服务结构化调用（`stream_structured`）和内核兼容调用（`stream_call`）。两者都经过 `open_frames` 构造 HTTP 请求、经 codec 解码为 `Chunk`，但结构化路径额外限制工具块，内核路径把 `Chunk` 映射成 `ModelChunk` 并保留历史用量语义。

现有扩展面只有 `cac_llm` 目录里的 `ModelHookBus` 雏形之外的 `CallLog` 和 `RequestBodyDebug` 观测；没有可决策的 hook。模型请求的取消令牌由 `CallContext`、准备信号与 `AdapterCall.signal` 三路提供，适配器内部没有独立的请求级令牌。

## Goals / Non-Goals

目标：

- 用 Cordis `waterfall` 提供可改载荷、可中止、可自定义错误的请求级扩展点。
- 用 `emit` 提供只通知的请求发起/重试信号。
- 两条适配器路径共用同一套请求、分片、终态 hook 与重试循环。
- 订阅方故障或没有订阅方时行为与变更前一致。

边界：

- 不改变 `AdapterCall`/`Chunk` 等外部契约类型；事件契约放在本地 `cac-llm-contracts`。
- 不接入其他 `ModelAdapter` 实现；事件只在 `HttpsModelProvider` 内派发。
- 不把 hook 结果持久化，也不新增事件总线或 SSE 输出。

## Decisions

### D1. 事件与载荷放在本地契约 crate

新增 `crates/core/contracts/cac-llm-contracts`，依赖 `cordis-rs`、`core-contracts`、`model-access-contracts` 与 `serde_json`。事件名、参数和输出都在这里定义，插件只负责派发与归约。

事件名与阶段：

| 事件 | 阶段 | 分发 |
| --- | --- | --- |
| `pre/model-request` | 编码后、发送前 | waterfall |
| `model-request/started` | 发送时 | emit |
| `model-request/retried` | 下一次尝试开始 | emit |
| `model-chunk/received` | 每个非终态分片 | waterfall |
| `model-block/completed` | `Chunk::BlockCompleted` | waterfall |
| `model-usage/updated` | `Chunk::Usage` | waterfall |
| `post/model-request` | 成功终态 | waterfall |
| `model-request/failed` | 失败终态 | waterfall |

### D2. 公共控制面：cancellation / abort / error

所有 Args 带 `cancellation: CancellationToken`；这是本次逻辑调用新开的请求级令牌，订阅方取消后适配器在分段边界结束流，外层 `CallContext`、准备信号与输入信号仍按原逻辑生效。

所有 Output 带 `abort: bool` 与 `error: Option<ModelHookError>`：

- `error` 优先，映射为 `CallFailure`：`category` 缺省 `Unavailable`，`code` 缺省 `MODEL_HOOK_FAILED`，`reason` 写入 `raw_error`，`retry_after` 与 `status_code` 透传。
- 只有 `abort` 时映射为 `Cancelled` + `MODEL_HOOK_ABORTED`。
- 两者都省略时按输出里的载荷改写；载荷为 `None` 表示沿用原值。

### D3. 统一尝试循环与重试

`hooked_stream` 负责多次尝试；每次尝试由 `run_attempt` 执行：

1. `encode_attempt` 从结构化载荷或内核请求编码出 `EncodedRequest`；有 `pending_request` 时直接按线格式快照重建，有 `pending_call` 时重新编码。
2. `open_attempt` 派发 `pre/model-request`（含 `started`），应用改写后的请求头/正文/结构化载荷，然后 `open_frames`。
3. `decode_attempt` 逐分片派发 `model-chunk/received`，再按分片类型派发 `model-block/completed` 与 `model-usage/updated`，把终态写入共享槽。
4. `settle_attempt` 按成功/失败派发 `post/model-request` 或 `model-request/failed`；输出 `retry`/`retry_call` 时返回重试。

每个逻辑调用最多由 hook 触发两次重试（`MAX_HOOK_RETRIES = 2`）。重试沿用同一请求级取消令牌和 `CallContext` 截止时间，`attempt` 递增并作为解码头 `attempt_id`，使调用方把新试次识别为新回复。

### D4. 线格式与结构化载荷

`ModelRequestView` 是 `EncodedRequest` 的可克隆快照（方法、路径、查询串、头、正文、是否流式）。它不暴露 `Authorization` 等传输层受保护头；订阅方追加受保护头时由既有 `model_request` 校验拒绝。结构化路径在 `AdapterCall` 存在时同时提供 `call`，内核路径为 `None`。

### D5. 失败放行与边界

- 单个订阅方返回 `CallbackError` 时按原载荷继续，避免一次 hook 故障导致全部模型调用不可用。
- 订阅方要用错误阻止请求必须返回 `error`，而不是让 hook 报错。
- `post/model-request` 的 `retry` 与 `model-request/failed` 的 `retry` 都按新的尝试处理；已交付给调用方的分片不会撤回。
- `cac-llm` 不预测其他适配器：只有 `HttpsModelProvider` 的两个入口派发这些事件。

### D6. 入口登记

`LlmRuntimePlugin`（含 `for_fixed_catalog`）在 `apply` 时把本代次 Cordis 上下文登记为 `ModelHookBus`，并在 `defer_sync` 中清除；已被新代次替换时不清除。适配器优先使用显式绑定的入口，其次读取当前代次入口。测试通过显式绑定 `ModelHookBus` 避免全局入口互相干扰。

## Risks / Trade-offs

- 进程内当前只有一个 hook 入口；多个运行时并存时后装配者覆盖前者。生产模型服务按进程单实例装配，测试使用显式入口。
- 请求级 `CancellationToken` 是适配器自己新开的令牌，订阅方取消不会直接取消调用方的 `CallContext`；外层取消仍按原逻辑打断。
- hook 自定义 `error_code`/`raw_error` 在转换为内核 `ModelFailure` 时只保留类别、用量与上游状态，公开错误投影遵循既有类别语义。
- 流式文本一旦通过分片或块完成 hook 交付即已生效；成功终态 hook 的回复体改写只作用于终态 `ModelReply`，不撤回已交付的文本增量。
- 每次尝试都会重新编码结构化载荷以复用统一循环；编码是本地 CPU 操作，不引入额外网络。

## 文件结构

| 文件 | 职责 |
| --- | --- |
| `crates/core/contracts/cac-llm-contracts/src/control.rs` | `ModelHookError`、控制 trait 与错误码 |
| `.../request.rs` | 请求快照与请求前/发起/重试事件 |
| `.../chunk.rs` | 分片视图、块完成与用量事件 |
| `.../failure.rs` | 回复/失败视图与终态事件 |
| `.../tests/event_names.rs` | 事件名与分片视图往返 |
| `cac-llm/src/hooks/mod.rs` | 入口登记、失败映射、子模块导出 |
| `cac-llm/src/hooks/request.rs` | 请求前/发起/重试派发 |
| `cac-llm/src/hooks/stream.rs` | 分片、块、用量派发 |
| `cac-llm/src/hooks/terminal.rs` | 成功/失败终态派发与重试归约 |
| `cac-llm/src/https/dispatch.rs` | 统一尝试循环、线格式重建与内核映射 |
| `cac-llm/tests/unit/https/hooks.rs` | 真实 HTTP 上游的端到端 hook 用例 |

## Migration Plan

一次性合入。没有数据库或持久数据迁移。现有调用方不订阅事件时行为不变；需要扩展的插件在 `apply` 中用 `Listener::<Event>::around/mapper` 订阅。

## Open Questions

无。
