# `prompt_async` 系统提示词改由 context 插件在 `agent.loop_start` 写入

## Context

`session-controller/src/api/prompt_async.rs` 的 `submit_prompt` 在 `run_agent` 之前调用 `apply_system_prompt`：参数存在时从宿主根上下文解析 `ContextService`，取不到会话上下文就先创建，再调用 `set_system_prompt` / `append_system_prompt`；服务缺席或写入失败分别映射成 `unavailable` / `not_found` / `conflict` / `validation` 并拒绝输入。`plugin.rs` 为此在 `inject` 里声明 `ContextService` 为可选依赖。

Runtime 在 `agent-runtime/src/v2/runtime/worker.rs::execute_run` 里、`loop_handle.run()` 之前发布 `AgentLoopStartEvent`（`agent-runtime/agent.loop_start`），载荷是 `AgentLoopStart { session_id, submission_id, agent_context }`；分发用 `parallel`，等待全部订阅方完成后才启动 Loop，订阅方错误不阻断。`agent_context` 是该 Run 启动时按实例当前配置拼出的快照；实例配置在每次输入受理（准入）时合并刷新，活动 Run 的快照在它启动时已冻结。

`RunAgentRequest` 没有承载单次输入附带数据的字段，`AgentOptions::extras`（`BTreeMap<String, serde_json::Value>`）是唯一能随输入到达 `agent_context` 的扩展位；准入规则对 `extras` 是「非空即整体替换、空值沿用」，`SessionProfiles::bind_request` 已经用它在放 `codeagent.session-profile.v1`。

### 横切约定

策略: 自主设计
参考源: `session-management/src/plugin/codeagent/context.rs::register_tool_phase`（本插件订阅 agent-runtime 事件并调用自身 `Context` 的写法）；`extension-context/src/plugin.rs` 对 `AgentLoopStartEvent` 的 `global` 订阅写法；`core-runtime-services/src/llm/profiles.rs` 在 `extras` 里放约定键的写法。

- 改动限于 `context-management` 域（契约 crate 与 `session-management` 插件）与 `session-controller` 的 `prompt_async` 入口；不动契约仓、`agent-runtime`、`core-wire`。
- 不新增依赖：三个 crate 都已依赖 `serde` / `serde_json` / `agent-runtime-contracts`。
- 日志沿用 `context.rs` 的写法：`tracing::warn!(target: LOG_TARGET, "<fixed_sentence>")`，不记提示词正文。
- 测试放在各 crate 的 `tests/`：context 插件的用例进 `tests/codeagent_context/system_prompt.rs`，事件外层构造进 `tests/support/agent_runtime_events.rs`；session-controller 的 HTTP 用例改写既有系统提示词用例。
- 生产代码不新增 `unwrap` / `expect`；内部类型 `pub(crate)`。

## Goals / Non-Goals

目标：`system` / `append_system_prompt` 由 context 插件在触发该 Run 的 `agent.loop_start` 上写进会话上下文，首个 Turn 即按新提示词组装；`session-controller` 不再承担任何上下文副作用，也不因此拒绝输入。

边界：不改 `AgentLoopStart` 载荷与 Runtime 的事件发布顺序；不改 `prompt_async` 的请求 / 响应 DTO；不把系统提示词写入做成可重试的持久化操作；不改变替换链本身的语义（替换取代基线、追加接在末尾、两项独立、按会话隔离）。

## Decisions

### 文件结构

路径缩写仅用于本表：C=`crates/core/contracts/context-management-contracts`，S=`crates/core/plugins/context-management/session-management`，SC=`crates/core/plugins/session-controller`。

| 文件 | 职责 | 依据 | 归属任务 |
|---|---|---|---|
| C/src/context/system_prompt_request.rs | 新增：约定键 `SYSTEM_PROMPT_REQUEST_KEY` 与参数结构 `SystemPromptRequest` | D1 | 1.2 |
| C/src/context/mod.rs | 导出新模块 | D1 | 1.2 |
| SC/src/api/prompt_async.rs | 删除上下文相关逻辑；`write_system_prompt_request` 把两项参数写进 `options.extras` | D2 | 1.2 |
| SC/src/plugin.rs、SC/src/api/mod.rs | 去掉 `ContextService` 可选依赖声明 | D2 | 1.2 |
| S/src/plugin/codeagent/context.rs | 新增 `register_system_prompt`（`agent.loop_start` 订阅者）与 `write_system_prompt` | D3 | 1.2 |
| S/tests/codeagent_context/system_prompt.rs | `loop_start` 携带 / 只带追加 / 无可用请求 / 未登记会话 四个用例 | D4 | 1.1 |
| S/tests/support/agent_runtime_events.rs | 新增 `loop_start_event` 外层构造 | D4 | 1.1 |
| SC/tests/plugin.rs | 系统提示词用例改为断言实例配置扩展字段；删除上下文替身 | D4 | 1.1 |

