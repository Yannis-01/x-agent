# Agent协同 · 子代理设计：实现状态与 TODO

> 本文是 [Agent协同 · 子代理（Subagent）设计](../subagent.md) 的一部分，包含原设计文档的第 3.1.6.12 节。各章内容原样保留，章节编号沿用拆分前的设计文档。

## 3.1.6.12 实现状态与 TODO

> 本表是文档与实现之间的"欠账清单"，按**实际交付**分三档：✅ 已落地 / 🟡 已降级（路径在、能力缺）/
> ⛔ 未落地。降级项只接端口、不做能力；替换 provider 或补映射即可启用，不改变上层业务代码。
> 门禁现状：catalog/SSOT/边界/测试布局/workspace 全绿。

| 能力 | 当前状态 | 依赖/前置 | 接线点 | 验收 |
|---|---|---|---|---|
| 子代理定义目录 | ✅ 已落地 | `subagent-management`（`codeagent.subagent.catalog`） | `SubagentDefinition::resolve_definition`（§2.7） | 定义可查、`mode` 过滤、`Primary` 拒绝 |
| 同步子代理 | ✅ 已落地 | session / agent_runtime / tool_runtime | `Subagent::dispatch` → `SyncExecution::execute` | `create_session`→`run_agent`→`wait_submission` 返回 `SyncResult` |
| 终止 / 续命 / 结果查询 / 批量等待 / 列表 | ✅ 已落地 | 进程内派发台账（`DispatchGate`） | `terminate`/`resume_stopped`/`get_subagent_result`/`wait_subagents`/`list_subagents` | 终态、摘要、用量、输出位置可读；归属校验生效 |
| 恢复候选 + 批量恢复 | ✅ 已落地（进程内） | 派发台账 | `query_recovery_candidates`/`batch_recover` | 只列 `Failed` 且 `error_type` 已知的记录；推荐/手动分类；单个失败不影响其余 |
| 派发门控（深度 5 / 会话并发 10） | ✅ 已落地 | `GateSettings`（3 个兼容环境变量） | `DispatchGate::reserve`（`subagent/gating.rs`） | 超限返回 `NestedDepthExceeded`/`ConcurrencyExceeded`；先深度后并发 |
| 模型解析（inherit / provider-model / 裸名 + effort） | ✅ 已落地 | 模型服务允许空 provider | 派发层解析 → `AgentOptions.model`（§2.7） | 三类取值可解析；`effort` → `reasoning_effort` |
| 四个工具 + 有序清理 | ✅ 已落地 | tool_runtime | `tools/{agent_tool,team_tools,message_tool}.rs`；defer 内 `unregister` → `drain_registration` | 注册名恰为 `Agent/TeamCreate/TeamDelete/SendMessage`；清理不残留 |
| `interactive` 语义 | ✅ 契约已落地，Runtime 已接入 | agent-runtime | `status(session).interactive`（§5.7） | 默认 `true`；fork 判定可用 |
| 后台子代理（异步执行 + 通知） | 🟡 已降级：路径在、Task 缺 | 任务运行时 | `TaskRuntimePort`（当前 `DisabledTaskRuntime`） | 端口不可用时 `actual_form = Sync`、不登记任务、不发 `task.*`；可用时 `register` + 立即返回 |
| 继承型 fork | 🟡 已降级：在 `fork_session` **之前**拒绝 | 任务运行时 + `fork_session` 真实实现（当前桩） | `InheritedExecution::execute` | 缺能力返回 `BackgroundUnavailable`；不产生孤儿会话；`workspace_*` 恒 `None`（隔离未落地） |
| 2 个恢复 REST 路由 | ⛔ 未落地（N1） | http-server / SDK 交付单元 | §3.1.6.6 §2 | 路由可调用、错误信封按 `plugin-http` |
| `task.*` 事件 + SSE | ⛔ 未落地（N2） | Task 插件发射 + bootstrap `EventMapping` | `TaskRuntimePort` + §3.1.6.6 §3 | 4 类事件按 core-wire、SSE 可见 |
| 真实 `TaskService` 集成 | ⛔ 未落地（N3） | Task 插件（`reserved`） | `TaskRuntimePort` provider | 登记/推进/结算/终止走真实任务台账 |
| 隔离工作副本（临时 worktree） | ⛔ 未落地（N6） | `session-worktree` / `WorkspaceProvider` | `InheritedExecution`（当前不建） | 继承型可建可收尾；有变更保留 |
| 附件瀑布 Mapper | ⛔ 未落地（N5） | context/attachments 序列化注册 | 团队名册静态段之外 | 邮箱排空、心跳状态注入 |
| 模型角色别名 `smallModel/mainModel/deepModel` | ⛔ 未落地（N9，**显式失败**） | `ModelSelector.resolve_role` + `SessionModelChoice → ModelRef` | 定义解析 | 返回 `UnsupportedModelAlias`，不静默丢配置 |
| 跨重启续命/恢复 | ⛔ 未落地（N10） | 持久化派发台账 | `resume_stopped`/`batch_recover` | 重启后按 `SessionRecordMissing` 拒绝（当前行为即契约） |
| per-run 预算 `loop_limits` | ⛔ 未落地（N8） | agent-runtime-contracts + Runtime worker | `RunAgentRequest.loop_limits` | 定义 `max_turns` 可强制 |
| 通知去重/预算 | ⛔ 未落地 | 任务运行时（`finish` 防重 + `EventMarkers`） | 结果层 | 单终态单通知、每轮预算 |
| 上下文插件消费 `AgentOptions.system_prompt` | 上游接入项 | context-prompt | 派发层写入 `AgentOptions.system_prompt`（§2.7） | 定义提示在上下文中生效 |
| 子会话清理（父会话删除/关闭） | 待定 | 会话删除能力 | 子代理清理流程 | 删除子会话与通知记录；**展示/导出/列表归 TUI/SDK，不在本方案** |
