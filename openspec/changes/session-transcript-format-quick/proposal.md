## Why

转录条目是会话的落盘事实来源，也是外部工具（钩子、导出、客户端归档）直接读取的文件格式。当前形态有三类问题：

1. **不是消息协议形态。** 会话消息条目的 `message` 是自定义信封（`id`、`content`、`modelResponseId`、`usage`、`synthesized`、`isApiError`、`stopReason`），内容块以 `part_type` 判别。它与模型消息的 `role` / `content` 形态不同：外部按消息协议写的工具读不懂，仓内也要在两套形状之间各写一半代码。
2. **工具调用散在两种条目类型上。** 工具结果写成顶层 `type=tool`，工具调用的 `tool_use` 块又在 `type=assistant` 里，读侧必须同时理解顶层类型和块类型才能还原一段对话。
3. **条目缺少会话归属与版本。** 用户、助手、附件条目都不写 `sessionId`，`version` 只随链信息写入，init 与元数据条目没有；拿单条条目定位会话或判断写入端版本只能靠文件路径和上下文推断。真实用户提示（`prompt_async` 输入）与轮间通知、hook 注入、压缩摘要混同为 `type=user`，外部无法一眼区分。

## What Changes

- **条目通用字段。** 转录追加入口为每一条条目补齐顶层 `sessionId` 与 `version`（客户端版本号），已带的不覆盖。
- **格式版本并入首条条目。** 删除独立的版本头行 `{"type":"format","version":2}`：格式版本改成首条条目上的 `format` 字段（普通会话是 init 条目，branch 基线指针自带，clone 与子代理转录由写入侧补），每一行都是带会话归属与版本的条目。
- **消息协议化。** `type=user` / `type=assistant` 条目的 `message` 改为消息协议形态：
  - user：`{"id", "role": "user", "content": 字符串或内容块数组}`，真实用户提示带顶层 `isUserPrompt: true`；不写 `usage`、`isApiError`、`stopReason`、`modelResponseId`。
  - assistant：`{"id", "type": "message", "role": "assistant", "content": [内容块…], "providerId"?, "modelId"?, "metadata"?, "usage"?, "isApiError"?, "stopReason"?, "modelResponseId"?}`；`providerId` / `modelId` 是产出这条回复的提供方与模型，其余扩展属性收在 `metadata`；`usage` 为 `{input_tokens, cache_creation_input_tokens, cache_read_input_tokens, output_tokens}`。
- **内容块判别字段改为 `type`。** 取值为 `text`、`thinking`、`tool_use`、`tool_result`、`image`、`document`；`tool_use` 为 `{type, id, name, input}`，`tool_result` 为 `{type, tool_use_id, content, is_error?}`。
- **取消顶层 `type=tool`。** 工具结果写入 `type=user` 条目，`message.content` 是 `tool_result` 内容块；读取时按内容块判定为工具结果消息。
- **附件与扩展改为内层消息。** 顶层仍是 `type=attachment` / `type=extension`，载荷收进 `message`：`{"type": 提供方子类型, "content": …, "partKind"?, "messageId"?}`。
- **system 条目保持现有信封**（`message` 里是 `id` 与内容块），只把内容块判别字段改成 `type`；init、压缩边界、回退边界、操作条目的结构不变。
- **落盘形态落到类型上。** 契约仓的转录条目类型直接使用消息协议形态，Core 只填字段并 serde；读取改为反序列化契约类型后投影，不再有手写 JSON 编解码。
- **文件名带版本。** 转录文件改为 `<session>.v2.jsonl`，子代理为 `agent-<id>.v2.jsonl`。
- **不兼容旧格式。** 读取只认新形态：顶层 `type=tool`、`part_type` 内容块、`message.isApiError` 等旧写法不再识别。

## Capabilities

### New Capabilities

- `session-transcript-format`：转录条目按消息协议落盘，每条条目带会话归属与写入端版本，用户提示、助手回复、工具结果和附件各有稳定形态。

### Modified Capabilities

无已发布的 openspec/specs 条目。

## Impact

- **只改 CodeAgentCore，不改契约仓。** 落盘编解码在 `context-management` 的 session-management 插件内完成；契约仓的类型只作为内存模型，不承载磁盘字段名。唯一跨域改动是 `agent-runtime`：它把产出回复的提供方与模型写进助手消息扩展元数据（只有回复的产地方知道这两个值）。
- **落盘格式变化。** 升级前写出的转录不再能读出用户、助手、工具消息；带独立版本头行的旧文件按「不支持的格式」拒绝读写。会话文件不需要迁移（此前 `session-message-enum` 已确认不考虑老数据兼容）。
- **行为不变。** 会话视图、消息接口、模型请求、token 统计、文件备份、导出都经消息模型读取，不受落盘字段名影响；`isUserPrompt` 只是写入注解，`providerId` / `modelId` / `metadata` 读回消息头元数据，参与后续写入。
- **测试。** session-management 的落盘断言、格式、重放、lite 摘要、编解码与黑盒用例按新形态更新；contracts 的磁盘判别用例去掉 `tool` 标签；bootstrap 的附件注入用例改读内层 `message`。