### D1. 参数随实例配置走，键与结构由 context 契约定义

`SystemPromptRequest { system: Option<String>, append: Option<String> }`（`serde`，`None` 不序列化）放在 `context-management-contracts::context::system_prompt_request`，约定键 `codeagent.context.system-prompt-request.v1`。写方（session-controller）与读方（context 插件）都只依赖这份契约，键名与字段名不在两处各写一遍。

不用 `AgentOptions::system_prompt`：它是实例的基线系统提示，替换链的语义是「整体取代基线」，混用会把「替换」变成「追加一段」。

### D2. session-controller 只写扩展字段

`apply_definition` 之后、`bind_request` 之前，把两项参数序列化进 `options.extras`；两项都没传时不写键。删除 `apply_system_prompt` / `session_context` / `context_error`，`inject` 不再声明 `ContextService`：`prompt_async` 不再因上下文能力缺席或写入失败而拒绝输入。

### D3. context 插件订阅 `agent.loop_start`

`ContextPlugin::apply` 里以 `Listener::<AgentLoopStartEvent>::observer` + `ListenerOptions::global()` 订阅（事件从 Runtime 根上下文发出，非全局监听收不到）。闭包捕获本插件的 `Arc<Context>`：从 `agent_context.extras[KEY]` 反序列化出 `SystemPromptRequest`（失败或两项皆空视为没有请求），再依次调用 `set_system_prompt` / `append_system_prompt`。这与原来 HTTP 处理器的调用顺序一致：替换先于追加，没传的一项不触碰。失败只记 `system_prompt_write_failed_at_loop_start`。

会话上下文此时已存在：Runtime 在创建实例时经 `prepare_session` 取或建会话上下文，早于 `agent.loop_start`；未登记的会话按 `SessionNotFound` 走告警分支，不影响别的会话。

### D4. 测试策略

context 插件的用例走真实 Cordis 运行时：挂载 `ContextPlugin` 后在根上下文上以 `Broadcast` 路由并行分发 `AgentLoopStartEvent`，再从会话上下文句柄读组装后的系统提示段。session-controller 的 HTTP 用例改为断言 Runtime 替身收到的 `AgentOptions::extras`。

## Risks / Trade-offs

- [契约变化：不再拒绝输入] 上下文服务缺席或写入失败不再让 `prompt_async` 返回 503，输入照常受理，失败只能告警。换取的是入口插件与上下文域解耦，以及写入时机与 Run 对齐。
- [实例级配置的固有语义] 排队输入的参数在该输入受理时合并进实例配置；若在它开始前又有别的输入被受理，后者的 `extras` 整体替换前者的，先排队的输入会按后受理的配置启动。这与模型、工具策略等实例级配置的既有规则一致，本次不单独处理。
- [活动 Run 不受影响] 活动 Run 的 `agent_context` 在启动时冻结，之后受理的输入带来的参数不会出现在它的 Turn 里；这一点由 Runtime 的快照机制保证，本次不额外测试。

## Test Design

- T1 `prompt_async_carries_both_system_prompt_parameters_to_the_runtime`（改写自原“写入两次”用例）：两项都传 → 202，扩展字段约定键下为 `{ system, append }`；宿主没有挂载上下文服务。
- T2 `prompt_async_carries_only_the_system_prompt_parameter_that_was_given`（改写自原“只写一项”用例）：只传追加 → 键下只有 `append`。
- T3 `prompt_async_without_system_prompt_parameters_carries_no_request`（改写自原“无参数不依赖上下文服务”用例）：都不传 → 没有约定键。
- T4 既有 `blocked_session_ready_leaves_shared_settings_and_runtime_untouched` 去掉上下文断言，其余不变。
- T5 `loop_start_writes_the_request_carried_by_the_instance`（新）：实例配置带两项 → 系统提示段为 `["CUSTOM", "APPEND"]`。
- T6 `loop_start_writes_only_the_entries_that_were_given`（新）：只带追加 → `["SYS", "APPEND"]`。
- T7 `loop_start_without_a_usable_request_leaves_the_prompt_untouched`（新）：没有键、或键下不是合法请求 → `["SYS"]`。
- T8 `loop_start_for_an_unregistered_session_does_not_touch_other_sessions`（新）：未登记会话 → 分发完成，本会话仍为 `["SYS"]`。
