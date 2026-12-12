# AgentRuntime 详细设计 V1.3

> Rust 风格架构设计 · AgentRuntime 与 Loop 双模块插件 · 以 `runAgent` 四步执行流程为主线 · 进程内运行 · 评审稿
>
> 基于 V1.2 增量演进。V1.3 把执行逻辑收敛为 `runAgent` 的四步：构建实例、查询并准备会话（存在则恢复、不存在则创建）、维护映射、调用 `runLoop(agentContext)`；同时去掉 AgentScope、独立任务监督组件和命令总线式协调器，把它们的约束并入实例与 RunWorker 的少量不变量。本文不展开 Loop 内部执行算法。
>
> Loop 侧接口按 **AgentLoop 最终版设计 V5** 对齐：每次 Run 由 `LoopFactory::create(LoopInput)` 准备、由 `LoopHandle::run()` 执行并返回 `LoopReport`；Runtime 只消费报告，不构造、不读取 `LoopContext`。

本文是 AgentRuntime 设计的索引。设计正文按主题拆分在 [agent-runtime/](agent-runtime/) 目录下，各章的编号沿用拆分前的设计文档。正文里的 `§N` 指本设计的章号，按下面的对照表定位文件。修改 Runtime 相关代码时，同步修改对应的章节文件。

## 阅读顺序

| 主题 | 文件 | 原设计文档的章节 |
|---|---|---|
| 定位、设计决策、非目标、去掉 AgentScope 的理由 | [定位与设计决策](agent-runtime/01-overview.md) | 1 |
| 插件与模块结构、Cordis 服务化装配、标识与生命周期 | [插件结构、标识与生命周期](agent-runtime/02-architecture-and-lifecycle.md) | 2、3 |
| 请求类型、`AgentOptions`、受理回执与校验 | [runAgent 入口契约](agent-runtime/03-run-agent-contract.md) | 4 |
| 四步执行流程、失败与并发矩阵 | [runAgent 四步执行流程](agent-runtime/04-run-agent-flow.md) | 5 |
| `AgentContext`、`AgentInstance`、实例生命周期与释放 | [AgentContext 与 AgentInstance](agent-runtime/05-context-and-instance.md) | 6 |
| Loop 接入契约、取消、运行预算、安全退出 | [Loop 模块接入契约](agent-runtime/06-loop-module-interface.md) | 7 |
| RunWorker、Followup、插队、Abort、Dispose、Shutdown | [调度](agent-runtime/07-scheduling.md) | 8 |
| Agent 状态机、快照与事件、等待记录、配置与错误模型 | [状态、配置与错误模型](agent-runtime/08-state-config-and-errors.md) | 9、10 |
| Rust 模块划分、核心不变量 | [Rust 模块划分与核心不变量](agent-runtime/09-rust-modules-and-invariants.md) | 11、12 |
| 验收与测试矩阵、接口覆盖核对、实施顺序、V1.2 差异 | [验收矩阵与实施顺序](agent-runtime/10-acceptance-and-implementation.md) | 13、14 |
| 阶段编号、类图 | [附录：阶段编号与类图](agent-runtime/11-appendix-diagrams.md) | 15.1、15.2 |
| 属性定义 | [附录：属性定义](agent-runtime/12-appendix-types.md) | 15.3 |
| 阶段标注时序、阶段—类型矩阵、生命周期速查 | [附录：阶段时序、类型矩阵与生命周期速查](agent-runtime/13-appendix-stage-matrix.md) | 15.4、15.5、15.6 |
| V2 后缀词表、类型映射、与 V1.3 的已知差异 | [V2 实现映射与命名](agent-runtime/14-v2-mapping.md) | 16 |
| 任务终态通知注入插队队列（V2 增量） | [任务通知注入](agent-runtime/15-task-notification-injection.md) | V2 增量 |

## 按章节查找

| 章节 | 所在文件 |
|---|---|
| 1. 定位与设计决策 | [01-overview.md](agent-runtime/01-overview.md) |
| 2. 插件与模块结构 | [02-architecture-and-lifecycle.md](agent-runtime/02-architecture-and-lifecycle.md) |
| 3. 标识与生命周期 | [02-architecture-and-lifecycle.md](agent-runtime/02-architecture-and-lifecycle.md) |
| 4. `runAgent` 入口契约 | [03-run-agent-contract.md](agent-runtime/03-run-agent-contract.md) |
| 5. `runAgent` 四步执行流程 | [04-run-agent-flow.md](agent-runtime/04-run-agent-flow.md) |
| 6. `AgentContext` 与 AgentInstance | [05-context-and-instance.md](agent-runtime/05-context-and-instance.md) |
| 7. Loop 模块接入契约 | [06-loop-module-interface.md](agent-runtime/06-loop-module-interface.md) |
| 8. 调度：单实例串行、Followup、Abort、Dispose | [07-scheduling.md](agent-runtime/07-scheduling.md) |
| 9. 状态与快照 | [08-state-config-and-errors.md](agent-runtime/08-state-config-and-errors.md) |
| 10. 配置与错误模型 | [08-state-config-and-errors.md](agent-runtime/08-state-config-and-errors.md) |
| 11. Rust 模块划分 | [09-rust-modules-and-invariants.md](agent-runtime/09-rust-modules-and-invariants.md) |
| 12. 核心不变量 | [09-rust-modules-and-invariants.md](agent-runtime/09-rust-modules-and-invariants.md) |
| 13. 验收与测试矩阵 | [10-acceptance-and-implementation.md](agent-runtime/10-acceptance-and-implementation.md) |
| 14. 实施顺序与 V1.2 差异 | [10-acceptance-and-implementation.md](agent-runtime/10-acceptance-and-implementation.md) |
| 15. 附录：数据结构、类图与阶段映射 | [11-appendix-diagrams.md](agent-runtime/11-appendix-diagrams.md)、[12-appendix-types.md](agent-runtime/12-appendix-types.md)、[13-appendix-stage-matrix.md](agent-runtime/13-appendix-stage-matrix.md) |
| 16. V2 实现映射与命名 | [14-v2-mapping.md](agent-runtime/14-v2-mapping.md) |
| V2 增量：任务通知注入 | [15-task-notification-injection.md](agent-runtime/15-task-notification-injection.md) |

## 相关设计

| 设计 | 文件 |
|---|---|
| Loop 模块 | [Agent Loop 最终版设计 V5](agent-loop-design.md) |
| 子 Agent 与团队协作 | [agent_coordination/](agent_coordination/) |
