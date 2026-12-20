# AgentRuntime 设计：验收矩阵与实施顺序

> 本文是 [AgentRuntime 详细设计 V1.3](../agent-runtime-design.md) 的一部分，包含原设计文档的第 13、14 章。各章内容原样保留，章节编号沿用拆分前的设计文档。

## 13. 验收与测试矩阵

| ID | 场景 | 预期 |
|---|---|---|
| T01 | 并发 `runAgent` 同一 Session | 只构建并发布一个实例；会话只准备一次；其余请求共享结果 |
| T02 | 不同 Session 并发运行 | 实例、上下文、队列、Run 完全隔离 |
| T03 | 创建在发布前被中断（V1.3 的工厂构造失败在 V2 中不存在） | 不插入残留占位；等待者收到同一错误（`CreationInterrupted`）；可重试 |
| T04 | 查询返回 `None` 后创建会话失败 | 未发布实例被回收；映射无 `Live` 条目；不调用 Loop |
| T05 | 查询返回 `Some(SessionData { in_memory: false })` 后恢复失败 | 本次请求失败；实例与映射保持原状；可重试 |
| T06 | 查询返回 `Some(SessionData { in_memory: true })` | 不调用 create/resume；实例复用；正常回执 |
| T07 | 同一实例跨三次 Run | `AgentContext` 引用一致；`RunId` 各不相同 |
| T08 | 空闲 `runAgent` | 回执 `Started(runId)`，Run 立即开始 |
| T09 | 忙碌 `runAgent` | 回执 `Queued(position)`；不启动第二个活动 Run |
| T10 | Followup 切换 | 前 Run 结算后才启动；不发布虚假 Idle；无输入丢失 |
| T11 | 队列满 | 拒绝新输入 `QueueFull`；已有输入不丢 |
| T12 | 预留后、进入 Loop 前 Abort | 不调用 Loop；按 `CancelledBeforeStart` 结算 |
| T13 | 运行中 Abort | 令牌与 `LoopHandle::abort()` 都生效；`LoopReport` 保留真实结果，`RunReport` 不改写 |
| T14 | 旧 RunId Abort | 返回 `StaleRun`；不影响当前 Run |
| T15 | 旧实例 Handle Abort | 返回 `StaleInstance`；不影响同 Session 新实例 |
| T16 | Abort 与 Run 完成竞争 | 已结算的 `RunReport` 不被改写；当前 Run 结束后队列继续以新 Run 执行 |
| T17 | Dispose 与 `runAgent` 并发 | 新输入被拒绝；已在途输入有终态；不出现新旧实例重叠 |
| T18 | Dispose 后 Loop/Handler 仍持有 Context `Arc` | 只读身份可读；控制端口返回 `Disposed`；不能复活实例 |
| T19 | Dispose 不卸载会话 | 会话插件内存对象仍在；再次 `runAgent` 复用会话、新建实例 |
| T20 | 关闭超时 | 保持 `Closing`，返回 `CleanupTimeout`；不发布 `Closed` |
| T21 | `ShutdownMode::Graceful` | 排空已受理输入后关闭；新请求 `RuntimeClosed` |
| T22 | `ShutdownMode::AbortActive` | 活动 Run 与队列被取消并结算；随后关闭 |
| T23 | `run()` panic | 子任务 `JoinError` 被观测；该输入 `NotProcessed(Faulted)`；实例置 `fault`，`dispose` 后才 `Closing → Closed`；等待者不悬挂；已结算结果不被覆盖 |
| T24 | `LoopReport.cleanup` 有失败 | `safe_exit == false`；不启动下一 Run；实例置 `fault`，`Faulted` 并拒绝新输入 |
| T25 | 重复提交同一 `prompt` | 无幂等去重：两条独立输入、两个 `SubmissionId`，按 FIFO 各执行一次 |
| T26 | 同 Session 身份字段（`agent_id`/`parent_agent_id`）不同 | `AgentOptionsConflict`；发生在会话查询之前。运行期旋钮（`model` 等）改由准入 waterfall 刷新，不再报错 |
| T27 | 调用方放弃等待 | 已受理输入继续执行；结果可后查；Runtime 不因此取消 Run，也不产生"超时"终态 |
| T28 | 状态派生优先级 | `Disposing/Disposed` 覆盖运行态；`Faulted` 覆盖 `Interrupting` |
| T29 | 完成记录过期 | `ReportExpired`，不返回成功 |
| T30 | 查询返回 `None` 后并发创建 | 仅一个 `createSession` 成功；其余收到 `AlreadyExists` 并回退一次 `resumeSession`，不重复创建 |
| T31 | 复用已有实例但会话不存在 | 返回 `SessionNotFound`；不静默新建、不改写实例 |
| T32 | `toolPolicy` 边界 | `allow = Some([])` 禁用全部工具；`deny` 优先于 `allow`；Runtime 不执行判定，交由工具/权限模块 |
| T33 | Abort 后仍有排队输入 | 当前 Run 取消；队首输入以新 RunId、新 `create` 出的句柄与新 LoopContext 启动，不丢输入、不继承取消状态 |
| T34 | `create` 返回 `LoopCreateError` | 该输入 `NotProcessed(StartFailed)`，`run_id` 保留；实例保持 `Active`；后续输入照常执行 |
| T35 | `LoopReport` 折算 | `outcome` 原样透出；`turn_count` = `turns.len()`；`usage` / `errors` 直取；`safe_exit` 由 `cleanup` 决定 |
| T36 | `run()` panic | 子任务 `JoinError` 被观测；worker 存活；该输入 `NotProcessed(Faulted)`；`wait_run` 返回 `WorkerFaulted` |
| T37 | `LoopReport.run_id` 不匹配 | 报告被丢弃；实例置 `fault`；不覆盖已结算的终态 |
| T38 | `create` 后未 `run()` 即放弃 | 句柄直接丢弃；不调用 `abort()`；该输入 `CancelledBeforeStart` |

