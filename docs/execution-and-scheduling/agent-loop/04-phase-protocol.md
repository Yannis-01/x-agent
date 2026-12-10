# Agent Loop 设计：普通 Phase 的执行协议和出错后的结算

> 本文是 [Agent Loop 设计](../agent-loop-design.md)的一部分，包含原设计文档的第 7、8 章。各章内容原样保留，章节编号沿用原设计文档。

## 7. 普通 Phase 执行协议

Context Assembly、Model Request 和 Tool Execution 使用统一协议：

~~~text
Before Waterfall
    ↓
Before Event
    ↓
Control Check
    ↓
Phase Handler
    ↓
After Waterfall
    ↓
After Event
    ↓
Stop Check
~~~

普通 Phase 的每次执行都由 `PhaseExecutor` 负责���排。三个普通 Phase 共享这套协议，具体 Handler 只负责阶段业务，不能自行跳过停止检查、改变阶段顺序或直接发布阶段生命周期事件。

### 7.1 Before Waterfall

`Before Waterfall` 是阶段开始前的串行扩展链。扩展按稳定注册顺序执行，每个扩展完成后才调用下一个扩展。扩展可以通过 `&mut LoopContext` 修改当前 Loop 的允许字段，也可以修改本阶段的受控输入，例如 `ModelRequest`、工具调用准备信息或阶段元数据。

前一个扩展提交的修改对后续扩展和 `Phase Handler` 立即可见。扩展可以补充事实、设置准备信息、调整受支持的请求字段，或返回错误终止本阶段。身份、`LoopControl`、错误历史、已结算 Turn 和运行限制不能被扩展直接覆盖。

`Before Waterfall` 完成后，PhaseExecutor 对被修改的阶段输入执行最终校验。Model Request 的请求完整性、模型能力、上下文预算和停止条件必须在请求修改完成后重新检查。

#### 7.1.1 `LoopContext` 的传递方式

`LoopContext` 由主 Loop 任务独占。每次调用 Waterfall 扩展或事件处理器时，引擎把同一个对象以借用方式交给对方，不复制对象，也不在调用结束后合并副本。

| 调用方 | 拿到的访问权限 | 可用的写入途径 |
|---|---|---|
| Waterfall 扩展（Before、After、Turn Start、Turn End、Continuation、Finalize） | `&mut LoopContext` | 直接写入 `payload`：本轮工作数据 `payload.turn`、扩展共享数据 `payload.extras`，以及本次 Run 的用户输入覆盖 `payload.prompt`；通过受控方法 `request_stop`、`register_cleanup` 登记停止和清理 |
| 事件处理器（Loop Start、Turn Start Event、Before Event、After Event、Turn End Event、Loop End） | `&LoopContext`，只读 | 无 |

选择直接借用而不是复制后合并，依据以下三条协议要求：

1. 前一个扩展提交的修改必须对后续扩展立即可见。副本只有在每个扩展返回后立即合并才能满足这一点，等价于直接借用。
2. 扩展失败后已经写入的修改不回滚。副本在失败分支没有合理的合并规则：丢弃会同时丢失停止请求和清理登记，写回则与直接借用相同。
3. 模块之间不存在并发写入，不需要为同一份 `LoopContext` 增加内部锁。

受保护字段依靠模块可见性隔离：身份、报告、预算、历史、错误和控制标志由引擎维护，扩展无法访问。扩展可写的只有 `payload`；停止与清理只能通过受控方法登记，已登记的停止原因不会被后来的请求覆盖。

#### 7.1.2 Waterfall 的分发实现

Waterfall 扩展链在实现上分为扩展本身和分发入口两部分：

- 扩展实现 `LoopExtension`，通过 `LoopEngine::with_extension` 按优先级注册，同一优先级保持注册顺序。
- 分发入口实现 `PhaseWaterfall`，由引擎在 Before Waterfall 和 After Waterfall 处调用，并传入当前的 `&mut LoopContext`。分发入口通过 `LoopEngine::with_phase_waterfall` 替换，默认实现不做任何事。

当前的分发入口是占位实现，尚未接入宿主的事件分发能力。扩展仍然直接由引擎逐个调用；分发入口被调用时不向任何外部监听方转发 `LoopContext`。后续接入宿主的 `waterfall` 分发时，只替换 `PhaseWaterfall` 的实现，引擎调用点、调用顺序和错误处理不变。

分发入口返回错误时按所在位置处理：Before 返回错误时阻止本阶段的 Handler，阶段记录为未执行；After 返回错误时追加该错误并继续后续调用。两种情况下 After Waterfall 都会被调用，并看到对应的阶段结果。

### 7.2 Before Event

`Before Event` 是阶段开始通知。PhaseExecutor 发布阶段标识、`RunId`、`TurnId`、当前输入摘要和当前控制快照，供观测、审计和扩展协调使用。

该事件用于记录阶段即将开始以及本次阶段是否通过前置扩展。事件处理器不能绕过 `Control Check`，不能直接启动下一个 Phase，也不能覆盖 Loop 的权威控制状态。事件处理失败时，PhaseExecutor 记录错误并按阶段错误策略处理，是否继续执行由该阶段协议决定。

