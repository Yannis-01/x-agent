# Agent Runtime V2 设计规格

日期：2026-12-01

## 1. 范围与目标

在 `crates/core/plugins/execution-and-scheduling/agent-runtime-v2` 新增 Agent Runtime V2 插件，按 `D:\Projects\tmp\design\agent-runtime\agent-runtime-design-v1.3.md` 的四步主线实现最小可运行骨架。

V2 负责 Agent 实例生命周期、Session 委托、Run 排队、Loop 创建与报告消费。上下文组装、模型请求和工具执行暂时没有接入服务，因此通过空 delegate 保留稳定调用边界。

旧 `agent-runtime` crate 暂时保留，继续为现有 bootstrap、server 和测试提供兼容 API。workspace 默认注册和新增的 V2 集成入口切换到 `agent-runtime-v2`，不在本次任务中删除或重写旧 crate 的所有公开 API。

## 2. 设计边界

### 2.1 V2 负责

- 接收 `runAgent` 请求。
- 维护 `SessionId -> AgentInstance` 的运行时映射。
- 在同一实例内串行消费输入，并允许不同实例并行运行。
- 通过 Session delegate 查询、创建或恢复会话。
- 为每次输入分配 `SubmissionId` 和 `RunId`。
- 创建并运行一个绑定到当前 Run 的 Loop。
- 消费 `LoopReport`，在安全释放时回收 Run slot。
- 暴露插件 descriptor、Activation 和 Factory。

### 2.2 V2 不负责

- Session 历史的加载、持久化或复制。
- Loop 内部 Turn 状态机和持久化。
- AgentScope、命令总线或独立 TaskSupervisor。
- Steering、跨进程恢复、模型供应商实现和工具执行实现。
- 对旧 `agent-runtime` 公开 API 做兼容重命名。

## 3. Contracts 变更

在 `crates/core/contracts/core-contracts/src/execution_and_scheduling/` 增加公开契约模块，并在根 `lib.rs` 中导出。

核心类型包括：

- `RunAgentRequest`，包含 `session_id`、`prompt` 和 `agent_options`。
- `Prompt` 与 `Attachment`。
- `AgentOptions`，包含 agent 身份、系统提示、扩展 JSON、工具策略和可选模型引用。
- `AgentContext`，保存实例级只读配置和运行时身份。
- `LoopInput`，绑定 Runtime、Session、AgentInstance、Submission、Run 和取消令牌。
- `LoopFactory`，根据 `LoopInput` 创建 `LoopHandle`。
- `LoopHandle`，提供 `run_id`、`status`、`run` 和 `abort`。
- `LoopReport`、`LoopOutcome`、`CleanupReport` 与运行摘要类型。
- Runtime、Loop 和 delegate 错误类型。

契约类型应使用仓库现有 ID、错误和 serde 约定。`LoopFactory` 与 `LoopHandle` 的异步方法使用现有 Rust edition 和依赖中的 async trait 方案，避免客户端依赖 Cordis。

## 4. V2 crate 结构

`agent-runtime-v2` crate 使用 `src/plugin.rs` 作为 Cordis 适配入口，并由 crate 根重新导出公共类型。

建议模块：

- `src/lib.rs`，模块声明和公共导出。
- `src/descriptor.rs`，插件 descriptor 与插件 ID。
- `src/plugin.rs`，Activation、Factory 和服务挂载。
- `src/runtime.rs`，Runtime、实例映射和 `run_agent` 主线。
- `src/instance.rs`，AgentInstance、实例状态和输入队列。
- `src/loop_runtime.rs`，最小 LoopFactory、LoopHandle 和报告生成。
- `src/delegates.rs`，Session、Context Assembly、Model Request、Tool Execution delegate 契约及空实现。
- `tests/plugin.rs`，插件生命周期和公开入口测试。
- `tests/unit/`，实例排队、报告消费和 delegate 行为测试。

模块之间只通过明确的公开/内部接口通信。Runtime 不读取 LoopContext，也不重新解释 LoopOutcome。

## 5. 执行流程

一次 `run_agent` 按以下顺序执行：

