# Agent Loop 设计：验收测试和总结

> 本文是 [Agent Loop 设计](../agent-loop-design.md)的一部分，包含原设计文档的第 17、18 章。各章内容原样保留，章节编号沿用原设计文档。

> **已被取代的规则。** 第 17 章验收表里“续推结果跨 Turn 记录”“首个续推请求结束 Waterfall”“Finalize 归并失败”三行，以及第 18 章“Continuation Waterfall 消费该事实……LoopEngine 根据 `is_continue` 决定是否启动下一 Turn”的描述，已由 [停止逻辑重设计](10-stop-logic-design.md) 取代。

## 17. 验收测试

| 场景 | 预期 |
|---|---|
| 正常多 Turn | 三个 Phase 按顺序执行，每 Turn 一次 Finalize |
| 续推结果跨 Turn 记录 | Turn 1 的 `ContinuationResult` 追加到历史，Turn 2 重新执行 Waterfall。Turn 2 返回 `is_continue = false` 时自然结束 |
| 首个续推请求结束 Waterfall | 模块 A 返回 `false`，模块 B 返回 `true`，模块 C 跳过。Turn End 后根据 `is_continue` 开启下一 Turn |
| Model Request 成功且无 ToolCall | Tool Execution 空执行，进入 Finalize |
| Model Request 上下文超限 | 不执行 Tool，Finalize 后由 Waterfall 返回 `is_continue`，Turn End 后决定是否进入下一 Turn |
| 上下文压缩失败 | 当前 Loop Failed，不无限重试 |
| 续推次数耗尽 | 不再 Continue，输出停止结果 |
| Finalize 归并失败 | 保留错误，禁止续推 |
| Abort 与续推竞争 | Abort 胜出，不启动下一 Turn |
| Abort 并行清理 | 一个监听器失败、另一个仍在清理时保持 Interrupting。全部监听器返回后归集错误，再执行 Loop End |
| max_turns 达到 | 不再提交模型请求 |
| Phase Waterfall 分发入口 | 默认占位实现在三个普通 Phase 的前后各被调用一次，每次都拿到当前 Run 的 `LoopContext` |
| Phase Waterfall Before 失败 | Handler 不执行，阶段记录为未执行和对应错误；After 仍被调用并看到“未执行”结果，写入的数据留在同一份 `LoopContext` 中 |
| 工具等待反馈 | Loop 保持 Running，Action 由外部服务管理 |
| 工具并发执行 | 一轮里的调用全部可以与其他调用同时执行时整批同时执行：第一个调用尚未返回时第二个调用的工具体已经开始执行。结果仍按调用顺序归集，先完成的调用排在后面时位置不变 |
| 工具串行执行 | 一轮里有一个调用必须独占执行时整批按调用顺序逐个执行，不论它排在前面还是后面：每个调用开始时前一个调用已经结束。同一个工具的不同调用按各自的调用参数判定 |
| 工具并发失败 | 一个调用执行失败、被拒绝或在准备阶段被拒绝，不影响同批其他调用的执行和结果；所有结果槽位归集，按原始顺序返回，本轮不记为出错 |
| 工具执行期间取消 | 运行结果为 Interrupted，本轮每个调用都有结果：已经返回的保留原结果，其余调用都是已取消。没有启动就被取消的调用（包括已经准备好但尚未执行的调用）记为已取消，不是已拒绝；它们的工具体不执行 |
| 工具结果写入会话 | Tool Execution 归集结果后，每个工具结果按调用顺序各写入一条 `Tool` 消息，紧跟在对应的工具调用之后 |
| 工具结果写入失败 | 会话服务拒绝写入时，本轮在 Tool Execution 阶段记为出错，运行结果为 Failed；已写入的消息保留 |
| 没有会话服务 | 用户输入、模型回复和工具结果都不写入，运行照常完成 |
| 内容块事件（带增量） | 正文块先发一条文字为空的 `message.part.updated`，每个文本增量各发一个 `message.part.delta`，完成后发一条带完整文字的 `message.part.updated`；推理块和工具输入的增量 `field` 分别为 `thinking` 和 `tool_input` |
| 内容块事件（整块到达） | 内容块没有增量分片时只发一条完成快照；工具调用块的完成快照状态为 `running` |
| 内容块事件发布失败 | 监听器返回错误时模型请求继续读取后续分片，本轮结果与没有该监听器时相同 |
| 旧 Run 迟到结果 | 被 Runtime Supervisor 丢弃或记录为过期 |
| Runtime Follow-up | 新建 RunId 和新的 Loop |
| Steering 输入 | 由 Runtime 的插队队列与上下文插件的附件收集处理，Loop 只发布通用的 `LoopStageEvent` 阶段通知，不出现 Steering API |
| 阶段诊断日志 | 每个普通 Phase 在开始和结束各记录一条 `debug` 事件，携带阶段名、轮次标识和阶段结果；模型未请求工具时，Tool Execution 仍然记录这两条事件，结果为未执行 |
| Loop 诊断输出 | 模型分片、模型服务查找失败和 Run 结束以 target `codeagent_agent_runtime` 通过 `tracing` 发出，级别分别为 `debug`、`warn`、`debug`；事件写入 `logs/agent-runtime.log`，其中 WARN 及以上同时出现在本机诊断输出（标准错误，SDK 终端模式写 `core-stderr.log`） |

## 18. 最终结论

Loop 是一个以 RunId 为边界的多 Turn 执行引擎。它只处理：

~~~text
Context Assembly
    ↓
Model Request（内部解析响应）
    ↓
Tool Execution
    ↓
Finalize
    ↓
Turn Continuation
~~~

Context 超限时，当前 Turn 先由 Finalize 结算，Continuation Waterfall 消费该事实并返回 `ContinuationResult`。LoopEngine 根据 `is_continue` 决定是否启动下一 Turn，并记录 `continue_reason` 与 `source` 日志。Runtime 负责更高层的 AgentInstance、Follow-up、Abort 和 Session 关系管理。Steering 的队列、出队与附件序列化属于 Runtime：Loop 每轮只发布 `LoopStageEvent` 阶段通知，由上下文插件订阅该事件后收集附件并写入会话，Loop 再从会话装配请求；它不持有队列，也不增加 Steering API、Phase 或生命周期协议。