### 7.3 Control Check

`Control Check` 在业务 Handler 之前读取 `LoopControl`。检查当前 `RunId` 是否仍有效、Loop 是否已进入 `Interrupting`、取消令牌是否已触发，以及当前阶段是否允许继续执行。

检查通过后才调用 `Phase Handler`。检查失败时不调用 Handler，PhaseExecutor 生成未执行的阶段结果，并把取消或停止事实交给 Finalize。该检查只读取控制状态，不修改 `LoopContext`。

### 7.4 Phase Handler

`Phase Handler` 执行阶段的核心业务：

- `Context Assembly` 读取历史 Turn、Session 数据和扩展事实，生成本轮 `ModelContext`。
- `Model Request` 构建 `ModelRequest`，调用 LLM 的全量或流式接口，保存模型响应和请求提交事实，并生成统一的 `ModelTurnResult`。
- `Tool Execution` 接收已解析的 `ToolCall`，按 [6.4 Tool Execution](03-turn-and-phases.md#64-tool-execution) 的判定规则决定这一批同时执行还是逐个执行，再按原调用顺序归集 `ToolBatchResult`。

Handler 使用 `&mut LoopContext` 写入阶段产出。并发工具任务使用独立的 `ToolContext` 或局部结果，完成后由 Handler 在主 Loop 任务中归并。Handler 返回错误时，PhaseExecutor 记录错误，保留已经提交的事实，并继续执行后置扩展。

### 7.5 After Waterfall

`After Waterfall` 是阶段完成后的串行扩展链。扩展可以读取 Handler 的成功结果或错误事实，补充 `LoopContext`、归并阶段元数据、生成审计信息，并对允许修改的阶段结果执行后处��。

After 扩展不能把 Handler 的失败改写为成功，也不能清除已经记录的错误、取消或请求提交事实。某个 After 扩展失败时，PhaseExecutor 追加该扩展的错误，继续尝试后续 After 扩展，并保留原始 Handler 结果。

如果 Phase 在 `Control Check` 阶段被阻止，Handler 没有执行，After Waterfall 仍可以接收“未执行”结果，用于清理临时准备数据和记录阶段审计。是否执行 After 扩展由 PhaseExecutor 统一决定。

被前置阶段错误或停止整体跳过的 Phase 不进入本节协议：它既不执行 Before Waterfall、After Waterfall，也不发布 Before Event、After Event，只由 LoopEngine 在本轮记录中登记为未执行及原因。

### 7.6 After Event

`After Event` 是阶段结束通知。PhaseExecutor 发布阶段最终状态、Handler 是否执行、阶段结果摘要、错误列表、请求提交事实和控制快照，供观测、审计和指标模块消费。

该事件发生在 After Waterfall 完成后。事件处理器不能修改已经结算的阶段结果，也不能把失败改写为成功。事件处理失败会追加为阶段错误，并进入后续停止检查。

### 7.7 Stop Check

`Stop Check` 在普通 Phase 完成后读取 `LoopControl` 和阶段结果，判断下一个普通阶段是否允许执行。检查范围包括 Abort、取消令牌、内部停止原因、运行限制和当前阶段是否产生了阻止后续执行的不可恢复错误。

检查通过时，PhaseExecutor 才进入下一个普通 Phase。检查失败时，PhaseExecutor 停止后续普通业务工作并把当前 Turn 交给 Finalize。`Stop Check` 不负责启动下一 Turn，也不直接执行 Loop End。下一 Turn 是否开启由 LoopEngine 决定：本轮出错或模型没有工具调用时，先由 Continuation Waterfall 询问扩展；本轮没有出错且有工具调用时直接开启，不询问扩展；本轮出错且用量未知时不询问扩展，直接以失败结束。

### 7.8 普通 Phase 的错误和执行规则

- `Before Waterfall` 错误会阻止 Handler，阶段仍发布结束事实并进入后续结算。
- `Before Event`、`After Event` 或扩展链错误都必须写入 `LoopErrorState`，不能覆盖已有错误。
- Handler 错误发生后，PhaseExecutor 尽力执行 After Waterfall 和 After Event。
- 已经写入 `LoopContext` 的事实不会因为后续扩展失败自动回滚。
- 每个普通 Phase 最多调用一次 Handler。Handler 未执行时必须记录未执行原因。
- 普通 Phase 完成后必须执行 `Stop Check`，该检查只决定当前 Turn 的后续普通阶段是否继续。

## 8. Model Request 错误与 Turn 结算

Model Request 发生错误时，Tool Execution 不执行，但当前 Turn 不能直接丢弃。

~~~text
Context Assembly
    ↓
Model Request
    ├── 成功 → Tool Execution
    └── 失败 → Finalize
~~~

ContextLimitExceeded 必须先经过 Finalize，记录请求是否已经提交、模型请求次数、已知 Usage、上下文限制信息和本轮失败原因。之后由续推扩展判断是否压缩上下文并进入下一 Turn。
