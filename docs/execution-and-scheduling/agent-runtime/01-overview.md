# AgentRuntime 设计：定位与设计决策

> 本文是 [AgentRuntime 详细设计 V1.3](../agent-runtime-design.md) 的一部分，包含原设计文档的第 1 章。各章内容原样保留，章节编号沿用拆分前的设计文档。

## 1. 定位与设计决策

AgentRuntime 是插件中的 Agent 管理模块，Loop 是同一插件中的执行模块。Runtime 对外只有一个运行入口 `runAgent`：按 `sessionId` 取得或创建 AgentInstance，通过会话插件查询会话是否存在，存在则调用 `resumeSession` 恢复、不存在则调用 `createSession` 创建（数据只进入会话插件内存），把实例登记到 `map<sessionId, agentInstance>`，然后由实例的 RunWorker 以该实例的 `agentContext` 调用 Loop 的 `runLoop`。Runtime 只持有运行中的实例、实例上下文和调度事实；会话历史始终只由会话插件持有。

| 决策 | V1.3 基线 |
|---|---|
| 运行入口 | 只有 `runAgent`；`submit` 命名废弃，不再保留第二个运行入口 |
| 实例模型 | 一个 `SessionId` 在同一 Runtime 内最多对应一个活跃 AgentInstance；实例可跨 Run 复用 |
| 执行逻辑 | 四步固定主线：① 构建或复用实例 ② 查询会话并创建或恢复 ③ 维护映射 ④ `runLoop(agentContext)` |
| 会话数据 | 只加载到会话插件内存；Runtime 不加载、不缓存、不复制会话历史 |
| 会话准备 | 先 `querySession` 定存在性：存在走 `resumeSession`，不存在走 `createSession`；两个动作不合并 |
| 上下文 | `AgentContext` 在实例创建时构造一次，`Arc` 共享、跨 Run 稳定，显式传入 Loop |
| 输入粒度 | 一次 `runAgent` 对应一条输入（SubmissionId）与一次 Run（RunId）；同实例的后续输入按受理顺序串行 |
| 输入调度 | 两条队列：排队（followup）与插队（steer）。`RunAgentRequest.steer`（`None` 按插队）决定本次输入进入哪条队列；插队输入在当前 Run 的下一轮上下文装配时一次性注入 |
| 并发模型 | 不同 Session 的实例可并发；同一实例同一时刻最多一个 Run |
| 单实例驱动 | 实例内有且只有一个 RunWorker 任务，串行消费输入并调用 `runLoop`；不引入命令总线 |
| Loop 接缝 | 每个 Run 一个 `LoopHandle`：`create(LoopInput)` 只准备、`run()` 执行并返回 `LoopReport`、`abort()` 中断；Runtime 只消费 `LoopReport` |
| 作用域 | 不设 AgentScope；实例生命周期即资源边界，扩展点由 Loop 自身的扩展机制提供 |
| 任务监督 | 不设独立 TaskSupervisor；`JoinHandle` + `RunReport` + 实例代际校验承担全部监督职责 |
| 状态权威 | Runtime 管理实例生命周期与调度事实；Loop 模块管理 LoopStatus；AgentStatus 由 Runtime 派生 |
| Abort | 只中断当前 Run；排队输入不受影响，Run 结算后由新的 Run 继续执行；不销毁实例、不影响会话插件内存 |
| Dispose | 关闭实例并移出映射；不卸载、不删除会话 |
| 生命周期 | 进程内；不支持跨进程恢复，不承诺外部副作用 exactly-once |

> V2 的落地差异（常驻 worker、创建顺序、`creation_timeout` 范围、内联 Factory）见 §16.3；本表其余决策仍然成立。

### 1.1 非目标

不设计 Turn、Phase、模型请求、工具调度、续跑策略或 Loop 内部状态机。Runtime 不加载或保存会话历史，不做上下文装配，不构造 LoopContext，不聚合审批状态，不做 Runtime 级 Redirect，不做跨进程恢复与持久化。插队（Steering）只在“哪条队列”这一层属于 Runtime：附件收集与写会话由上下文插件的 `context/attachments` 收集统一完成，Runtime 提供两条队列、出队监听器和 `Steer` 序列化，Loop 只发布 `LoopStageEvent` 并从会话装配请求。Runtime 也不提供第二套运行状态机：`AgentStatus` 永远是派生值。

### 1.2 为什么去掉 AgentScope、协调器与独立监督组件

V1.2 曾在 Runtime 内叠加三层机制，V1.3 逐层收敛。三项约束全部保留，但不再各自成为组件。

| 被移除的机制 | V1.2 承担的职责 | V1.3 的替代 |
|---|---|---|
| AgentScope | 在实例之上再开一层注册/释放边界：工具集合、权限、Prompt 扩展、Waterfall 注册和释放回调 | `AgentContext` 只持有只读配置；可注册能力由 Loop 自身的扩展点（Waterfall / 生命周期事件）提供。资源释放边界就是实例的 `Closing → Closed`：停止收输入、取消活动 Run、等待 worker 退出 |
| AgentCoordinator 命令总线 | 用有界 mailbox 串行化所有改变调度事实的命令，并据此线性化 | 同一实例内 RunWorker 是唯一写入者；`Mutex<InstanceState>` 只做短临界区状态迁移。没有 mailbox，也就没有命令排队、命令饥饿和控制通道容量问题 |
| TaskSupervisor | ① spawn 并跟踪 Loop 任务；② 把"Loop 已结束"转成"Run 已安全退出"的证明；③ 隔离迟到通知与 panic | ① worker 每 Run `create` 后把 `run()` 放进独立子任务并 `await JoinHandle`，句柄由实例持有；② 安全退出的唯一证据是 `LoopReport` 折算出的 `RunReport` 且 `safe_exit == true`，取消/超时/失败一律按报告或故障结算；③ 子任务的 panic 表现为 `JoinError`，被实例捕获后转为 `NotProcessed(Faulted)` 与实例故障，涂改不了已结算的事实 |

保留的三条硬约束：**只有取得 RunReport 才算 Run 结束**；**只有 Run 结束才允许同实例的下一条输入启动**；**任何迟到结果都必须按 `AgentInstanceId + RunId` 校验，过期即丢弃**。这三条是实现约束，不需要一个独立组件来承载。
