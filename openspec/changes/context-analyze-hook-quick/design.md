# analyze_context 的明细收集 hook

## Context

`session.context`（`GET /api/v{1,2}/session/{id}/context`）的值来自 `ContextApi::analyze_context`：`session-management` 用 `context_data` 组装分类项、总量、消息分项与四类明细，HTTP 端点再投影成对外 JSON。

四类明细现在恒为空：`report.rs::token_details` 调 `ContextTokenMeterApi::get_token_details`，meter 实现直接返回 `Err(MeterError::EstimateFailed("token details have no provider"))`，调用方把错误收敛成 `TokenDetails::default()`。分类项 `memory` / `skills` 同样没有提供方，恒为 0。

已有的挂载点是返回前的 `post/context/query` waterfall，载荷是 HTTP 响应 JSON。它只覆盖 HTTP 投影，覆盖不到 `/context` 命令与进程内调用共用的强类型结果。

### 横切约定

策略: 自主设计
参考源: `context.rs::hooks::decide` 的 waterfall 分发与 fail-open 写法；`context-query/mod.rs` 的事件命名与契约导出方式；`context_http.rs` 的明细投影。

- 业务代码只改 `crates/core/contracts/context-management-contracts`（C）与 `crates/core/plugins/context-management/session-management`（S）；不动 wire DTO 与 `core-openapi`，不改外部契约仓。
- 插件只使用 `cordis-plugin-sdk`；waterfall 经 `PluginRunContext` 根上下文派发。
- 日志只记事件名与错误分类，不记会话内容。
- 测试放在 crate 的 `tests/`；`src/` 不放内联用例。
- 生产代码不新增 `unwrap` / `expect`；数值字面量带类型后缀。

## Goals / Non-Goals

目标：给 `analyze_context` 一个强类型的明细挂载点，让技能清单、MCP 工具、子代理定义、记忆文件各自的业务域回填自己负责的 token 占用；没有订阅方或分发失败时行为与新增之前一致。

边界：不实现任何业务域的统计（订阅方是各域自己的后续任务）；不改 `ContextData` 的字段结构；不改 meter 的分类计量口径（`categories` 仍由 meter 的提供方给出）；不给 `session.context` 加新字段。

## Decisions

### 文件结构

路径缩写仅用于本表：C=`crates/core/contracts/context-management-contracts`，S=`crates/core/plugins/context-management/session-management`。标「新」的文件为新增。

| 文件 | 职责 | 依据 | 归属任务 |
|---|---|---|---|
| C/src/service/context-analyze/mod.rs（新） | `ContextAnalyzeEvent` 与 `ContextAnalyzePayload` 契约（事件名 `post/context/analyze`） | D1 | 1.2 |
| C/src/context/service/mod.rs | 声明模块并导出事件与载荷 | D1 | 1.2 |
| C/tests/event_names.rs | 断言事件名 | D1 | 1.1 |
| S/src/codeagent/context/hooks.rs | 派发 `post/context/analyze` 并合并回填的明细 | D2 | 1.2 |
| S/src/codeagent/context/mod.rs | `analyze_context` 在 `context_data` 之后调用明细 hook | D2 | 1.2 |
| S/tests/codeagent_context/analyze.rs（新） | 回填到达结果 / 无订阅方两条用例 | D2 | 1.1 |
| S/tests/codeagent_context.rs | 挂载新测试模块 | D2 | 1.1 |

### D1. 强类型载荷，不用响应 JSON

`analyze_context` 是进程内 API，两个消费者都读强类型 `ContextData`：HTTP 端点做投影、`/context` 命令直接渲染。因此载荷是结构体而不是 JSON：

```text
ContextAnalyzePayload { session_id: SessionId, model: ModelRef, details: TokenDetails }
```

`details` 直接复用契约里既有的 `TokenDetails`（`memory_files` / `mcp_tools` / `agents` / `skill_info`），不新增 DTO：这四类正是订阅方要回填的明细，`mcp_tools` 带 `is_loaded`、`agents` 带 `agent_type`，与 HTTP 投影一一对应。事件名沿用 `post` + 操作名的形式：`post/context/analyze`。

`Args = Output = ContextAnalyzePayload`：订阅方拿到载荷、改动 `details`、交给下一层。载荷里的 `session_id` / `model` 不可变，只作为订阅方取数所需的上下文。

### D2. 派发与合并语义

`analyze_context` 的流程变成：取消息视图 → `context_data` 组装基础口径 → 派发 hook → 用回填结果覆盖四类明细 → 返回。

派发复用 `hooks::decide`（`waterfall` + fail-open，日志 `context_hook_failed`）：终端取「原样返回」，因此没有订阅方时结果与今天完全一致；分发失败时保留基础口径，不让一次只读分析失败。

合并时整体替换四类明细：订阅方是这四类明细的权威来源，基础口径里的值（今天恒空）只作为种子传给订阅方，便于后续 meter 提供方同时存在时逐步迁移。

`categories` 不由 hook 改写：`memory` / `skills` 分类值归 meter 的分类提供方，与细明细是两个口径。HTTP 的 `skills.tokens` / `skills.skillCount` 一直是按 skill 明细聚合的，因此订阅方回填 skill 明细后两者同时变得非零。

### D3. skill 只要总 token 与 count

对外契约（`skills: {tokens, skillCount}`）不变，聚合在 HTTP 投影处完成（`skill_info` 求和、计数）。订阅方仍按条回填 `skill_info`，因为 `TokenDetails` 没有聚合字段，而扩展它的定义在外部契约仓；逐条回填可以让聚合值与明细自洽，不引入「只有一个总数但 count 无法表达」的缺口。

## Risks / Trade-offs

- 订阅方回填的明细与 meter 的分类计量可能短期不一致（`categories[skills]` 与 `skills.tokens`）。两者是不同口径，已在 D2 明确；等 meter 的分类提供方落地后由订阅方两侧同时回填。
- 载荷含 `SessionId` / `ModelRef` 使事件依赖 `core-contracts` 类型；与 `CategoryOpts` 已有的依赖一致，不新增外部依赖。

## Migration Plan

一次性合入；无数据迁移。业务域订阅是后续任务（技能清单、MCP 工具、子代理定义、记忆文件各自注册 listener），本 change 不新增订阅方。

## Open Questions

无。