### 13.0 完整产品链路 E2E

完整产品入口的 E2E 测试放在 `apps/server/tests/`，使用 `support/e2e.rs` 启动真实 `LocalService`（生产 settings 模型路径）：

| 测试 | 覆盖链路 | 主要断言 |
|---|---|---|
| `apps/server/tests/agent_runtime_e2e.rs::runtime_v2_tool_loop_reaches_http_sse_and_session_history` | HTTP 创建会话 → `prompt_async` → 真实 Agent Runtime V2 Loop → 本地回环模型 → 真实 `Read` 工具 → 第二轮模型请求 → 历史与 SSE | 模型收到两次带 `Read` 声明的主请求；第二次请求包含真实工具结果；`session.status` 出现 busy→idle；会话历史包含完成态工具调用与最终助手文本 |
| `apps/server/tests/agent_runtime_e2e.rs::runtime_v2_abort_stops_active_run_and_continues_queued_input` | HTTP `prompt_async` 启动活动 Run 并由测试 gate 挂起模型 → 提交排队输入 → `POST /api/v2/session/{id}/abort` → 放行模型 → 排队输入启动后继 Run → 历史 | Abort 返回 `true`；模型只收到两次主请求（活动 Run 与排队 Run）；被中止 Run 的输出不进入历史；排队输入及其最终回复各出现一次 |
| `apps/server/tests/agent_runtime_e2e.rs::runtime_v2_queued_prompts_execute_once_in_receipt_order` | 活动 Run 的模型请求被 gate 挂起 → 连续提交两条 `input_type = command, queued = true` 的排队输入 → 放行首个模型响应 → 两条输入按回执顺序各自启动独立 Run → 历史 | 两条提交回执均为 `queued`；模型恰好收到 3 次主请求；最新用户消息顺序为 `first-batch → queued-one → queued-two`；三条助手回复各出现一次，不丢失、不重复 |
| `apps/server/tests/goal_end_to_end.rs::goal_set_runs_real_model_evaluation_and_publishes_updates` | HTTP `POST /goal` → 真实 Runtime → 真实 `update_goal` 工具 → 真实 `ModelGoalEvaluator` 模型调用 → Goal 状态与 SSE | Goal 最终为 `complete`、`turnsEvaluated = 1`、`latestEvaluation.result = satisfied`；模型收到 2 次主运行请求与 1 次无工具评估请求；SSE 发布 `session.goal.updated` |

上述测试都只访问 `127.0.0.1` 的 fake Chat Completions server，不请求外部真实模型；测试通过 `CODEAGENT3_CONFIG_DIR` 与 `CODEAGENT_ALLOW_INSECURE_MODEL_HTTP=1` 显式配置。Agent Runtime 并发用例通过异步 fake model 和测试 gate 控制模型响应时机，不依赖固定等待。

