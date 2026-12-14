## Why

`ContextContextApi::get_request_context` 当前的顺序是：组装 base（系统提示、消息、工具）→ 发布 `pre/context` → 应用 pre 决策 → 立即发布 `post/context` → 应用 post 决策。

`pre/context` 与 `post/context` 完全串行、中间没有任何步骤；两者载荷都带 `messages`/`tools`，覆盖项（`system_message_edits` / `tools_override` / `additional_attachments`）完全相同。pre 只是“装配之后再跑一遍”，没有独立语义。更实际的问题是 pre 在装配之后才发布，订阅方无法影响装配输入：`goal` 在 `pre/context` 上用 mapper 删工具，但 session-management 只读决策覆盖项、不读改写后的载荷，工具隐藏实际不生效（`docs/execution-and-scheduling/goal-design.md` 已记录）。

另一侧，`set_system_prompt` / `append_system_prompt` 是会话级持久登记，无法表达“只对这一次请求生效”的覆盖；subagent fork-prefix、旁路提问等使用方需要一次性的 system / tools / messages 覆盖，且不得污染后续请求。

## What Changes

- `pre/context` 前置到装配起点：载荷为四个函数入参 + 装配前读取的原始会话消息与工具清单；订阅方可改写入参，也可直接返回 `RequestContext` 短路。pre 不再提供系统提示 / 工具 / 附件的覆盖项。
- `PreContextDecision` 改为 `Continue(PreContextPayload)` / `Return(RequestContext)`；`PreContextPayload.messages` 从模型适配器消息改为原始会话消息。
- `get_request_context` 增加 `option: Option<RequestContextOption>`，支持 `system_override` / `system_append` / `tools_override` / `tools_append` / `message_override` / `message_append`，只对当次请求生效、不登记不落盘。
- 装配顺序：pre → option（工具在生成系统提示之前生效）→ post；`post` 仍是最后一环。
- 补齐所有 `ContextContextApi` 实现者与调用点，并迁移 `execution-plans` 里构造 `PreContextDecision` 的测试。

## Capabilities

### New Capabilities

- `context-request-pre-option`: `get_request_context` 的 pre 前置语义与仅当次生效的请求级覆盖选项。

### Modified Capabilities

无已发布的 openspec/specs 条目。

## Impact

- 契约仓 CodeAgentContracts `crates/context-management-contracts`：`types.rs` 新增 `RequestContextOption`，`events.rs` 调整 `PreContextPayload` / `PreContextDecision`，`api.rs` 调整 `get_request_context` 签名与文档。
- Core：`context-management/session-management` 实现与测试；`agent-runtime`、`context_btw`、`compact` 调用点补 `None`；`session-controller`、`execution-plans`、`agent-runtime`、`bootstrap` 的测试假实现补参数。
- 不改 wire DTO、`core-openapi` 与 HTTP 响应形状；不改 `RequestContext` 字段。
- 契约仓与 Core 分属两个仓库：契约先合入默认分支，Core 再通过 `cargo update -p context-management-contracts` 跟进；本地联调期间 Core 用 `[patch]` 指向契约仓工作区，提交前移除。
