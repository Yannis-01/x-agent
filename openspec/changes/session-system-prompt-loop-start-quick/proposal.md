## Why

`prompt_async` 请求里的 `system` / `append_system_prompt` 目前由 `session-controller` 在把输入交给 Runtime **之前**直接写进会话上下文（`apply_system_prompt`）。这让 HTTP 入口插件承担了本应属于上下文域的副作用：它要提前创建会话上下文（“与 Runtime 首轮创建等价”）、按名称解析 `ContextService`，写入失败还会以 503 拒绝一条本可受理的输入；排队输入的参数更会在受理那一刻立刻生效，提前作用到同会话正在活动的 Run。

Runtime 在每个 Run 进入 Loop 之前发布 `agent-runtime/agent.loop_start`（`AgentLoopStartEvent`），携带实例上下文快照，并行分发会等待订阅方完成后才启动 Loop。系统提示词的落地应当由 **context 插件**在这个触点上完成：参数随输入进入实例配置，context 插件订阅 `loop_start` 读回参数，调用它自己的 `set_system_prompt` / `append_system_prompt` 写进会话上下文。

## What Changes

- `context-management-contracts` 新增约定：`SystemPromptRequest`（`system` / `append` 两项）放在 `AgentOptions::extras` 的 `codeagent.context.system-prompt-request.v1` 键下随输入受理；两项都没传时不写。
- `session-controller` 的 `prompt_async` 不再触碰会话上下文：不再解析 `ContextService`、不再提前创建上下文、不再在受理前写入，只把请求里的两项参数写进实例配置的扩展字段；相应地不再因上下文服务缺席或写入失败而拒绝输入。
- context 插件（`session-management` 的 `ContextPlugin`）新增 `agent.loop_start` 订阅者：从事件里的 `agent_context.extras` 读回 `SystemPromptRequest`，依次调用 `set_system_prompt` / `append_system_prompt`；没带参数或参数格式不符时不做任何事，写入失败只记一条固定文案的告警，不阻断 Loop。
- 写入发生在该 Run 的 Loop 启动之前（Runtime 等待并行分发），因此本次 Run 的首个 Turn 即按新提示词组装；活动 Run 的实例上下文在它启动时已冻结，不受之后受理的输入影响。

## Capabilities

### New Capabilities

- `session-system-prompt-loop-start`：`prompt_async` 的系统提示词参数如何随输入进入 Runtime，以及 context 插件在 `agent.loop_start` 上把它写进会话上下文。

### Modified Capabilities

无已发布的 openspec/specs 条目。

## Impact

改动涉及三个 crate：

- `crates/core/contracts/context-management-contracts`：新增 `context::system_prompt_request` 模块（约定键与参数结构）。
- `crates/core/plugins/session-controller`：`api/prompt_async.rs` 改为写扩展字段，删除上下文相关逻辑；`inject` 不再声明 `ContextService` 可选依赖；HTTP 用例改为断言扩展字段。
- `crates/core/plugins/context-management/session-management`：`plugin/codeagent/context.rs` 新增订阅者；`tests/codeagent_context/system_prompt.rs` 新增 `loop_start` 用例。

不改 wire DTO、HTTP 路径与成功响应结构；`prompt_async` 不再返回由系统提示词引起的 `unavailable` / `not_found` / `conflict` / `validation`。实例配置是实例级状态：排队输入的参数在该输入受理时合并进实例配置，若在它开始前又有别的输入被受理，后者的扩展字段会覆盖前者的（与模型、工具策略等实例级配置的既有语义一致）。