### 13.1 接口覆盖核对

| 边界 | Rust 责任锚点 | 验收场景 |
|---|---|---|
| 统一运行入口、参数校验与配置一致性 | `v2::runtime::AgentRuntimeController`（实现契约）、`v2::runtime::service::normalize_request` | T08、T25、T26、T32 |
| 实例创建/复用与映射维护 | `v2::runtime::registry::acquire_instance(&AgentRegistryHandle, ...)`、`creation_future`（准备会话 → 构造 → 受理 → 发布）、`AgentHandle::dispose` 的 compare-and-remove | T01、T03、T04、T17、T19、T30 |
| 会话查询、创建、恢复的语义与失败 | `v2::runtime::session::prepare_session`（经 `SessionDelegate::query_session` / `resume_session` / `create_session`） | T04、T05、T06、T30、T31 |
| 上下文跨 Run 稳定与 Loop 调用 | `core_contracts::AgentContext`、`v2::runtime::worker::execute_run`（组装 `LoopInput`）、`LoopFactory::create` / `LoopHandle::run` | T07、T10、T34、T35 |
| 串行 Run、取消与关闭 | `v2::runtime::worker::run_worker`、`AgentInstance::accept_input`、`AgentHandle::wait` / `abort` / `status`、`LoopHandle::abort` / `status` | T08–T16、T20–T23、T27、T33 |
| 安全退出与故障隔离 | `v2::runtime::worker::settle_run`（身份校验 + `safe_exit` 折算）、`AgentError::StaleReport` / `WorkerFaulted` | T23、T24、T36、T37 |

## 14. 实施顺序与 V1.2 差异

### 14.1 实施顺序

1. `AgentContext`、`AgentOptions` 规范化、`AgentInstance` 骨架与 `AgentRegistry` 占位/发布/按代际摘除；用并发 `runAgent` 验证只创建一个实例。
2. 接入会话端口的 `querySession` / `resumeSession` / `createSession` 与失败回滚；验证"查询先行、存在恢复、缺失创建"以及一次竞态回退。
3. `PendingInputs` + `RunWorker` + `LoopFactory::create` / `LoopHandle::run` 接缝；实现 `Started/Queued` 回执、`LoopReport` 折算、Run 结算与 `wait`。
4. Abort、Dispose、Shutdown、worker 故障监督与状态派生；补齐状态快照与完成记录。
5. 容量、超时与压力测试；校准 `QueueFull`、`CreationTimeout`、`CleanupTimeout`、`ReportExpired` 的边界。

### 14.2 V1.2 → V1.3 变更摘要

| 项目 | V1.2 | V1.3 |
|---|---|---|
| 运行入口 | `runAgent` 已替代 `submit`；仍保留 `SubmissionId` / `SubmissionReport` 输入标识 | `runAgent` 为唯一入口；回执统一为 `RunAgentReceipt`，输入标识只保留 `SubmissionId` |
| 执行逻辑 | 实例 → 会话 → 发布 → Coordinator 受理 → 监督启动 | 实例 → 会话 → 映射 → `runLoop(agentContext)` 四步 |
| 入参 | `sessionId`、`prompt`、`agentOptions`（8 字段） | 去掉 `canUseTools`、`loopLimits`；增补 `model`、`toolPolicy`；工作区、运行预算、队列容量都不作为 Agent 参数 |
| 上下文 | 含 `scope`、`loop_limits`、`can_use_tools`、`services` | 去掉 `scope`、`loop_limits`、`can_use_tools`、`services`；补 `model`、`tool_policy`；只保留纯数据 |
| 实例驱动 | AgentCoordinator 命令总线 + TaskSupervisor | 单 RunWorker 任务 + `Mutex<InstanceState>` 短临界区 |
| 监督 | 独立组件负责启动许可、join、退出证明 | 两级 `JoinHandle` + `LoopReport` 折算 + `(instanceId, runId)` 校验，约束保留、组件取消 |
| 作用域 | AgentScope 承担注册与释放 | 去掉；实例生命周期即边界，扩展点归 Loop |
| 状态 | `Idle/Running/Interrupting/RequireAction/Disposing/Disposed` | 增加 `Faulted`；`RequireAction` 交由交互/权限模块投影，Runtime 不聚合 |
| 会话 | 已由会话插件持有 | 强化为显式约束：加载只发生在会话插件，Runtime 无任何会话数据副本 |
| 会话准备 | 单一 `createOrResumeSession` 端口 | 拆成 `querySession` / `resumeSession` / `createSession`：先查询存在性，再二选一 |
| 幂等与追踪 | `clientRequestId` 请求去重、请求级标识 | 本版移除；重复调用按新输入处理，去重与追踪由调用方或适配层负责 |
| Action 聚合 | 可选 ActionProjection | 移除；Runtime 只透传，不聚合 |
| Steer / Redirect | 未定义 | 明确不在 Runtime；需要立即转向用 `abort` + `runAgent` |

