## Context

转录（transcript）是会话的落盘事实来源：`{data-dir}/projects/<项目目录>/<会话 ID>.jsonl`，一行一条条目。写入路径是 `SessionService`（message_api）→ `Transcript::append_entry` → `entry_value` → `transcript-jsonl` 后端；读取路径是后端把每行解析成 `EntryRecord`，`session::codec::project` 再投影成会话消息。当前条目的消息部分是自定义信封：

```json
{"type":"user","uuid":"…","timestamp":"…","cwd":"…","isSidechain":false,"userType":"external","version":"0.1.0",
 "message":{"id":"msg-1","content":[{"part_type":"text","text":"帮我看看这个文件"}],"isApiError":false,"modelResponseId":null,"stopReason":null,"synthesized":false,"usage":null}}
```

本次把消息部分改成消息协议形态（`role` / `content`，内容块以 `type` 判别），工具结果并入 `user`，附件载荷收进内层 `message`，并为每条条目补齐会话归属与写入端版本。用户已确认：user 消息保留 `id` 与 `synthesized`；不兼容旧格式读取；system 消息保持现有信封，只有内容块判别字段改成 `type`。

## Decisions

### D1 每条条目带 `sessionId` 与 `version`

- 追加入口 `Transcript::append_entry` 在建好条目 JSON 之后补两个顶层字段：`sessionId` 取本次追加的会话 ID，`version` 取写入端版本 `APP_VERSION`；已有同名非空字符串时不覆盖。
- 补全放在服务层而不是后端：`transcript-jsonl` 与 `transcript-sqlite` 共用同一份条目 JSON，后端保持不感知这两个键。
- 消息条目本来就经 `chain_input` 写 `version`；init、元数据、操作、附件等条目由这一步统一补齐。

### D1.1 文件格式版本写在第一条条目上，不再单独占一行

- 转录文件名带版本：会话 `<session>.v2.jsonl`、子代理 `agent-<id>.v2.jsonl`，扫描/adoption/迁移/删除同步按该后缀识别。
- 删除 `{"type":"format","version":2}` 版本头行。文件格式版本改成首条条目上的 `format` 字段（数值，见 `FORMAT_VERSION`）：普通会话的第一条是 init 条目，branch 形态 fork 的基线指针行自己带 `format`，clone 形态 fork 与子代理转录的第一条写入条目由写入侧补上。这样每一行都是带 `sessionId` 与 `version` 的条目，外部工具不需要先跳过一行文件头。
- 写入侧：新建文件只创建空文件；写队列在目标文件还没有任何条目时，为本次写出的条目补 `format`（`ChainRuntime::format_pending`）；写失败时重置该标记，让下一条条目重新声明版本。
- 读取侧：`LoadedTranscript::format` 取首条条目的 `format`；非空文件缺这个字段（升级前的版本头文件或不认识的格式）按「不支持的格式」拒绝读写，与原先「缺版本头即拒绝」的判定等价。
- 分支指针不占修订号的处理保留（读取时把首条分支指针之后按位置编号的条目前移一位）。
- 删除 `RecordKind::Format`、版本头行构造与重放里的「首条必须是版本头」校验；格式校验只在加载处做一次。

### D2 用户提示、工具结果都是 `type=user`

- `Message::User` 编码为：

```json
{"type":"user","sessionId":"…","uuid":"…","timestamp":"…","cwd":"…","isSidechain":false,"userType":"external","version":"0.1.0","isUserPrompt":true,
 "message":{"id":"msg-1","role":"user","content":"帮我看看这个文件"}}
```

- `content`：内容块恰好只有一个文本块时写成字符串；其余（多块、非文本块、空内容）写成内容块数组，空内容写成空数组。`content` 为字符串的形态只由写侧产生，读侧两种都接受。
- `Message::Tool` 仍编码为 `type=user`，内容块是 `tool_result`：

```json
{"type":"user","sessionId":"…","uuid":"…","timestamp":"…","cwd":"…","isSidechain":false,"userType":"external","version":"0.1.0",
 "message":{"id":"msg-2","role":"user","content":[{"type":"tool_result","tool_use_id":"call-1","content":"文件内容…"}]}}
```