1. 校验请求并从注册表取出实例。
2. 若实例不存在，使用 `AgentFactory` 从 `AgentOptions` 构造 `AgentContext` 并登记实例。新旧实例按先移除旧映射、再发布新映射的顺序替换。
3. 调用 Session delegate 的 `query_session`。
4. 存在会话时调用 `resume_session`，不存在时调用 `create_session`。会话数据只进入 Session delegate 的内存。
5. 在实例输入队列中分配 `SubmissionId` 和 `RunId`，同一实例由唯一 worker 串行消费。
6. 创建绑定本次 Run 的 `LoopInput` 和 `LoopHandle`。
7. Loop 执行 `Context Assembly -> Model Request -> Tool Execution -> Finalize`。三个业务 delegate 先返回空结果，保证流程可完成。
8. Runtime 等待 `LoopReport`，校验 `run_id` 与实例代次，消费报告并按 `cleanup.safe_to_release` 回收 Run slot。
9. 空队列时实例回到 Idle，有后续输入时启动下一个 Run。

尚未进入执行的排队输入可通过取消令牌标记为取消，已进入执行的 Run 通过 `abort` 触发 Loop 中断。Runtime 不把 `abort` 的接受结果当作 Run 完成证据，完成证据始终是 `LoopReport`。

## 6. 空 delegate 行为

- `execute_context_assembly` 接收实例上下文、Session 引用和 Run 输入，返回空的组装结果。
- `execute_model_request` 接收组装结果，返回无文本、无 tool call 的模型结果。
- `execute_tool_execution` 接收空或未来的 tool call 列表，返回空工具结果。

delegate 的签名和错误类型放在 contracts 或 V2 的 delegate 模块中，调用方不依赖具体服务实现。空实现不伪造模型或工具结果，也不写入 Session 历史。

## 7. 状态与错误处理

AgentInstance 状态至少包含 `Idle`、`Running`、`Interrupting`、`Closing`、`Closed` 和 `Faulted`。状态变更在短临界区完成，Loop 执行不持有实例状态锁。

Runtime 将以下错误保留在边界内：请求校验失败、AgentOptions 不一致、实例已关闭、队列容量不足、Session delegate 失败、Loop 创建失败、Loop 报告代次不匹配和 Loop 执行失败。worker panic 转换为实例故障与失败 Run 报告，不能覆盖已经完成的 Run。

`LoopReport` 必须包含本次 Runtime、Session、AgentInstance、Submission 和 Run 标识，以及 outcome、usage、errors、continuation history 和 cleanup。空 delegate 路径生成 `Completed` 报告，`cleanup.complete` 与 `cleanup.safe_to_release` 均为真。

## 8. 插件与迁移

- workspace 增加 `agent-runtime-v2` 成员。
- V2 crate 的 Rust 包名为 `codeagent-plugin-agent-runtime-v2`。
- V2 descriptor 使用 `agent_runtime_v2`，避免与旧插件 ID 冲突。
- 默认 bootstrap 装配点新增 V2 入口。旧 crate 的现有依赖在本次任务中保留，直到后续迁移任务完成。
- 不复制或修改 Cordis 实现。V2 只使用 `cordis-plugin-sdk`，符合插件边界检查。
- 旧 crate 的测试只在其行为仍由旧入口承担时保留。V2 新增测试放在 V2 crate 的 `tests/` 目录。

## 9. 测试与验证

验证范围包括：

- `python -B scripts/check_plugin_boundaries.py`
- `python -B scripts/check_test_layout.py`
- V2 crate 的 `cargo test -p codeagent-plugin-agent-runtime-v2`
- 受影响的 contracts、bootstrap 和插件生命周期测试。
- `cargo check --workspace` 或等价的受影响 workspace 检查。

验收场景：

1. 正常 `runAgent` 经过实例构造、Session 创建和 Loop 报告消费。
2. 已有 Session 使用 resume delegate。
3. 同一 Session 的输入按 FIFO 串行执行。
4. 不同 Session 可以并行执行。
5. 空 delegate 不产生 tool call 或持久化副作用。
6. Loop 报告 run ID 不匹配时实例进入故障路径。
7. Abort 后不启动后续 Run，且最终以报告完成回收。
8. 新旧 AgentInstance 按代次先后替换。

## 10. 持久化内容审查

本设计阶段没有生成测试输出、快照、临时脚本、备份或缓存。旧 `agent-runtime` crate 及其测试暂时保留，因为 bootstrap 和 server 仍依赖其公开 API。它们将在后续完成调用方迁移并验证回归覆盖后再评估删除。
