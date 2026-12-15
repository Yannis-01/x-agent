## Why

模型回复的每个内容块在流式完成时就写入会话（`session_append_invoke.rs::append_completed_block`），工具结果要等工具执行结束后才写入（`append_tool_results`）。因此工具执行期间、运行被中断、结果写入失败或子代理 fork 继承父会话时，消息列表里都会出现只有 `ToolUse`、没有 `ToolResult` 的调用。模型提供方要求每个工具调用后面紧跟对应结果，缺失时请求会在发出前被拒绝或得到不可预期的行为。

两类缺失必须区分：**结果真的丢失**（中断、写入失败）应补 `tool result lost`；**工具仍在执行**不能补丢失，否则旁路提问、压缩或子代理首轮会把正在运行的工具误报为失败。agent-runtime 通过 `LoopStageEvent` 的 `Before/After(ToolExecution)` 已经给出工具执行边界，上下文插件也已在全局监听该事件。

当前仓内只有 agent-runtime 的 `close_incomplete_tools` 在**主循环**的下一轮请求上做兜底：正序遍历、文本为 `tool outcome unknown`、只处理已经转换成模型消息的请求。旁路提问（`context_btw`）、压缩（`compact`，无区间覆盖时的请求快照）和子代理 fork 直接调用 `get_request_context`，绕过这段兜底；同时 `pre/context` 已前置到装配起点，订阅方改写后的 `messages` 才是本次装配的权威输入，回填应发生在它之后。

## What Changes

- `get_request_context` 在 `pre/context` 返回的输入完成消息转换与请求级消息覆盖之后，对本次请求的模型消息做一次内存回填：倒序遍历消息，识别没有任何后续 `ToolResult` 配对的 `ToolUse`。
- 对每个未配对调用，紧邻其所在 assistant 消息之后插入一条 `Role::User` 消息，包含 `ToolResult { content: "tool result lost", is_error: Some(true) }`；同一消息内多个调用按出现顺序生成多个结果块，同一标识最多补一次。
- 用 `Before(ToolExecution)` 登记本轮 assistant 回复里的调用标识，`After(ToolExecution)` 与运行/轮次收尾清除；组装请求时把登记中的在途调用从消息副本里移除，不补丢失结果。子代理继承父会话时，父会话的在途标识通过全局集合匹配后同样移除。
- 旁路提问构造请求时截断末尾未配对的工具交换，作为事件缺失时的兜底；已配对交换不变。
- 已有有效配对保持原样；回填只修改本次请求的消息副本，不写入会话或转录（内存回填）。
- 调整 `session_compact_range_blackbox.rs` 对未配对调用结果的断言文本。

## Capabilities

### New Capabilities

- `context-tool-result-backfill`: 请求上下文组装时对未配对工具调用的内存回填语义。

### Modified Capabilities

无已归档的 openspec/specs 条目需要修改。

## Impact

- 本仓 `crates/core/plugins/context-management/session-management`：`codeagent/context/{request.rs,tool_result_backfill.rs}`、新增 `codeagent/context/tool_phase.rs`、`codeagent/context_btw/request.rs`、`plugin/codeagent/context.rs` 及测试。
- 不修改外部契约仓、wire DTO、`core-openapi`、HTTP 响应形状和持久化格式。
- agent-runtime 的 `close_incomplete_tools` 保持现状：本变更先回填后它检测不到缺失调用，不会重复补；主循环之外由本变更覆盖。