### 14.3 待评审项

- `max_pending_inputs` 与 `outcome_capacity` 的默认值，以及实例上限与工作区配额是否需要在 Runtime 之外再分一层。
- 实例空闲后是否引入 TTL 自动回收（当前明确不做，实例常驻直到 `dispose` 或 Runtime 关闭）。
- `AgentOptions` 规范化规则中，`system_prompt` 与 `extras` 的空白/空对象归一化是否足够，避免"语义相同但比较不等"导致误报冲突。
- `safe_exit` 判据要求 `LoopReport.cleanup` 能看出"全部监听器成功"。若 Loop 侧只汇总失败而不暴露失败项，Runtime 需要在联调前与 Loop 对齐该字段的可判定形态（否则只能把"有失败"与"未完成"合并处理）。
- `create` 后未 `run()` 即放弃的句柄：Runtime 直接丢弃。若 Loop 侧的 `create` 可能持有需显式释放的资源，需要 Loop 提供取消或 `Drop` 语义，避免准备阶段漏资源。
- 创建会话所需的初始属性（工作区、标题、初始 metadata）由会话管理侧的创建配置决定；若后续确认需要 Runtime 透传，再扩展 `create_session` 参数，当前不预留空结构。
- `ToolPolicy` 的 allow / deny 与权限模块既有规则如何合并（交集、并集还是权限优先）需要与工具/权限模块对齐；Runtime 只规范化并透传，不定义合并规则。

### 14.4 与 Loop V5 的接缝对齐（本版修订）

V1.3 初稿的 Loop 接入契约按 V1.2 的门面写法（`LoopEngine::run_loop` 返回 `RunReport`）。Loop V5 把入口拆成 `create` + `run` 并以 `LoopReport` 交付结果，本版据此修订：

| 项目 | 修订前 | 本版（对齐 Loop V5） |
|---|---|---|
| Loop 入口 | `LoopEngine::run_loop(ctx, RunInput) -> Result<RunReport, LoopError>` | `LoopFactory::create(LoopInput)` + `LoopHandle::run() -> LoopReport` |
| 实例依赖 | `AgentInstance.loop_engine: Arc<LoopEngine>` | `AgentRuntimeService.loop_factory: Arc<F>`（`F: LoopFactory`，由常驻 worker 使用）+ `ActiveRun.loop_handle` |
| 控制面 | 同步 `LoopControl::{status, abort(run_id), request_stop}` | `LoopHandle::{status, abort}`（均为同步）+ `LoopInput.cancel` |
| 结果来源 | `RunReport` 由 Loop 直接返回 | `RunReport` 由 `LoopReport` 折算；`safe_exit` 由 `cleanup` 派生 |
| 错误类型 | `LoopErrorInfo` | `LoopError`（Loop 侧结构化错误原样透出） |
| 用量类型 | `Usage` | `UsageSummary`（`LoopReport.usage` 直取） |
| 启动失败 | 与运行失败合并为"失败终态" | `create` 失败 → `NotProcessed(StartFailed)`；实例不受影响 |
| panic | worker 内直接 `await`，panic 会带走 worker | 每 Run 独立子任务 + `JoinHandle`，panic → `NotProcessed(Faulted)` + 实例 `fault` |
| 新增类型 | — | `RunExit`、`UnsafeExit`、`NotProcessedReason::StartFailed`、`AgentError::{LoopCreateFailed, CreationInterrupted, StaleReport}`（V2 不单独定义 `RunBinding`，直接用 `ActiveRun.loop_handle`） |

对齐后的判定口径只有一句话：**Runtime 只认 `run()` 返回的 `LoopReport`，只折算、不改写；`safe_exit` 是启动下一 Run 的唯一证明。**
