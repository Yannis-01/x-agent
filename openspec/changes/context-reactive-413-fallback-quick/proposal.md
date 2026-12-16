# 响应式压缩：先裁剪历史工具结果再压缩，压缩不动当前轮

## 背景

模型请求因上下文超限失败后，`compact-reactive` 发起响应式压缩并让执行循环重试。用
`CODEAGENT3_BODY_DEBUG` 落盘模型请求、配合 llm-mock 复现，确认了三个问题：

- 压缩后重试成功的运行，客户端在 `session.completed{reason=completed}` 之后仍然收到终态
  `session.error{error_code=ModelRequest:ContextLimitExceeded, final=true}`。设计
  `detailed-design-06-inference-retry.md` 的 `withhold_error` 规定：上下文超限等可恢复错误
  「扣住不呈现；恢复成功丢弃、失败呈现」。
- 响应式压缩的范围是整个会话，当前用户提问也被摘要替换：压缩后重试的请求里已经没有用户的
  原始提问，只剩「Compact summary …」。运行虽然结束，模型回答的却不是用户这一轮的问题。
- 压缩失败（例如摘要请求同样超限、消息不足）后没有后续的恢复手段，超限错误直接结束运行。

上游 413 是否被识别为上下文超限由模型侧负责：带 `context_length_exceeded` /
`context_window_exceeded` 错误码的 413 已被归为 `ContextLimitExceeded`；不带错误码的 413
目前归为 `RequestPayloadTooLarge`，由模型侧补齐归类，上下文侧只认超限这一种错误原因。

## 本变更

1. **恢复成功的错误不下发**：agent-runtime 发布 `session.error` 前检查运行结果，结果为
   `Completed` 的运行不再把它途中的错误作为终态错误发给客户端。
2. **先裁剪再压缩**：裁剪是把工具结果落盘为会话媒体（`to_media`），消息里只留预览与文件
   路径，不删除任何消息。超限后先把当前轮以前的历史工具结果落盘，再做 LLM 压缩。
3. **压缩只到当前轮以前**：压缩请求的方向为 `UpTo`、分界是最后一条用户消息，摘要只替换这条
   消息之前的内容。当前轮里的用户输入、工具调用与结果全部保留，最新一轮不会丢。
4. **压缩失败或停滞时继续裁剪**：LLM 压缩失败（服务不可用、摘要失败、消息不足、解析不到
   模型），或提交后没有让会话变小时，继续把当前轮里较早的工具结果落盘，最近 2 组保持原文；
   有结果落盘就以 `reactive_compact_fallback` 重试。压缩提交且会话变小则以
   `reactive_compact_retry` 重试。
5. **恢复不设次数上限，但每一步都要有进展**：只有「有工具结果落盘」或「压缩提交后会话
   变小」才重试，因此持续超限时请求必然收敛；工具结果都已落盘、压缩又无法让会话变小时，
   续推返回 `None`，运行按原错误结束。
6. **失败序列**：指两次成功模型请求之间连续超限的一段。模型请求成功、运行结束
   （`LoopEnd`）或会话关闭时重置；单轮 `Finalized` 不重置。处理中标记随处理凭证释放。

## 影响面

- `crates/core/plugins/context-management/session-management/src/codeagent/compact_reactive/`：
  触发入口、失败序列状态、会话规模与当前轮定位。
- `crates/core/plugins/context-management/session-management/src/codeagent/context_persist/turn.rs`：
  新增超限恢复用的落盘入口 `persist_for_recovery`。
- `crates/core/plugins/execution-and-scheduling/agent-runtime/src/plugin/public_events.rs`：
  `session.error` 的发布条件增加「运行没有成功结束」，并补充单元测试。
- 不改契约。日志只记录会话标识与落盘条数，不记消息正文。
