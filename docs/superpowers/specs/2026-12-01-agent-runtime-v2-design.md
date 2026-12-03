# Agent Runtime V2 与 Agent Loop V5 设计规格

日期：2026-12-01

## 1. 范围与目标

本任务同时实现以下两份设计：

- `D:\Projects\tmp\design\agent-runtime\agent-runtime-design-v1.3.md`
- `D:\Projects\tmp\design\agent-loop\agent-loop-design-v5.md`

实现目标是在 `crates/core/plugins/execution-and-scheduling/agent-runtime` 建立一个完整的 Agent Runtime V2 插件，并在同一插件内实现以 `RunId` 为边界的 Agent Loop V5。Runtime 管理 Agent 实例、Session、输入队列和 Run 生命周期。Loop 管理单个 Run 内的多 Turn 执行、Phase 协议、Continuation、Abort 和 Cleanup。

`execute_context_assembly`、`execute_model_request`、`execute_tool_execution` 目前没有接入服务。它们先以空 delegate 实现，但必须使用最终设计的调用边界、取消语义和错误模型。

旧 `agent-runtime` crate 的应用、检查点、审批和恢复逻辑集中在 V2 crate 的 `src/v1/`，对应的 Cordis 适配器位于 `src/v1/plugin/`。HTTP 通过 V2 排队，持久 Turn 使用 V1 执行内核处理 SQLite 事务和审批续跑。宿主通过显式的 `v1::` 路径引用这些过渡模块。公开的 `run_agent` 使用 Loop V5，可注入模型并在进程内维护会话历史。默认启动继续提供三个空 delegate。

## 2. 总体架构

Runtime 和 Loop 属于同一插件的两个内部模块，依赖方向单向指向 Loop 公共边界。

```text
runAgent
  -> AgentRegistry: SessionId -> AgentInstance
  -> Session delegate: query / resume / create
  -> AgentInstance: FIFO AcceptedInput
  -> RunWorker: 分配 SubmissionId / RunId
  -> LoopFactory::create(LoopInput)
  -> LoopHandle::run()
  -> LoopReport
  -> RunReport / follow-up 决策
```

每个 AgentInstance 只有一个 RunWorker，因此同一实例的输入严格 FIFO 串行执行。不同实例可以并行执行。一个 Loop 只绑定一个 RunId，但一个 Loop 可以执行多个 Turn。

Runtime 不创建或读取 LoopContext，不重新解释 LoopOutcome，也不持有 Session 历史。Loop 不知道 Runtime 的 Follow-up FIFO、实例映射或 Session 编排。

## 3. Contracts 变更

在 `../CodeAgentContracts/crates/agent-runtime-contracts/src/execution-and-scheduling/` 增加数据与错误模块，并在 `core-contracts/src/lib.rs` 导出；由插件实现的外部接口契约放在 `../CodeAgentContracts/crates/agent-runtime-contracts/src/services/execution_and_scheduling/`，由 `core-services/src/lib.rs` 导出为 `core_services::execution_and_scheduling`。契约覆盖 Runtime 数据、Loop 数据、三类 delegate 及其接口。

### 3.1 Runtime 类型

- `RunAgentRequest`，包含 `session_id`、`prompt`、`agent_options`。
- `Prompt`、`Attachment`。
- `AgentOptions`、`ToolPolicy`、`ModelRef`、`AgentExtras`。
- `AgentContext`，保存实例代次、Agent 身份、系统提示、工具策略和模型配置。
- `AgentInstanceId`、`SubmissionId`、`RunId`、`RuntimeId` 的使用约定。
- `AcceptedInput`、`RunInput`、`RunReport`、`RunExit`。
- `RunAgentReceipt`、`RunDisposition`、`SubmissionReport`、`SubmissionOutcome`、`NotProcessedReason`。
- `AgentSnapshot`、`AgentStatus`、`AbortReceipt`、`AbortDisposition`、`RuntimeLifecycle`、`ShutdownMode`。
- `AgentError` 及 Session、Loop、队列、代次和 worker 错误。

### 3.2 Loop 类型

- `LoopInput`，绑定 Runtime、Session、AgentInstance、Submission、Run、AgentContext 和取消令牌。
- `LoopFactory::create(LoopInput) -> LoopHandle`。
- `LoopHandle::run() -> LoopReport`、`abort()`、`status()`、`run_id()`。
- `LoopStatus`、`LoopSnapshot`、`AbortResult`。
- `LoopContext`，包含 Run 标识、Turn 计数、限制、usage、历史摘要、停止原因、错误、Continuation 记录和已注册 Cleanup 监听器。
- `Turn`、`TurnId`、`TurnState`、`Phase`、`PhaseResult`、`FinalizeResult`。
- `LoopError`、`PhaseError`、`TurnError`、`CleanupReport`、`LoopReport`、`LoopOutcome`。
- `TurnSummary`、`UsageSummary`、`ContinuationRecord`。

