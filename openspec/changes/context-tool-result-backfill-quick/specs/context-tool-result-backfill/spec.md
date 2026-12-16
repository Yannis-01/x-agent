## Purpose

规定 `get_request_context` 在 `pre/context` 之后对未配对工具调用的内存回填行为。

## ADDED Requirements

### Requirement: 请求组装回填未配对的工具调用

`ContextContextApi::get_request_context` SHALL 在 `pre/context` 返回的输入完成模型消息转换与请求级消息覆盖之后、构造最终请求之前，对本次请求的消息执行一次只作用于内存的处理：倒序遍历消息，识别没有任何后续 `ToolResult` 配对的 `ToolUse`；对每个未配对且不在工具执行阶段登记中的调用，紧邻其所在消息之后插入一条 `Role::User` 消息，其中包含 `ToolResult { content: "tool result lost", is_error: true }`。仍在执行的 `ToolUse` SHALL 从本次请求中移除，SHALL NOT 补丢失结果。处理 SHALL NOT 写入会话或转录；已有有效配对 SHALL 保持原样。

#### Scenario: 历史调用缺少结果
- **WHEN** 会话中存在 `ToolUse(old)` 且其后没有任何 `ToolResult(old)`
- **THEN** 本次请求保留该调用，并在其后紧邻插入内容为 `tool result lost`、`is_error` 为真的 `ToolResult(old)`；会话视图不新增消息

#### Scenario: 完整工具交换保持不变
- **WHEN** 历史中的 `ToolUse(old)` 已有按消息顺序位于其后的 `ToolResult(old)`
- **THEN** 原调用、原结果及结果文本保持不变，且不追加回填结果

#### Scenario: 正常对话不产生工具结果
- **WHEN** 会话中没有 `ToolUse`
- **THEN** 本次请求与会话中都不出现任何 `ToolResult`，也不出现 `tool result lost`

#### Scenario: 工具执行中的调用不补丢失结果
- **WHEN** 工具执行期间发起上下文查询，消息列表末尾只有 `ToolUse(running)`，且运行已发布 `Before(ToolExecution)`
- **THEN** 本次请求不包含该在途调用，也不包含内容为 `tool result lost` 的 `ToolResult`；会话视图不变

#### Scenario: 只移除当前批次
- **WHEN** 请求里既有更早的未配对调用，也有当前正在执行的调用
- **THEN** 只移除当前在途调用；更早的未配对调用仍按丢失回填

#### Scenario: 工具执行结束后恢复回填
- **WHEN** 运行发布 `After(ToolExecution)` 后再次组装请求，且真实结果仍未写入
- **THEN** 该调用按丢失回填 `tool result lost`

#### Scenario: 旁路提问兜底截断
- **WHEN** 旁路提问拿到末尾未配对的工具交换（例如遗漏阶段事件）
- **THEN** 旁路请求截断该未完成交换；完整配对的工具交换保持原样

#### Scenario: 同一消息多个未闭合调用
- **WHEN** 同一 assistant 消息包含多个没有后续结果的 `ToolUse`
- **THEN** 在该消息后插入一条 `Role::User` 消息，按调用出现顺序包含每个标识的 `ToolResult`

#### Scenario: 相同标识最多补一次
- **WHEN** 同一调用标识在多条消息中出现且都没有结果
- **THEN** 本次请求对该标识最多插入一个回填结果
