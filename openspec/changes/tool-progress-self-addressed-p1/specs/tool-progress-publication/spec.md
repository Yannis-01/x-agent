## Purpose

让客户端在工具执行期间持续看到工具的输出进度。进度事件写入会话事件流，由工具运行时在收到工具上报时发布，Agent Runtime 只负责提供事件归属所需的信息。

## ADDED Requirements

### Requirement: 工具进度事件由工具运行时发布

当一次工具调用上报进度，且该调用带有完整的归属信息（会话、轮次、代理实例、消息位置和调用编号）时，系统 SHALL 发布一条 `session.next.tool.progress` 事件到该会话的事件流。

#### Scenario: 归属完整的调用上报进度

- **WHEN** 一次带有会话号、轮次号、代理实例号和消息位置的工具调用上报进度
- **THEN** 会话事件流中出现一条 `session.next.tool.progress` 事件，其 `sessionID`、`messageID`、`callID` 与该调用的归属一致

#### Scenario: 事件字段与上报内容一致

- **WHEN** 工具上报的进度包含输出、尾部窗口、已用时间、行数和字节数
- **THEN** 事件的 `output`、`fullOutput`、`elapsedTime`、`lineCount`、`byteCount` 与这次上报的内容相同，`timestamp` 为发布时刻

### Requirement: 归属不完整的调用不发布进度事件

当工具调用缺少轮次号、代理实例号或消息位置时，系统 SHALL 不发布 `session.next.tool.progress`，且 SHALL NOT 因此让工具调用失败或被取消。

#### Scenario: 缺少消息位置的调用上报进度

- **WHEN** 一次没有消息位置的工具调用上报进度
- **THEN** 会话事件流中没有新增进度事件，工具调用继续执行并正常返回结果

#### Scenario: 会话尚未绑定事件作用域

- **WHEN** 调用的归属完整，但宿主没有为该会话绑定事件作用域
- **THEN** 系统跳过这次发布，工具调用继续执行并正常返回结果

### Requirement: 进度事件写入失败时停止调用

当进度事件写入会话事件流失败时，系统 SHALL 取消这次工具调用。

#### Scenario: 事件落盘失败

- **WHEN** 进度事件写入会话事件流返回错误
- **THEN** 这次工具调用的取消令牌被触发，后续不再为该调用发布进度事件