### 3.3 Delegate 类型

定义可替换的异步 delegate 边界：

- Session delegate：`query_session`、`resume_session`、`create_session`。
- `execute_context_assembly`。
- `execute_model_request`。
- `execute_tool_execution`。
- Finalize 使用 Loop 内部的独立结算协议。

delegate 不依赖旧 `agent-runtime` crate，不暴露 LoopContext 的可变所有权，也不把 Session 历史复制到 Runtime。

## 4. V2 crate 结构

`agent-runtime` 使用 `src/plugin.rs` 作为 Cordis 适配入口，crate 根重新导出公共类型。

```text
src/
  lib.rs
  descriptor.rs
  plugin.rs
  runtime.rs
  runtime/
    registry.rs
    instance.rs
    worker.rs
    lifecycle.rs
  loop_runtime.rs
  loop_runtime/
    context.rs
    engine.rs
    phases.rs
    continuation.rs
    cleanup.rs
    report.rs
  delegates.rs
  delegates/
    session.rs
    context_assembly.rs
    model_request.rs
    tool_execution.rs

tests/
  plugin.rs
  runtime.rs
  loop.rs
  delegates.rs
  unit/
    runtime/
    loop_runtime/
```

测试只放在 crate 的 `tests/` 下，遵循仓库的集成测试和 `tests/unit/` 约定。

## 5. Runtime V2 行为

### 5.1 `runAgent` 四步主线

1. 校验请求，通过 `SessionId` 查询实例。
2. 没有实例时由 `AgentFactory` 构造 `AgentContext` 和 AgentInstance。已有实例必须验证 `AgentOptions` 一致。新旧代次替换遵循先移除旧映射、再发布新映射。
3. 调用 Session delegate。存在会话调用 `resume_session`，不存在调用 `create_session`。Session 数据只由 Session delegate 管理。
4. 将输入提交给实例唯一 RunWorker。worker 分配 SubmissionId、RunId，创建 LoopInput，调用 LoopFactory 和 LoopHandle，等待 LoopReport，再生成 RunReport 和 SubmissionReport。

Runtime 只在收到完整 LoopReport 后认定 Run 结束。`abort()` 的接受结果不等同于 Run 完成。

### 5.2 实例状态和调度

AgentInstance 至少支持 `Idle`、`Running`、`Interrupting`、`Closing`、`Closed`、`Faulted`。状态迁移在短临界区完成，Loop 执行不持有实例状态锁。

Follow-up 输入进入同一实例 FIFO。Loop 内的 Continuation 是 Turn 级行为，由 Loop 自己决定是否开启下一 Turn。Runtime Follow-up 是 Run 级行为，由 Runtime 根据 RunReport 和输入队列决定是否创建新的 Run。

实例关闭时停止接收新输入，取消未启动输入，等待当前 Loop 报告和 worker join 后移除映射。Session 不因实例关闭而删除。

## 6. Agent Loop V5 行为

### 6.1 Loop 状态

Loop 状态至少包含 `Idle`、`Running`、`Interrupting`、`Completed`、`Stopped`、`Failed`。一个 LoopHandle 只允许一次 `run()`。重复运行属于句柄使用错误。

Loop 创建只绑定 RunId 和输入，不初始化执行中的 LoopContext。`run()` 才创建 LoopContext、执行 Loop Start，并在 Loop End 后生成唯一 LoopReport。

### 6.2 Turn 生命周期

每个 Turn 依次执行：

```text
Turn Start Waterfall
Turn Start Event
Context Assembly
Model Request
Tool Execution
Finalize
Turn End Waterfall
Turn End Event
Continuation Waterfall
```

Model Response Parsing 属于 Model Request 内部步骤。Finalize 始终执行一次。Model Request 失败、上下文超限或 Tool Execution 失败仍需进入 Finalize。Finalize 失败会禁止继续下一 Turn，并保留错误。

Turn End 完成后，Loop Engine 根据 ContinuationResult、停止原因、Abort、限制和错误决定是否开始下一 Turn。Continuation Waterfall 返回 `is_continue`、reason、source 和错误，结果写入 `LoopContext.continuation_history`。

### 6.3 通用 Phase 协议

Context Assembly、Model Request 和 Tool Execution 使用统一协议：

1. 检查 Loop 停止和取消状态。
2. 执行 Before Waterfall，按注册顺序逐项处理。某模块请求停止时，后续模块跳过。
3. 执行 Before Event。
4. 再次执行控制检查。
5. 调用 Phase Handler。
6. 执行 After Waterfall，按设计的反向/顺序规则汇总结果。
7. 执行 After Event。
8. 执行 Stop Check，登记停止原因或继续执行。

