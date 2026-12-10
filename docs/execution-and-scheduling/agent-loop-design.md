# Agent Loop 最终版设计 V5.0

> Rust 风格架构设计。本文只定义 Loop 模块。Steering、Follow-up、Session 编排和 AgentRuntime 由外部模块负责。

本文是 Agent Loop 设计的索引。设计正文按主题拆分在 [agent-loop/](agent-loop/) 目录下，各章的编号沿用拆分前的设计文档。修改 Loop 相关代码时，同步修改对应的章节文件。

## 阅读顺序

| 主题 | 文件 | 原设计文档的章节 |
|---|---|---|
| 架构、边界和模块划分 | [架构与执行总览、与 AgentRuntime 的边界、运行边界、模块结构](agent-loop/01-overview.md) | 0、1、2、3 |
| 状态和上下文 | [Loop 状态、LoopContext](agent-loop/02-state-and-context.md) | 4、5 |
| Turn、Phase 和工具并发 | [Turn 和 Phase、工具并发边界](agent-loop/03-turn-and-phases.md) | 6、12 |
| Phase 执行协议 | [普通 Phase 执行协议、Model Request 错误与 Turn 结算](agent-loop/04-phase-protocol.md) | 7、8 |
| 结算、续推和轮次调度 | [Finalize 独立结算协议、Turn 续推机制、Turn 调度伪代码](agent-loop/05-settlement-and-continuation.md) | 9、10、11 |
| 停止、中断和运行限制 | [停止、Abort 和运行限制](agent-loop/06-stopping-and-limits.md) | 13 |
| 与 Runtime 的接口 | [Loop 与 Runtime 接口契约](agent-loop/07-runtime-interface.md) | 14 |
| 运行报告和不变量 | [LoopReport、关键不变量](agent-loop/08-report-and-invariants.md) | 15、16 |
| 验收和总结 | [验收测试、最终结论](agent-loop/09-acceptance.md) | 17、18 |

以上章节描述 Loop 的常规执行路径。下面三份是后续的设计，它们取代了上面部分章节里的规则，冲突时以下面的为准：

| 设计 | 文件 | 状态 |
|---|---|---|
| 停止逻辑重设计 | [Loop 停止逻辑重设计](agent-loop/10-stop-logic-design.md) | 已实现 |
| 中止重设计 | [Loop 中止重设计](agent-loop/11-abort-design.md) | 已实现（状态事件一节除外） |
| 续推策略设计 | [续推策略设计：停止前询问扩展](../superpowers/specs/2026-12-09-continuation-strategy-design.md) | 已实现 |

## 6.4 Tool Execution

工具执行阶段的完整说明见 [Turn 和 Phase：6.4 Tool Execution](agent-loop/03-turn-and-phases.md#64-tool-execution)。

### 6.3.1 内容块事件

内容块事件的说明见 [Turn 和 Phase：6.3.1 内容块事件](agent-loop/03-turn-and-phases.md#631-内容块事件)。

### 6.5 会话写入

会话写入的说明见 [Turn 和 Phase：6.5 会话写入](agent-loop/03-turn-and-phases.md#65-会话写入)。

## 按章节查找

| 章节 | 所在文件 |
|---|---|
| 0. 架构与执行总览 | [01-overview.md](agent-loop/01-overview.md) |
| 1. 与 AgentRuntime 的边界 | [01-overview.md](agent-loop/01-overview.md) |
| 2. Loop 运行边界 | [01-overview.md](agent-loop/01-overview.md) |
| 3. 模块结构 | [01-overview.md](agent-loop/01-overview.md) |
| 4. Loop 状态 | [02-state-and-context.md](agent-loop/02-state-and-context.md) |
| 5. LoopContext | [02-state-and-context.md](agent-loop/02-state-and-context.md) |
| 6. Turn 和 Phase | [03-turn-and-phases.md](agent-loop/03-turn-and-phases.md) |
| 7. 普通 Phase 执行协议 | [04-phase-protocol.md](agent-loop/04-phase-protocol.md) |
| 8. Model Request 错误与 Turn 结算 | [04-phase-protocol.md](agent-loop/04-phase-protocol.md) |
| 9. Finalize 独立结算协议 | [05-settlement-and-continuation.md](agent-loop/05-settlement-and-continuation.md) |
| 10. Turn 续推机制 | [05-settlement-and-continuation.md](agent-loop/05-settlement-and-continuation.md) |
| 11. Turn 调度伪代码 | [05-settlement-and-continuation.md](agent-loop/05-settlement-and-continuation.md) |
| 12. 工具并发边界 | [03-turn-and-phases.md](agent-loop/03-turn-and-phases.md) |
| 13. 停止、Abort 和运行限制 | [06-stopping-and-limits.md](agent-loop/06-stopping-and-limits.md) |
| 14. Loop 与 Runtime 接口契约 | [07-runtime-interface.md](agent-loop/07-runtime-interface.md) |
| 15. LoopReport | [08-report-and-invariants.md](agent-loop/08-report-and-invariants.md) |
| 16. 关键不变量 | [08-report-and-invariants.md](agent-loop/08-report-and-invariants.md) |
| 17. 验收测试 | [09-acceptance.md](agent-loop/09-acceptance.md) |
| 18. 最终结论 | [09-acceptance.md](agent-loop/09-acceptance.md) |
