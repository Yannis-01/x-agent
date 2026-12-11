## Context

动机见 proposal.md。与本次改动相关的现状和约束如下。

- `session.next.tool.progress` 的九个字段由契约仓的 `EventSessionNextToolProgressProperties` 定义，本次不变。
- 发布方现状：Agent Runtime 的 loop 在工具调用开始时把会话、消息、取消句柄、事件作用域和插件上下文登记到 `ToolProgressSites`；`runtime/tool_progress.rs` 用全局监听器接收 `tool.execute.progress`，按调用编号回查后发布。
- 工具运行时发出的 `ToolProgressNotice` 只带调用编号、调用方引用、注册信息和进度数据，不带会话和消息。
- loop 构造工具调用的 `CallContext` 时只写入了 `session_id`，没有写 `turn_id`，也没有代理实例号和消息位置；而 `ctx.tool_blocks` 与当前轮次在准备调用时都已可用。
- 事件落盘需要 `EventScopeBinding`。它由会话级作用域逐级派生：`turn(轮次, 执行).agent(代理实例).tool(调用编号)`。会话级作用域由宿主创建并按会话号缓存，`EventScopesService` 已提供 `session(&str)` 取回。
- 工具运行时插件的 `RuntimeEngine` 已持有宿主 `Context`，可以获取宿主注册的服务。
- 插件边界检查不禁止插件依赖 `core-runtime-services`，目前已有 16 个插件依赖它。

### 横切约定

- 规格对齐 CLI 仓，架构对齐 dsh：进度由工具运行时这一层发布，Agent Runtime 只提供归属信息。
- 契约变更先进入契约仓默认分支，Core 再刷新锁文件；路径依赖只用于本地联调。
- 事件写入失败时取消当前执行，与现有工具完成事件的失败处理保持一致。

### 知识路由

tags: []
routed_skills: []

本机没有安装 bot-brain，知识路由表不可用，本次按代码事实设计。

## Goals / Non-Goals

**Goals:**

- 工具运行时插件成为 `session.next.tool.progress` 的发布方。
- Agent Runtime 删除调用位置登记表和进度监听器，只在提交调用时提供归属信息。
- 对外事件名、九个字段、落盘通道和失败处理保持不变。

**Non-Goals:**

- 不改进度数据的产生方式和合并间隔，不处理上一轮发现的 `output` 字段增量语义问题。
- 不让工具运行时插件依赖 Agent Runtime 插件。
- 不改动契约仓的事件定义。
- 不改变除进度事件之外的其他事件的发布方。

## Decisions

### 文件结构

| 文件 | 变更 | 依据 |
|---|---|---|
| `crates/core-contracts/src/context.rs`（契约仓） | `CallContext` 新增 `agent_instance_id: Option<AgentInstanceId>` 和 `tool_message_id: Option<String>` | 归属信息需经调用上下文传给运行时；`turn_id` 已有 |
| `crates/core-contracts/tests/contracts.rs`（契约仓） | 新增字段的默认值与克隆测试 | 契约仓测试规范，测试放在 `tests/` |
| `crates/tool-execution-contracts/src/services/tool_runtime.rs`（契约仓） | `ToolProgressNotice` 新增 `message_id: Option<String>` | 运行时发通知时把归属带给监听方 |
| `crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/tool_runtime.rs` | `prepare_tool` 增加消息位置参数；`tool_request_context` 写入 `turn_id`、代理实例号和消息位置 | 归属信息在准备调用时才完整 |
| `crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/tool_execution_invoke.rs` | `prepare` 传入消息位置；`notify_tool_started` 删除登记 | 登记职责移出 Agent Runtime |
| `crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/engine.rs` | 删除 `ToolProgressSites`、`ToolProgressSite` 及相关字段和方法 | 同上 |
| `crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/runtime/tool_progress.rs` | 删除 | 发布方移到工具运行时 |
| `crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/runtime/controller.rs` | 删除进度表的创建与注入，删除监听器注册 | 同上 |
| `crates/core/plugins/tools-and-extensions/tool-runtime/src/runtime/engine.rs` | 发进度通知时带上 `message_id` | 通知从调用上下文取归属 |
| `crates/core/plugins/tools-and-extensions/tool-runtime/src/runtime/progress_publication.rs` | 新增：还原工具级作用域，把进度通知投影为公开事件并保存 | 工具运行时成为发布方 |
| `crates/core/plugins/tools-and-extensions/tool-runtime/Cargo.toml` | 新增 `core-runtime-services` 依赖 | 发布方需要会话作用域注册表和宿主投影服务 |

