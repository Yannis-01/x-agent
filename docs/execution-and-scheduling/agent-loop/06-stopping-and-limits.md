# Agent Loop 设计：停止、中断和运行限制

> 本文是 [Agent Loop 设计](../agent-loop-design.md)的一部分，包含原设计文档的第 13 章。各章内容原样保留，章节编号沿用原设计文档。

## 13. 停止、Abort 和运行限制

停止检查点包括 Turn Start Waterfall 后、每个普通 Phase 开始前、Before 扩展后、Phase Handler 返回后、After 扩展后、模型真正提交前、Finalize 后、Turn End Waterfall 后、Turn End Event 后，以及 ContinuationWaterfall 每个模块调用前。

~~~rust
struct LoopLimits {
    max_turns: Option<u32>,
    max_tokens: Option<u64>,
    max_tool_calls: Option<u32>,
    max_continuations: Option<u32>,
}
~~~

`max_turns` 统计已经开启的 Turn，`max_continuations` 统计已经实际开启的续推 Turn。`max_tool_calls` 按原始 ToolCall 数量累计，包含并发批次中的每个调用：计数在工具执行阶段结束时按模型给出的调用数量一次性累计，不因并发改为逐调用递增，也不因单个调用失败、被拒绝或被取消而减少。`max_tokens` 按 Finalize 已知的输入和输出 Token 累计，Usage 未知时默认禁止下一次模型请求。

上下文超限后的续推开启新 Turn，计入 `max_turns` 和 `max_continuations`。重新提交模型请求时仍需检查模型请求预算。

Abort 后不允许 Continue。内部停止请求不能被扩展清除。模型请求提交后，即使传输失败，也要依据提交事实记录逻辑请求次数。

### 13.1 Abort 并行清理

Loop 受理当前 Run 的 Abort 后进入 `Interrupting`，触发该 Run 的业务取消信号。已开启的 Turn 仍执行 `Finalize` 和 `Turn End`。进入 Run 收尾时，`LoopEngine` 对本次 Abort 调用一次 `ctx.parallel`，并行运行已注册的清理监听器。

每个监听器拿到当前 `RunId` 和对应的清理资源，负责等待自己的清理工作结束再返回。清理使用独立于业务取消信号的作用域。监听器的结果由 `LoopEngine` 归集，`LoopContext` 的可变写入仍由主 Loop 任务负责。

`ctx.parallel` 采用 DSH Cordis 的等待语义。所有监听器都返回成功或失败后，调用才结束。单个监听器失败时，其他监听器继续清理，错误在全部返回后汇总到 `CleanupReport`。随后执行 `Loop End`，构造 `LoopReport`。`Loop End` 结束且必要清理完成后才发布 `Idle`。Runtime 依据任务退出和资源安全隔离的结果回收 Run。