- 工具结果不再有顶层 `type=tool`；读取时按「`type=user` 且 `content` 含 `tool_result` 块」还原为工具结果消息。一条 user 条目里既有 `tool_result` 又有其他块时按工具结果消息处理（写侧不会产生这种混合）。
- user 条目不写 `usage`、`isApiError`、`stopReason`、`modelResponseId`；`synthesized` 只在为真时写。

### D3 助手消息

```json
{"type":"assistant","sessionId":"…","uuid":"…","timestamp":"…","cwd":"…","isSidechain":false,"userType":"external","version":"0.1.0",
 "message":{"id":"msg-3","type":"message","role":"assistant",
   "content":[{"type":"text","text":"…"},{"type":"tool_use","id":"call-1","name":"Read","input":{"file_path":"…"}}],
   "providerId":"anthropic","modelId":"claude-sonnet-4-5",
   "usage":{"input_tokens":12,"cache_creation_input_tokens":0,"cache_read_input_tokens":8,"output_tokens":34},
   "isApiError":false,"stopReason":"end_turn",
   "metadata":{"module":"plan"}}}
```

- `message` 带 `id`、`type: "message"`、`role: "assistant"`、`content` 数组；`content` 恒为数组。
- `providerId`、`modelId` 是本次请求实际使用的提供方与模型标识，只在有值时写；它们来自会话消息头的扩展元数据（由 agent-runtime 在写助手消息时打上），落盘时搬进消息体，不再留在条目顶层。
- 其余助手消息扩展属性收进 `metadata: {kv}`，同时从条目顶层移除；静音标记（`isMute`）与来源细分（`subtype`）沿用条目顶层。读取时 `metadata` 与两个标识字段合并回消息头元数据。
- `usage` 四个字段是蛇形：`input_tokens`、`cache_creation_input_tokens`、`cache_read_input_tokens`、`output_tokens`。
- `usage`、`modelResponseId` 只在有值时写，`isApiError` 只在为真时写，`stopReason` 只在有值时写；读侧缺省分别为「无」「false」「无」。
- 工具调用 `tool_use` 块不再有独立条目，只作为助手消息的 `content` 块。
- 模型标识由产生回复的 `agent-runtime` 写进消息头元数据：回复开始时已解析出的模型（含回退模型）就是本条消息的 `modelId`，`providerId` 是同一次请求的路由。

### D4 内容块

| 块 | 落盘形态 |
|---|---|
| 正文 | `{"type":"text","text":"…"}` |
| 思考 | `{"type":"thinking","thinking":"…"}` |
| 工具调用 | `{"type":"tool_use","id":"…","name":"…","input":{…}}` |
| 工具结果 | `{"type":"tool_result","tool_use_id":"…","content":"…"}`；`is_error` 为真时多一个 `"is_error":true` |
| 图片 | `{"type":"image","value":…}` |
| 文档 | `{"type":"document","value":…}` |

判别字段由 `part_type` 改为 `type`，其余字段名不变。读侧只认 `type`：`part_type` 形态不再识别（用户已确认不做旧格式兼容），无法识别的块与字段不全的块照旧跳过。

### D5 system 条目保持现有信封

- `type=system` 的普通消息仍是 `message: {id, content, …}`，不加 `role`；只有内容块判别字段改为 `type`。
- init（`type=system`、`subtype=init`、身份字段在顶层）、压缩边界、回退边界（`subtype` 加只带 `id` 的 `message`）、操作（`type=operation`）的结构都不变，只由 D1 补 `sessionId` 与 `version`。

### D6 附件与扩展

```json
{"type":"attachment","sessionId":"…","uuid":"…","timestamp":"…","cwd":"…","isSidechain":false,"userType":"external","version":"0.1.0","isMute":true,
 "message":{"type":"date_change","content":"Today's date is now 2026-12-14.","partKind":"text","messageId":"msg-4"}}
```

- 顶层仍是 `type=attachment` / `type=extension`，载荷全部收进 `message`：`type` 是提供方子类型（原顶层 `subtype`），`content`、`partKind`、`messageId` 原样搬入；扩展条目形态相同。
- 消息头的扩展元数据（含 `isMute`）仍平铺在条目顶层，读取逻辑不变。

### D7 落盘形态由契约类型给出，编码只做序列化

