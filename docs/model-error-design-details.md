# 模型错误转换与排查

## 1. 谁产生哪个字段

以收到 HTTP 200 后读取模型响应时遇到 TCP 重置为例。

| 阶段 | 输出 | 负责位置 |
|---|---|---|
| 读取响应 | 识别 `ConnectionReset`，保留实际状态 200 | [响应读取](../crates/common/model-management/model-inference-support/src/sse.rs)和[原因识别](../crates/common/model-management/model-inference-support/src/observation.rs) |
| 模型内部 | `ModelFailure` 保留 `Unavailable / Truncated` 及诊断，和结构化调用的 `CallFailure` 互转 | 契约仓的 `core-contracts` |
| 模型公开接口 | `public_code()` 给出 `connection_reset`，`public_http_status()` 建议 502。已有的 `to_public_error()` 仍返回三个字段，实际状态未知时省略 `status` | 契约仓的 `ModelFailure` |
| AgentLoop | `finish_reason` 沿用原来的错误原因和公开码 | [llm_request_invoke.rs](../crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/phases/model_request.rs) |
| 会话 | 运行最终失败时，取最后一个 Loop 错误生成公开事件。恢复成功不额外发失败通知 | [public_events.rs](../crates/core/plugins/execution-and-scheduling/agent-runtime/src/plugin/public_events.rs) |

直接使用模型接口的调用方得到

```json
{"code":"connection_reset","status":200,"message":"接收模型响应时连接被重置"}
```

订阅会话的调用方在 `session.error` 中看到的 `error` 对象为

```json
{
  "name": "UnknownError",
  "error_code": "ModelRequest:HandlerFailed",
  "data": {"message": "connection_reset", "ref": "runtime-10-i2-r3/1"}
}
```

这里的 `message` 是已有的模型业务码。没有新增元数据。502 不覆盖已经收到的 200，也不改变事件流的 HTTP 响应状态。

## 2. 公开断流错误码

以下细分只应用于内部细节为 `Truncated` 的失败。协议明确返回的额度、权限等错误不能被后续 EOF 覆盖。连接建立阶段的失败、超时、取消和本地资源上限仍按各自规则处理。

| 公开码 | 证据 |
|---|---|
| `connection_reset` | 读取响应时出现 TCP 重置 |
| `connection_aborted`、`broken_pipe` | I/O 错误链明确给出对应错误 |
| `tls_missing_close_notify` | TLS 库明确报告缺少关闭通知 |
| `unexpected_eof` | 读取遇到意外 EOF，无法确认 TLS 异常 |
| `response_body_read_failed` | 确认响应体读取失败，缺少更具体的原因 |
| `missing_sse_terminal` | 事件流正常结束，未收到协议终态 |
| `missing_finish_reason`、`missing_usage`、`missing_body` | 协议要求的结束原因、用量或正文缺失 |
| `internal_stream_ended` | 内部流停止产出且缺少 Finish |
| `truncated` | 未提供足够的分类证据或旧版本记录 |

内部传输适配仍使用 `truncated` 路由原有大类，`RawUpstreamError.diagnostics` 单独传递证据。直接构造该结构的接入方需补 `diagnostics: None` 或使用默认值。消费公开码时保留未知值的通用失败分支。不得根据错误文案自动重试。

## 3. Provider 专属映射和通用规则

[模型接入](../crates/core/plugins/model-management/cac-llm/src/https.rs)通过 `HttpsModelProvider::with_error_mapper` 绑定当前 Provider 的 `ProviderErrorMapper`。映射器只接收可选 HTTP 状态和受限的协议错误码。空码、超过 128 字节或包含控制字符的值不交给映射器。

[公共转换](../crates/common/model-management/model-inference-support/src/error.rs)优先保留认证与权限错误，再尝试当前 Provider 允许的业务分类。未注册、未命中、非法结果或映射器异常时回退到通用处理，不把某个企业的码写进所有模型共享的规则。

| 模拟输入 | 公开码 | 实际状态 | 建议状态 |
|---|---|---|---|
| A 将专属码 `E100023` 映射为上下文超限 | `context_window_exceeded` | 500 | 413 |
| B 收到同样响应，无专属规则 | `unavailable` | 500 | 503 |
| 裸 413 | `request_payload_too_large` | 413 | 413 |
| 400 带 `context_length_exceeded` | `context_window_exceeded` | 400 | 413 |

`E100023` 仅供测试。模型层不执行压缩。[响应式压缩判断](../crates/core/plugins/context-management/session-management/src/codeagent/compact_reactive/detect.rs)沿用现有的 `ContextLimitExceeded` 原因。

## 4. 如何从现场事件排查

1. 记录会话 ID、事件时间、`data.message` 和 `data.ref`。例如 `runtime-10-i2-r3/1` 表示运行 `runtime-10-i2-r3` 的第 1 轮。
2. 在 `logs/core.log.<UTC 日期>` 中查找同会话同时间段的 `model_api_call`。当调用方提供轮次标识时用 `turn_id` 精确匹配。主调用绑定时可能只有运行标识，按 `run_id` 缩小范围，结合时间、调用用途和模型区分多轮请求。运行标识本身不能唯一确定一次调用。
3. 查看 `error_detail`、`failure_stage`、`cause`、`http_status`、`mapped_status`、`request_id` 和 `attempt`。响应读取失败还可核对 `io_error_kind`、`received_sse_frames` 与 `terminal_received`。日志内部原因 `body_read_failed` 对应公开码 `response_body_read_failed`。
4. 对照网关和服务端同一时间窗口的记录。连接被重置本身无法证明哪一端造成断开。没有新诊断的历史事件不能补推原因。

日志不输出提示词、响应正文、原始错误消息、凭据、请求地址或文件内容。关闭日志不影响公开码。
