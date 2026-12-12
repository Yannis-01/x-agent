# Agent Loop 设计：架构、边界和模块划分

> 本文是 [Agent Loop 设计](../agent-loop-design.md)的一部分，包含原设计文档的第 0、1、2、3 章。各章内容原样保留，章节编号沿用原设计文档。

## 0. 架构与执行总览

### 0.1 模块架构

```mermaid
flowchart TB
    subgraph runtime["AgentRuntime"]
        supervisor["Runtime Supervisor"]
        followup["AgentInstance Follow-up FIFO"]
        followup -->|取下一输入并分配新 RunId| supervisor
        supervisor -->|安全退出后按结果决定是否继续调度| followup
    end

    subgraph agentLoop["Agent Loop · 一个 RunId"]
        handle["LoopFactory / LoopHandle"]
        engine["LoopEngine"]
        control["LoopControl<br/>状态、停止与取消"]
        ctx["LoopContext<br/>本轮数据、累计用量、Turn 历史与续推历史"]
        phases["PhaseExecutor<br/>Context Assembly → Model Request → Tool Execution"]
        finalize["FinalizeHandler<br/>归并结果、计量与限制检查"]
        waterfall["ContinuationWaterfall<br/>按顺序查找首个续推请求"]

        handle --> engine
        handle -->|Abort| control
        control -->|状态与停止信号| engine
        engine -->|独占| ctx
        engine --> phases
        engine --> finalize
        engine --> waterfall
        engine -->|直接读取返回结果| waterfall
    end

    services["SessionService · 模型服务 · ToolExecutor"]
    extensions["外部模块<br/>上下文超限恢复、模型错误恢复、工具结果"]
    supervisor -->|LoopInput 与取消令牌| handle
    handle -->|LoopReport| supervisor
    phases -->|装配上下文、请求模型、调用工具| services
    extensions -->|注册 Waterfall| waterfall
```

### 0.2 Run 与 Turn 执行流程

```mermaid
flowchart TD
    start(["启动 Run · 绑定 RunId 与取消令牌"])
    init["初始化 LoopContext · 进入 Running"]
    loopStart["Loop Start Waterfall → Loop Start Event"]
    runGate{"可以开启 Turn？"}
    turnStart["分配 TurnId → Turn Start Waterfall → Turn Start Event"]
    assembly["Context Assembly<br/>装配本轮模型上下文"]
    model["Model Request<br/>提交请求、处理流式响应并解析结果"]
    tools["Tool Execution<br/>执行工具并按原调用顺序归集结果<br/>无 ToolCall 时返回空结果"]
    finalize["Finalize<br/>归并结果、用量与错误并检查限制"]
    turnEnd["Turn End Event → Turn End Waterfall"]
    ask{"本轮出错，或没有工具调用？"}
    waterfall["Continuation Waterfall<br/>首个 is_continue=true 后停止"]
    gate{"Abort 或硬停止？"}
    decision{"通过停止与运行限制检查？"}
    finish{"退出时已受理 Abort？"}
    abortCleanup["ctx.parallel<br/>并行调用清理监听器，等待全部返回并归集错误"]
    loopEnd["Loop End Waterfall → 结算 LoopReport → Loop End Event"]
    report["返回 LoopReport"]
    runtime(["Runtime 确认安全退出并决定是否启动 Follow-up"])

    start --> init --> loopStart --> runGate
    runGate -->|是| turnStart
    runGate -->|否| finish
    turnStart -->|初始化成功| assembly
    turnStart -->|初始化失败或中断| turnEnd
    assembly -->|成功且允许执行| model
    assembly -->|失败或停止| turnEnd
    model -->|成功且允许执行| tools
    model -->|失败或停止，含上下文超限| turnEnd
    tools -->|完成、失败或停止| turnEnd
    turnEnd --> finalize --> ask
    ask -->|是| waterfall
    ask -->|否| gate
    waterfall -->|返回 ContinuationResult| gate
    waterfall -->|出错，按不继续处理| gate
    gate -->|是| finish
    gate -->|否| decision
    decision -->|是，在同一 RunId 内继续| runGate
    decision -->|停止、无策略命中或限制耗尽| finish
    finish -->|是| abortCleanup --> loopEnd
    finish -->|否| loopEnd
    loopEnd --> report --> runtime
```