- CodeAgentContracts 的转录条目类型直接使用消息协议形态（`UserEntry`/`AssistantEntry`/`ProviderEntry` 与内层 `UserMessage`/`AssistantMessage`/`ProviderMessage`，内容块 `MessagePart` 以 `type` 判别）。契约类型序列化出来就是磁盘形态。
- `session::codec::message_entry` 只把会话消息的字段填进契约类型；`transcript::entry_value` 对 `EntryInput::TranscriptMessage` 只做 `serde_json::to_value`。读取侧用 `serde_json::from_value::<TranscriptMessage>` 反序列化后投影，不再有手写的 JSON 拼装/解析。
- `message_api::inline_entries` 走同一条 `entry_value` 并补会话归属。

### D8 读取规则

`codec::project` 按顶层 `type` 分派：

- `system` + `subtype=init` → 会话初始化记录（不变）；`system` + `compact_boundary` / `revert_boundary` → 边界消息（不变）；其余 `system` → system 消息。
- `user`：解析 `message.content` 后，含 `tool_result` 块 → 工具结果消息，否则用户消息。
- `assistant` → 助手消息；`modelResponseId`、`usage`、`isApiError`、`stopReason` 从内层 `message` 读，`usage` 按蛇形四字段读。
- `attachment` / `extension`：内层 `message` 的 `type` 是提供方子类型，`content`、`partKind`、`messageId` 从 `message` 读。
- 条目顶层结构字段增加 `isUserPrompt`，它不收回消息头元数据。
- 未知顶层 `type`（含旧的 `tool`）仍按「不是会话消息」丢弃，与现有未知条目处理一致。

### D9 `isUserPrompt` 由产生方设置

产生方（agent-runtime 收到 `InputOrigin::User` 的输入）在消息头元数据写 `isUserPrompt`；codec 把它落成 `UserEntry.is_user_prompt`（顶层 bool，false 不写），不再按内容推断。工具结果、附件、合成通知、压缩摘要都不设置。读取时该字段收回消息头元数据。

### D10 不兼容旧格式

只认新形态。旧的顶层 `type=tool`、`part_type` 内容块、`message.isApiError` / `message.usage`（驼峰）/ 顶层 `subtype`+`content` 的附件、`message.role` 都不再识别；契约层的磁盘判别同时去掉 `tool` 标签。升级前的会话文件读不回用户、助手、工具消息，恢复出的会话为空历史，不写任何迁移代码。

## 落盘示例（一整段对话）

```json
{"type":"user","sessionId":"s-1","uuid":"u-1","timestamp":"2026-12-15T03:00:00.000Z","cwd":"/w","isSidechain":false,"userType":"external","version":"0.1.0","isUserPrompt":true,
 "message":{"id":"msg-1","role":"user","content":"读一下 Cargo.toml"}}
{"type":"assistant","sessionId":"s-1","uuid":"u-2","timestamp":"2026-12-15T03:00:01.000Z","cwd":"/w","isSidechain":false,"userType":"external","version":"0.1.0",
 "message":{"id":"msg-2","type":"message","role":"assistant","content":[{"type":"tool_use","id":"call-1","name":"Read","input":{"file_path":"Cargo.toml"}}],"stopReason":"tool_use"}}
{"type":"user","sessionId":"s-1","uuid":"u-3","timestamp":"2026-12-15T03:00:02.000Z","cwd":"/w","isSidechain":false,"userType":"external","version":"0.1.0",
 "message":{"id":"msg-3","role":"user","content":[{"type":"tool_result","tool_use_id":"call-1","content":"[workspace]"}]}}
{"type":"assistant","sessionId":"s-1","uuid":"u-4","timestamp":"2026-12-15T03:00:03.000Z","cwd":"/w","isSidechain":false,"userType":"external","version":"0.1.0",
 "message":{"id":"msg-4","type":"message","role":"assistant","content":[{"type":"text","text":"这是一个 Rust workspace。"}],
   "usage":{"input_tokens":12,"cache_creation_input_tokens":0,"cache_read_input_tokens":8,"output_tokens":34},"stopReason":"end_turn"}}
```

## 文件结构

