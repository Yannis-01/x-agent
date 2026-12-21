# AgentRuntime 设计：Rust 模块划分与核心不变量

> 本文是 [AgentRuntime 详细设计 V1.3](../agent-runtime-design.md) 的一部分，包含原设计文档的第 11、12 章。各章内容原样保留，章节编号沿用拆分前的设计文档。

## 11. Rust 模块划分

```text
crates/core/plugins/execution-and-scheduling/agent-runtime/src/
├── lib.rs                # 公开导出：AgentRuntimeController / AgentRuntimeService / AgentRuntimePlugin / AgentHandle / DefaultLoopFactory / LlmRuntimePlugin / InMemorySessionDelegate
├── descriptor.rs         # 插件描述符
├── plugin.rs             # Cordis 适配入口：AgentRuntimePlugin / LlmRuntimePlugin，只实例化并 ctx.provide
└── v2/
    ├── mod.rs            # 声明 delegates / loop_runtime / runtime 三个模块
    ├── conversation_history.rs # V2 已完成问答的会话历史
    ├── loop_runtime/
    │   ├── mod.rs        # 模块入口与公开导出
    │   ├── engine.rs     # LoopEngine 配置、扩展注册与 LoopFactory 实现
    │   ├── handle.rs     # DefaultLoopHandle：单 Run 执行、状态观测、取消和报告封口
    │   ├── policy.rs     # 运行策略，例如后台执行能力
    │   ├── context/      # LoopContext、停止状态与 Turn 工作区
    │   ├── runner/       # 轮次循环、单轮生命周期和轮次结束判定
    │   ├── phases/       # 阶段执行骨架及上下文、模型、工具阶段
    │   ├── model/        # 模型结果类型与回复事件
    │   ├── tools/        # 工具批次与 Tool Runtime 适配
    │   ├── session/      # 输入、续推、回复和工具结果的会话写入
    │   ├── recovery/     # 审批恢复与接管
    │   ├── extension/    # 生命周期、阶段、Prompt Waterfall 和 LoopExtension 扩展点
    │   └── support/      # 日志等共享支持代码
    ├── runtime.rs        # AgentRuntimeController{ctx, service}：实现契约、代次装配与转发
    └── runtime/
        ├── service.rs    # AgentRuntimeService：内部调度函数（run_agent / accept_input）与实例注册表、请求规范化
        ├── registry.rs   # AgentRegistry / AgentRegistryHandle / CreationSlot / CreationTokens / CreationFuture / InstanceAcquisition / acquire_instance
        ├── instance.rs   # AgentInstance / InstanceState / ActiveRun / AcceptedInput / RunStage / InstanceLifecycle / 快照发布会
        ├── worker.rs     # 常驻 run_worker / execute_run / settle_run
        ├── handle.rs     # AgentHandle：status / wait / wait_run / abort / abort_run / dispose
        └── session.rs    # prepare_session 编排 + InMemorySessionDelegate
```

`LoopFactory` 由 **Loop 模块自己实现**（V2 为 `v2/loop_runtime/mod.rs` 的 `LoopEngine`，crate 根导出 `DefaultLoopFactory`）；Runtime 侧只持有注入的泛型 `Arc<F>`（`F: LoopFactory`），不构造 `LoopEngine` / `LoopContext` 等内部对象。V2 的装配顺序是：`AgentRuntimeController::new(ctx)` 用 `ctx` 绑定默认 Loop 工厂并构造唯一的 `AgentRuntimeService`（持有 `ctx`、`RuntimeConfig`、`Arc<F>`、`SessionDelegate`、对话历史与实例注册表）→ `AgentRuntimeController::with_service` 在 `ctx` 上登记代次清理 → 创建者构造 `AgentInstance` 时把 `ctx` 与 `Arc<F>` 交给常驻 worker（实例本身不保存工厂字段）。

`v2/loop_runtime/` 的其余内部模块（Turn、Phase、Finalize、Continuation、Lifecycle）按 Loop V5 的模块结构组织，Runtime 不引用：`runtime` 只依赖 `LoopFactory::create`、`LoopHandle::{run, abort, status}` 与 `LoopReport`。

`lib.rs` 只做公开导出；Cordis 装配点在 `plugin.rs`，`apply(&self, ctx)` 只实例化 `AgentRuntimeController` 并通过 `ctx.provide` 发布服务，模型与执行依赖由 Controller/Service 解析或注入；代次退役由 `AgentRuntimeController::new` 登记的清理调用 `AgentRuntimeService::shutdown(AbortActive)`，等待实例全部 `Closed` 后服务与端口才释放。`runtime` 依赖 `loop_runtime` 的公开入口；反向依赖禁止。

## 12. 核心不变量

1. 同一 Runtime、同一 `SessionId` 同时最多一个 `Live` 实例；创建占位也必须排他。
2. `AgentContext` 在实例创建时构造一次，跨 Run 使用同一 `Arc`；运行级参数不得写回 Context。
3. 会话数据只存在于会话插件；Runtime 不加载、不缓存、不复制会话历史。
4. `runAgent` 的四步语义固定：实例归属（占位/复用）→ 会话准备 → 发布映射 → 受理执行；任何一步失败都在该步收敛，不跨越进入下一步。V2 创建者路径在会话准备成功后才构造实例（见 §16.3）。
5. 同一实例同一时刻最多一个活动 Run；只有 `run()` 返回且 `safe_exit == true`，才能启动下一 Run。
6. 每一条已受理的 `SubmissionId` 都有确定且唯一的终态，或明确处于"尚未安全终结"的可见状态；结算按 `SubmissionId` 幂等。
7. Runtime 不写 `LoopStatus`；`AgentStatus` 只派生，不存在直接写入入口。
8. Abort 可以发生在 Run 预留之后、`run()` 返回之前的任何时刻；Abort 受理不改写已有 `LoopReport`。
9. Abort 只作用于当前 Run；排队输入不因 Abort 被取消，在 `run()` 返回后继续以新的 Run 执行。
10. Dispose 必须完成"停止接收 → 取消 → join → 移出映射"；执行侧即使仍持有 `AgentContext` 的 `Arc`，也不代表实例仍可运行。
11. 不持注册表锁、也不持跨越 `await` 的状态锁，去调用会话插件或 Loop。
12. `LoopStatus::Idle`、调用方断开、超时都不能作为"Run 已安全退出"的证明。
13. 若 `active_run` 为 `Pending`，它对应的输入必定是排队队列的队首；两者在同一状态锁内推进。
14. 一个 `RunId` 只对应一个 `LoopHandle`、一次 `run()`；句柄不跨 Run 复用，`create` 不执行任何业务。
15. `RunReport` 只能由 `LoopReport` 折算产生；Runtime 不合成 `LoopOutcome`，也不解析错误文本。
16. 迟到结果与控制一律按 `(runtime_id, session_id, agent_instance_id, submission_id, run_id)` 校验，不匹配即丢弃。