三个普通 Phase 都使用第 7 节的 Before/After 协议。模型上下文超限时，本轮跳过工具并进入 Finalize，外部模块随后可以在 Waterfall 中提交恢复意图。Abort 路径等待并行清理结束后才进入 `Loop End`。

结算钩子失败只在本轮记录一个错误，是否继续仍由扩展决定（见 [停止逻辑重设计](10-stop-logic-design.md)）。

## 1. 与 AgentRuntime 的边界

Runtime V1.3 以 AgentInstance 为实例边界，以 SessionId 路由实例，以 RunId 标识一次实际运行。Runtime 负责创建 SubmissionId 和 RunId，启动、监督和回收一个 Loop，管理 Agent 实例级 Follow-up FIFO，处理当前调度批次的 Abort，记录运行结果和对外状态，并在多个 Run 之间传递同一个 AgentContext。

Loop 负责在一个 RunId 内执行多个 Turn，执行 Context Assembly、Model Request、Tool Execution，执行独立 Finalize，根据 Turn 结算结果决定是否继续下一 Turn，响应 Runtime 传入的停止和取消信号，并输出一个 LoopReport。

Loop 不负责 Steering Queue、Steering Pull、Follow-up FIFO、AgentInstance 任务链调度、Session 持久化策略、Action 聚合和用户反馈状态，也不启动另一个 Loop。

Runtime 启动下一个 Loop 属于 AgentInstance 调度层。Loop 内继续下一个 Turn 属于 Loop 层，二者必须使用不同接口和不同策略。

## 2. Loop 运行边界

一次 Loop 对应 Runtime AgentInstance 的一个 RunId。

~~~text
Execution
 ├── Submission 1
 │    └── RunId 1 → Loop 1
 ├── Submission 2 / Follow-up
 │    └── RunId 2 → Loop 2
 └── Submission 3 / Follow-up
      └── RunId 3 → Loop 3
~~~

~~~rust
struct LoopInput {
    runtime_id: RuntimeId,
    session_id: SessionId,
    agent_instance_id: AgentInstanceId,
    submission_id: SubmissionId,
    run_id: RunId,
    context: AgentContext,
    initial_input: AgentInput,
    cancel: CancellationToken,
}
~~~

Loop 不创建新的 RunId。一个 Loop 内的多个 Turn 始终复用同一个 RunId。

本次 Run 的输入保留 Runtime 传入的 `Prompt` 正文与 `parts`。Loop 不解释非文本 part；Context Assembly 读取 `text`，需要结构化片段时从 `Prompt.parts` 读取。

## 3. 模块结构

~~~text
agent-loop/
├── engine.rs
├── context.rs
├── control.rs
├── handle.rs
├── outcome.rs
├── turn.rs
├── phase/
│   ├── executor.rs
│   ├── context_assembly.rs
│   ├── model_request.rs
│   └── tool_execution.rs
├── finalize/
│   └── handler.rs
├── continuation/
│   ├── extension.rs
│   └── chain.rs
├── lifecycle/
│   └── events.rs
└── error.rs
~~~

| 组件 | 职责 |
|---|---|
| LoopEngine | Turn 调度和 Loop 收尾 |
| LoopContext | Loop 内共享运行数据 |
| LoopControl | 状态、停止、abort 和取消 |
| PhaseExecutor | 三个普通 Phase 的完整协议 |
| ContextAssemblyHandler | 装配本轮模型上下文 |
| ModelRequestHandler | 请求模型并在内部解析响应 |
| ToolExecutionHandler | 调用工具并归集结果 |
| FinalizeHandler | Turn 结算和限制检查 |
| ContinuationWaterfall | 按注册顺序判断是否续推并返回 ContinuationResult |
| LoopHandle | Runtime 调用的受控接口 |