| 文件 | 职责 | 归属任务 |
|---|---|---|
| `crates/core/plugins/context-management/session-management/src/codeagent/session/codec.rs` | `encode_transcript_message`：按变体产出新落盘形态；`project` / `conversation_from_disk` / `provider_from_disk` / `parse_blocks` 按新形态读取；`is_user_prompt` 判定并写入 `isUserPrompt` | 1.1、1.2 |
| `.../src/codeagent/transcript/transcript.rs` | `entry_value` 把消息条目交给 `encode_transcript_message`；`append_entry` 与新增的 `with_entry_envelope` 为每条条目补 `sessionId` / `version` | 1.3 |
| `.../src/codeagent/session/message_api.rs` | `inline_entries` 改走 `entry_value` 并补 `sessionId` | 1.3 |
| `.../src/codeagent/transcript_jsonl/lite.rs` | 首条提示扫描按新形态取文本（字符串或 `type=text` 块） | 1.4 |
| `.../src/codeagent/transcript_jsonl/replay.rs` | 内联条目的合法性判定：去掉 `tool`，附件载荷改看 `message.type` | 1.4 |
| `.../src/codeagent/transcript_jsonl/{format,load,replay}.rs`、`store/{append,branch,fork,repair}.rs` | 删除版本头行：格式版本写在首条条目上；写入侧补 `format`、读取侧从首条条目取版本；branch / clone / 子代理文件同样规则 | 1.9 |
| `crates/core/contracts/context-management-contracts/src/transcript/transcript_ext.rs` | `EntryType::from_disk` 的消息标签去掉 `tool` | 1.4 |
| `crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/{reply_events_invoke,session_append_invoke,llm_request_invoke}.rs` | 助手消息在扩展元数据里带上产出它的 `providerId` / `modelId`，随条目落盘 | 1.10 |
| `crates/core/bootstrap/tests/session_attachment_injection.rs` | 附件断言改读内层 `message`，用户提示按 `isUserPrompt` 识别 | 1.5 |
| `.../session-management/tests/**`、`.../context-management-contracts/tests/**` | 落盘断言、编解码、格式、重放、lite、黑盒用例按新形态更新 | 1.5 |

## Test Design

| 规格场景 | 测试 | 断言要点 |
|---|---|---|
| 用户提示带 `isUserPrompt` 与字符串 `content` | `tests/session_message_blackbox.rs` | `prompt_async` 输入后的用户条目顶层 `isUserPrompt` 为 `true`，`message.role` 为 `user`，`message.content` 是字符串 |
| 每个条目都有 `sessionId` 与 `version` | `tests/codeagent_session.rs` | 会话文件每一行都有非空 `sessionId`（等于会话 ID）与 `version` |
| 工具结果并入 `type=user` | `tests/codeagent_transcript_jsonl.rs`、`tests/unit/codeagent/session/codec/tests.rs` | 盘上没有 `type=tool` 行；工具结果条目的 `message.content[0].type` 为 `tool_result`；读回是工具结果消息 |
| 助手消息协议化 | `tests/unit/codeagent/session/codec/tests.rs` | 助手条目 `message.type` 为 `message`、`role` 为 `assistant`，`usage` 四字段蛇形，工具调用块为 `tool_use` |
| 附件与扩展收进内层 `message` | `tests/session_message_blackbox.rs`、`tests/codeagent_session.rs` | `type=attachment` 条目的 `message.type` 是提供方子类型，`message.partKind`、`message.messageId`、`message.content` 就位，重启后视图不变 |
| system 条目只有块判别变化 | `tests/unit/codeagent/session/codec/tests.rs` | system 条目 `message` 里没有 `role`，内容块判别为 `type` |
| 旧格式不再识别 | `tests/unit/codeagent/session/codec/tests.rs`、`tests/unit/codeagent/transcript_jsonl/format/tests.rs` | `part_type` 块被跳过；`type=tool` 行不是消息条目 |
| lite 摘要取到首条用户提示 | `tests/unit/codeagent/transcript_jsonl/lite/tests.rs` | `first_prompt` 从字符串与数组两种 `content` 都能取到文本 |
| 内联条目与直接追加同形 | `tests/unit/codeagent/transcript_jsonl/replay/tests.rs` | `op.with` 内联条目的形状与 `append_entry` 写出的一致（含 `sessionId`） |
| 契约磁盘判别去掉 tool | `crates/core/contracts/context-management-contracts/tests/transcript_ext.rs` | `from_disk("tool", _)` 返回 `None`，其余消息标签不变 |
