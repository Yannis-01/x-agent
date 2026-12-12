## Why

`session.next.tool.progress` 目前由 Agent Runtime 的 loop 发布：loop 在工具调用开始时把会话和消息位置登记到一张内部表，再用一个全局监听器按调用编号回查。工具进度因此成为 Agent Runtime 的一部分职责，运行时的公开事件类型里也要为它保留一个专有条目，其他产生进度的工具无法在不改动 Agent Runtime 的前提下接入。

## What Changes

- 调用上下文增加工具调用所在的消息位置，由 Agent Runtime 在提交工具调用时填入；没有消息位置的调用保持现状，不发布进度事件。
- 工具运行时在发出进度通知时携带该消息位置，工具运行时插件成为 `session.next.tool.progress` 的发布方。
- Agent Runtime 不再登记调用位置，也不再监听工具进度；它的职责收缩为在提交调用时提供归属信息。
- 进度事件的字段、事件名、会话归属和落盘通道保持不变。

## Capabilities

### New Capabilities

- `tool-progress-publication`: 把工具执行期间的输出进度以 `session.next.tool.progress` 发布到会话事件流，发布方是工具运行时而不是 Agent Runtime。

### Modified Capabilities

无。主规格目录尚无该能力的归档规格。

## Impact

- 契约仓：`CallContext` 新增一个公开字段，属于契约变更，需要先于 Core 合入。
- Core 的 Agent Runtime 插件、工具运行时插件及其测试。
- 对外事件、HTTP 接口和事件字段均不变，客户端无需改动。
