# Agent Loop 设计：运行报告和必须始终保持的规则

> 本文是 [Agent Loop 设计](../agent-loop-design.md)的一部分，包含原设计文档的第 15、16 章。各章内容原样保留，章节编号沿用原设计文档。

> **已被取代的规则。** 第 16 章不变量 11（由 Continuation Waterfall 的返回值决定是否开启下一 Turn）和不变量 15（Finalize 不完整时禁止继续下一 Turn）已由 [停止逻辑重设计](10-stop-logic-design.md) 取代。

## 15. LoopReport

~~~rust
struct LoopReport {
    runtime_id: RuntimeId,
    session_id: SessionId,
    agent_instance_id: AgentInstanceId,
    submission_id: SubmissionId,
    run_id: RunId,
    outcome: LoopOutcome,
    turns: Vec<TurnSummary>,
    usage: UsageSummary,
    errors: Vec<LoopError>,
    continuation_history: Vec<ContinuationRecord>,
    cleanup: CleanupReport,
}

struct CleanupReport {
    complete: bool,
    safe_to_release: bool,
    errors: Vec<LoopError>,
}

enum LoopOutcome {
    Completed,
    Stopped(StopReason),
    Interrupted,
    Failed(LoopError),
}
~~~

LoopReport::Completed 表示这个 Loop 正常结束，不表示 Runtime 必然结束整个 Execution。Runtime 仍可以根据 Follow-up 队列启动下一个 Loop。

结果映射如下：正常完成且没有停止事实时为 `Completed`。达到预算或收到内部停止请求时为 `Stopped`。模型没有工具调用且扩展不要求继续时为 `Completed`。出错且扩展不要求继续时为 `Failed`。Abort 受理后为 `Interrupted`。阶段、Finalize 或 Loop End 发生不可恢复错误时为 `Failed`。Runtime 只有在 `cleanup.safe_to_release = true` 时才回收 RunSlot。

`LoopReport.turns` 由 `LoopContext.turn_history` 按 `TurnId` 顺序生成 `TurnSummary`，不重新读取已经释放的当前 Turn。

### 15.1 诊断日志

Loop 的诊断输出一律通过 `tracing` 发出，target 固定为 `codeagent_agent_runtime`（由 agent-runtime 以常量 `LOG_TARGET` 导出）。Loop 自身不向标准输出或标准错误写入任何内容。

每个普通 Phase（Context Assembly、Model Request、Tool Execution）在开始和结束时各记录一条事件。阶段因停止或前置错误而未执行业务时，这两条事件照常记录。

| 事件 | 级别 | 字段 | 触发时机 |
|---|---|---|---|
| `phase_started` | `debug` | `phase`、`turn_id` | 进入阶段时，在前置扩展之前 |
| `phase_finished` | `debug` | `phase`、`turn_id`、`result`、`skipped` | 阶段结果确定之后，在后置扩展之前 |
| `model_chunk` | `debug` | `sequence`、`chunk_type` 及该分片的规模、token 用量或结果字段 | 模型每返回一个流式分片 |
| `llm_runtime_service_lookup_failed` | `warn` | `error` | 模型请求阶段查找 `LlmRuntimeService` 失败 |
| `part_event_emit_failed` | `debug` | `event`、`error` | 内容块事件发布失败时，`event` 为事件名称 |
| `loop_finished` | `debug` | `report` | `run()` 返回前，值为本次 `LoopReport` |

`model_chunk` 受环境变量 `CODEAGENT_DEBUG_MODEL_CHUNKS` 控制：取值为 `0` 时不记录分片，其余取值和未设置时记录。该变量在每次模型请求时读取一次。

`model_chunk` 的字段直接记录事件类型、块索引、内容长度、token 用量或错误类别，仅保留定位模型流所需的信息。模型可见文本、推理文本、工具参数、工具结果和扩展载荷不写入诊断日志；需要查看完整模型内容时应使用会话记录或分片事件。

日志的落盘由宿主负责。宿主 `core-bootstrap` 的全局 tracing subscriber 包含一个按天切分的文件层，接收上述 target 以及子代理派发与团队协作的 `codeagent_agent_coordination`，写入工作目录下的 `logs/agent-runtime.log.<UTC 日期>`。这些 target 同时登记在本机诊断层，因此同一条日志还会写进程标准错误；SDK 终端模式下写入 `core-stderr.log`，被启动器拉起且未设置 `CODEAGENT3_DEFAULT_DEBUG` 时只留 WARN 及以上。Loop 自身不安装 subscriber：全局 subscriber 在进程内只能设置一次，且已设置后无法追加，因此由唯一安装它的宿主统一配置各层。日志写入失败时事件被丢弃，不影响 Loop 执行。

## 16. 关键不变量

1. 一个 Loop 只对应一个 RunId。
2. 一个 Loop 内可以有多个 Turn。
3. 一个 Turn 只有一次 Finalize。
4. Turn Start Waterfall 和 Turn Start Event 在普通 Phase 之前各执行一次。
5. 每个已开启的 Turn 都在 Finalize 前依次发送 Turn End 通知并执行 Turn End Waterfall。
6. Model Response Parsing 不作为独立 Phase。
7. Context Assembly、Model Request、Tool Execution 使用完整 Phase 协议。
8. Finalize 使用独立结算协议。
9. Model Request 失败也必须进入 Finalize。
10. 上下文超限等业务原因由外部模块通过 Continuation Waterfall 返回 `ContinuationResult`。
11. Continuation Waterfall 只在本轮出错或模型没有工具调用时调用，LoopEngine 根据扩展是否要求继续以及续推次数决定是否开启下一 Turn；本轮没有出错且有工具调用时不调用它，直接开启下一 Turn；本轮出错且用量未知时不询问扩展，直接以失败结束。
12. Steering 完全不属于 Loop。
13. AgentInstance Follow-up 与 Loop Turn Continuation 分层处理。
14. Abort 和硬停止优先于任何续推。
15. Finalize 不完整时禁止继续下一 Turn。
16. 旧 Run 的迟到结果不能修改新 Run。
17. Loop 只输出 LoopReport，不负责 Execution 终态。
18. `LoopContext` 在一个 Run 内只有一个实例，所有 Waterfall 扩展拿到的是同一个对象的借用；引擎不复制、不合并副本。
