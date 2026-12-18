# 模型错误怎么传到会话

**本次只改模型层的错误分类和日志。** AgentLoop 仍把模型的 `public_code()` 写入 `LoopError.message`。会话仍读取这个字符串，使用已有的 `session.error` 事件。无需引入第二套上报链路、订阅头或版本化错误对象。

## 一次断流的前后变化

| 位置 | 改造前 | 改造后，已确认 TCP 重置 |
|---|---|---|
| 模型内部类别和细节 | `Unavailable / Truncated` | 相同 |
| 模型公开码 | `truncated` | `connection_reset` |
| 运行时阶段和原因 | `ModelRequest:HandlerFailed` | 相同 |
| 会话事件的 `error.data.message` | `truncated` | `connection_reset` |
| 模型调用摘要 | 仅凭大类难以区分故障 | 记录错误码、阶段、原因、实际 HTTP 状态、调用编号和尝试序号 |

如果 HTTP 流正常读完但缺少结束标记，公开码为 `missing_sse_terminal`。没有可靠证据时，仍返回 `truncated`。历史记录不改写。只匹配旧字符串的外部调用方需要兼容新值。

## 413 谁处理

模型层识别错误并上报。裸 413 对应 `request_payload_too_large`，明确的上下文超限对应 `context_window_exceeded`。两者建议状态都为 413。当前 AgentLoop 仅将后者转成 `ContextLimitExceeded`，上下文模块据此自行决定如何恢复。

参见[各层职责、错误码表和排查步骤](model-error-design-details.md)。
