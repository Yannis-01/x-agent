## Why

子代理会话的转录落在 `{project_dir}/{parent_session_id}/subagents/agent-{session_id}.jsonl`，而
`SessionApi::open_session(session_id, cwd)` 至今只有「按会话 ID 定位」一种入口：未登记的子代理会话
靠 `Layout::find_session_agent_file` **扫描全部项目目录**兜底。这带来三个后果：

1. **不能断言父子关系**：只要文件名里的 ID 对得上就打开，客户端传错父会话也不会暴露（`get_sub_session`
   已经用 `TranscriptTarget::SubSession` 解决了查询侧，打开侧没有对应入口）；
2. **落点歧义静默取胜**：同一会话 ID 出现在多个项目/多个父目录下时（父会话 `cd` 后拷而不是迁、
   同 ID 复用等），取 mtime 最新者，调用方无从得知读到的是哪一份；
3. **成本**：每次打开未登记的子代理会话都要遍历 `projects/*/*/subagents/`，而调用方（HTTP 消息端点、
   派发层续命）其实知道父会话。

## What Changes

- 契约仓 `SessionApi::open_session` 增加 `parent_session_id: Option<&SessionId>` 参数：`Some(parent)`
  是**事实断言**——只在该父会话目录的 `subagents/agent-{session_id}.jsonl` 精确定位，定位不到即
  `NotFound`，**不回落**全局扫描；`None` 与今天逐字节相同（按会话 ID 两级定位）。
- 本仓 `Session::open` / `read_history` 按参数选择转录目标：`Some` → `TranscriptTarget::SubSession`，
  `None` → `TranscriptTarget::Session`；恢复出的 `SessionContext.parent_session_id` 取「init 记录 →
  断言」回退，与查询侧 `Facts::from_init` 的口径一致。
- 本仓仓内全部 `open_session` 调用点补 `None`（行为不变）；HTTP `GET /session/{session_id}/message`
  接受可选 `parentSessionId` 并把它透传给打开动作，使精确打开在线上可达。
- 契约仓 `core-wire` 的 `SessionMessagesQuery` 增加可选 `parentSessionId`（线上形状与 OpenAPI 一致）。
- 不改变：已登记会话的幂等返回（忽略 `cwd` 与断言）、`fork_session` 的落点、`get_sub_session` 的语义。

## Capabilities

### New Capabilities

- `session-subagent-open`: 按父会话精确打开子代理会话（父子关系由落点直接给出，不走全局扫描）

### Modified Capabilities

（无；`session-subagent-transcript` 的两级定位与 `session-subagent-query` 的查询语义保持不变。）

## Impact

- 契约仓：`crates/context-management-contracts/src/session/session/api.rs`、
  `crates/core-wire/src/requests/session/mod.rs`。
- 本仓：`crates/core/plugins/context-management/session-management/src/codeagent/session/{lifecycle,session}.rs`、
  `src/plugin/codeagent/session_http.rs`，以及 `SessionApi` 的 6 处测试假实现。
- 兼容性：`None` 时行为与响应字段完全不变；`open_session` 是签名级破坏性变更（Rust 无默认参数），
  仓内 1 个真实实现 + 6 个测试假实现 + 约 40 个调用点同批适配。
- 数据：无格式变更（`parentType` 与落点已在前两批落地）。