Waterfall 模块只能通过定义的 Phase 输入输出和控制结果影响 Loop，不能直接修改 LoopContext 的非授权字段。Phase handler 的外部服务调用必须可取消并将错误归入对应 Phase。

### 6.4 三个空 delegate

- `execute_context_assembly` 返回空消息/上下文和零 usage。
- `execute_model_request` 返回空模型响应、无 tool call 和完成状态。
- `execute_tool_execution` 对空列表返回空结果，对未来的 tool call 保持原序并返回空执行结果。

空 delegate 仍检查取消令牌，并返回明确的空结果。它们不写 Session 历史、不伪造模型内容、不改变 Loop 状态。

### 6.5 Continuation 与限制

Loop 支持 `max_turns`、`max_tokens`、`max_tool_calls`、`max_duration`、`max_continuations`。限制在 Turn 开始、Phase 开始、模型提交前、Finalize 后和 Continuation Waterfall 后检查。

达到限制时记录 StopReason，禁止提交下一次模型请求。Context 超限等业务原因必须通过 Continuation Waterfall 返回，不由 Runtime 重新判断。

### 6.6 Abort 与 Cleanup

Abort 触发 `Running -> Interrupting`，向当前 Run 发布取消令牌，并调用已创建 LoopHandle 的 `abort()`。当前 Turn 完成必要的 Finalize 和 Turn End 后不再开始新 Turn。

进入 Run 收尾后，已注册 Cleanup 监听器并行运行。单个监听器失败不能阻止其他监听器。所有监听器返回后汇总 `CleanupReport`，再执行 Loop End 并生成 `Interrupted` LoopOutcome。只有 `cleanup.complete` 且 `cleanup.safe_to_release` 为真时 Runtime 才回收 Run slot。

Abort 与 Continuation 竞争时 Abort 优先，不启动后续 Turn。已提交的模型请求和工具请求必须记录提交事实，即使底层操作返回错误。

## 7. LoopReport

`LoopReport` 至少包含：

- RuntimeId、SessionId、AgentInstanceId、SubmissionId、RunId。
- `LoopOutcome`，包括 Completed、Stopped、Interrupted、Failed。
- 按 TurnId 排序的 `TurnSummary`。
- `UsageSummary`。
- Phase、Turn、Cleanup 错误。
- `continuation_history`。
- `CleanupReport`。

Runtime 只消费报告中的 Run 标识、Outcome、Cleanup 和汇总信息，不重新读取已释放的 LoopContext。迟到报告必须按 AgentInstanceId 和 RunId 校验，过期报告丢弃并记录诊断信息。

## 8. 插件与迁移

- workspace 增加 `crates/core/plugins/execution-and-scheduling/agent-runtime`。
- 包名为 `codeagent-plugin-agent-runtime`。
- descriptor 使用 `agent_runtime`，占用原运行时在内置插件列表的位置。
- V2 的插件入口实现 Activation、Factory 和生命周期挂载。
- 现有调用方改用 V2 crate，迁入的回归套件覆盖持久内核。公开对话和 HTTP 测试验证各自的模型入口。
- 不复制或修改 Cordis 实现。V2 只使用 `cordis-plugin-sdk`。

HTTP 的持久执行和进程内对话分别按会话维护代次，共享 Runtime 的实例容量和关闭流程。持久 Turn 中断后可以通过应用控制接口恢复或取消。

## 9. 测试与验证

必须覆盖以下场景：

1. Runtime 创建实例、查询并创建 Session、启动 Loop、消费报告。
2. 已有 Session 走 resume 路径。
3. 同一实例输入 FIFO 串行，不同实例可并行。
4. AgentOptions 不一致拒绝复用实例。
5. Loop 四阶段按顺序执行，Model Request 失败仍执行 Finalize。
6. Waterfall 的短路、跳过和错误汇总。
7. 多 Turn Continuation，Continuation 次数耗尽后停止。
8. max_turns、max_tokens、max_tool_calls、max_duration 生效。
9. Tool call 原顺序聚合和空 Tool Execution 结果。
10. Abort 与 Continuation 竞争时不启动下一 Turn。
11. Abort 并行 Cleanup，监听器失败不阻止其他清理。
12. LoopReport run ID 不匹配时拒绝回收并记录故障。
13. worker panic、Loop 失败和 cleanup 不安全时保持实例故障状态。
14. 插件 Activation、descriptor 和 shutdown 生命周期。

验证命令包括：

- `python -B scripts/check_plugin_boundaries.py`
- `python -B scripts/check_test_layout.py`
- `cargo test -p codeagent-plugin-agent-runtime`
- 受影响的 `core-contracts`、bootstrap 和插件生命周期测试。
- `cargo check --workspace` 或等价的受影响 workspace 检查。

## 10. 持久化内容审查

移除了被替换的 `agent-runtime` crate 和已过期的实施计划。迁入的回归套件随 V2 保留，用于核对应用、审批和恢复行为。