### D1-1. 归属信息通过 `CallContext` 传递，而不是扩展工具调用的参数

在 `CallContext` 上新增 `agent_instance_id` 和 `tool_message_id`，由 loop 在准备调用时写入；`turn_id` 字段已存在，loop 补上赋值。

- 备选一：把归属信息放进 `ToolCall.arguments`。被否决，模型给出的参数不可信，运行时无法区分模型字段和宿主字段。
- 备选二：放进 `ToolCallContext` 的访问策略。被否决，访问策略描述的是「谁可以调用哪个工具」，消息位置不属于访问控制。

`CallContext` 是宿主向工具运行时传递调用背景的既有通道，`session_id` 已经走这条路。

### D1-2. 工具运行时在发出通知的同一处发布公开事件

`RuntimeEngine` 在 `publish_progress` 之后，如果这次调用带有完整的归属信息，就调用进度发布器，把通知投影成 `session.next.tool.progress` 并保存。

- 备选一：工具运行时只发带归属的通知，由 bootstrap 监听并发布。被否决，bootstrap 只持有会话级作用域缓存，仍要按会话下钻，等于把发布逻辑复制到宿主，Agent Runtime 的职责并没有真正移走，只是换了个持有者。
- 备选二：每个工具自己发布。被否决，工具体不应感知事件作用域和公开事件契约。

发布点和通知点在同一处，可以保证「插件级监听器看到进度」和「事件流里有进度」来自同一次上报。

### D1-3. 工具运行时用现有的会话作用域还原工具级作用域

发布器通过 `EventScopesService::session(会话号)` 取回会话级作用域，再按 `turn(轮次号, 执行号).agent(代理实例号).tool(调用编号)` 派生出工具级作用域。四个标识全部来自 `CallContext` 和调用编号，不需要新增接口。

- 降级：任一标识缺失，或会话作用域尚未绑定（宿主没有开启公开事件）时，跳过公开事件，不中断工具执行。插件级监听器照常收到通知。

会话号缺失时 `ToolCallContext::new` 本来就会拒绝调用，所以这里只会遇到轮次、代理或消息位置缺失的情况，例如不经 loop 发起的直接调用。

## Test Design

| Spec | 测试 | 位置 |
|---|---|---|
| 归属完整的调用发布进度事件 | `progress_with_full_origin_is_published` | tool-runtime `tests/progress_publication.rs` |
| 缺少消息位置的调用不发布公开事件 | `progress_without_message_id_is_not_published` | 同上 |
| 会话作用域未绑定时跳过发布且不取消调用 | `progress_without_session_scope_is_skipped` | 同上 |
| 发布的事件字段与通知一致 | `published_progress_matches_notice_fields` | 同上 |
| 落盘失败时取消调用 | `publication_failure_cancels_the_call` | 同上 |
| loop 把轮次、代理和消息位置写入调用上下文 | `prepare_passes_origin_to_call_context` | agent-runtime `tests/loop_part_events/scoped.rs` |
| Agent Runtime 不再登记调用位置 | 编译期保证 | 删除 `ToolProgressSites` 后无可引用符号 |

## Review Focus

- 工具运行时新增依赖后，插件边界检查必须通过：`python -B scripts/check_plugin_boundaries.py`。
- 作用域派生规则与 loop 现有写法一致，工具完成事件的归属不能变化：`agent-runtime` 的 `loop_part_events` 全量测试。
- 没有完整归属的调用路径不能出现取消或失败：`tool-runtime` 现有的进度合并测试保持通过。

## Risks / Trade-offs

- [契约字段跨两个仓] → 契约仓先合入，Core 刷新锁文件后再合入；本地用路径补丁联调。
- [作用域派生规则在 loop 和工具运行时各写一次] → 两处都是对 `EventScopeBinding` 现有方法的连续调用，不复制实现；新增一条断言工具级作用域来源的测试防止漂移。
- [工具运行时职责扩大] → 进度发布放在独立模块，不进入调用执行的主路径；缺归属时直接跳过。

## Migration Plan

1. 契约仓合入 `CallContext` 的两个新字段和 `ToolProgressNotice.message_id`。
2. Core 刷新锁文件；loop 写入归属、工具运行时开始发布、Agent Runtime 删除登记表和监听器，三处在同一个提交内完成。
3. 回滚时整体回退该提交。事件字段未变，客户端无感。
