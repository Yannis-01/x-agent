# Agent Loop 设计：Turn、Phase 和工具并发

> 本文是 [Agent Loop 设计](../agent-loop-design.md)的一部分，包含原设计文档的第 6、12 章。各章内容原样保留，章节编号沿用原设计文档。

## 6. Turn 和 Phase

一个 Turn 是一次模型请求及其后续工具处理。

本版本只有三个完整普通 Phase：

1. Context Assembly
2. Model Request
3. Tool Execution

Finalize 是独立的结算阶段。

~~~text
Turn Start
    ↓
Turn Start Waterfall
    ↓
Turn Start Event
    ↓
Context Assembly
    ↓
Model Request
    ├── 内部完成模型响应解析
    └── 形成 ModelTurnResult
    ↓
Tool Execution
    ↓
Turn End Event
    ↓
Turn End Waterfall
    ↓
Finalize
    ↓
Turn Continuation
    ├── ContinueNextTurn
    └── StopLoop
~~~

### 6.1 Loop 与 Turn 生命周期扩展

四个生命周期节点共用 `LoopLifecycleWaterfall`。监听器收到 `SessionId`、`RunId`、节点标识和 `LoopPayload`，Turn 级节点还携带 `TurnId`。Waterfall 返回的 `LoopPayload` 会写回 `LoopContext`。

`BeforeLoopStart` 在发布 Loop Start 通知前执行，失败时记录错误并结束 Turn 调度。`BeforeLoopEnd` 在结算 Run 报告和发布 Loop End 通知前执行，失败会计入最终报告。

#### Turn Start

Turn Start 由 LoopEngine 完成以下顺序：

1. 分配新的 `TurnId` 并创建 `current_turn`。
2. 清空本轮临时错误、阶段产出和 `continuation_request` 等 Turn 级状态。
3. 执行 `Turn Start Waterfall`，允许模块补充本轮准备信息和扩展事实。
4. 发布 `Turn Start Event`，携带阶段标识、`SessionId`、`RunId` 和 `TurnId`。
5. Turn Start Event 完成后进入 Context Assembly。普通 Phase 的 `Control Check` 负责在实际业务 Handler 前检查当前 Run 是否仍允许执行。

`Turn Start Waterfall` 失败时，不执行普通 Phase。LoopEngine 记录错误并进入本轮 Finalize 或终止收尾，具体取决于是否已经建立本轮结算义务。`Turn Start Event` 只负责通知和观测，不能启动 Phase、修改控制状态或清除错误。

#### Turn End

已开启的 Turn 依次执行以下步骤。

1. 发布 `Turn End Event`，携带阶段标识、`SessionId`、`RunId` 和 `TurnId`。
2. 执行 `AfterTurnEnd` Waterfall，监听器可以通过 `LoopPayload` 补充本轮数据和 Run 级扩展数据。
3. 执行 Finalize，结算并归档当前 Turn。
4. 运行仍允许续推时调用 `ContinuationWaterfall`，根据本轮报告判断是否开启下一 Turn。

`AfterTurnEnd` 返回错误时，LoopEngine 记录错误、完成 Finalize 并跳过续推。Turn Start 和 Turn End 事件用于通知，监听器的返回值不参与控制决策。

### 6.2 Context Assembly

负责根据 AgentContext 和 SessionService 装配模型上下文，读取前序 Turn 结果，执行上下文压缩或裁剪，生成本轮 ModelContext。

~~~rust
trait ContextAssemblyHandler: Send + Sync {
    async fn execute(
        &self,
        ctx: &mut LoopContext,
        scope: &PhaseScope,
    ) -> Result<ModelContext, PhaseError>;
}
~~~

SessionService 的内部读取、压缩和持久化策略不属于 Loop。

### 6.3 Model Request

Model Request 是完整的模型交互模块，负责构建请求、检查请求前预算和停止条件、提交模型请求、处理流式响应、解析文本、解析 ToolCall、解析模型停止原因、解析 Usage，并生成 ModelTurnResult。

~~~rust
trait ModelRequestHandler: Send + Sync {
    async fn execute(
        &self,
        ctx: &mut LoopContext,
        model_context: ModelContext,
        scope: &PhaseScope,
    ) -> Result<ModelTurnResult, ModelRequestError>;
}
~~~

模型响应解析不作为独立 Phase，也不发布独立的 Response Parsing 生命周期事件。

~~~rust
enum ModelRequestError {
    ContextLimitExceeded(ContextLimitInfo),
    Transient(ModelServiceError),
    InvalidRequest(ModelServiceError),
    Permanent(ModelServiceError),
    Cancelled,
}
~~~

#### 6.3.1 助手消息开始事件与内容块事件

Model Request 读取模型流时，把流分片转换成助手消息开始事件和消息内容块事件，通过 Cordis 宿主上下文 `emit` 发布，订阅方按事件类型订阅：

| 事件类型 | 名称 | 载荷 |
|---|---|---|
| `AssistantMessageStartedEvent` | `agent-runtime/assistant-message-started` | `agent_runtime_events::AssistantMessageStarted` |
| `AssistantMessageFailedEvent` | `agent-runtime/assistant-message-failed` | `agent_runtime_events::AssistantMessageFailed` |
| `MessagePartUpdatedEvent` | `agent-runtime/message-part-updated` | `core_wire::events::message::EventMessagePartUpdated` |
| `MessagePartDeltaEvent` | `agent-runtime/message-part-delta` | `core_wire::events::message::EventMessagePartDelta` |

四个事件类型定义在 `agent-runtime-events` crate。内容块事件的载荷直接使用 `core-wire` 的 wire 结构。没有宿主上下文时 Loop 不请求模型，因此不存在没有发布方的事件。

助手消息开始事件在响应开始、这次回复的消息标识确定时发布，每条回复一次：载荷带会话标识、消息标识，以及本次运行指定的模型提供方、模型和模式（没有指定模型时取模型服务实际解析到的模型，模式和提供方为空）。组合根把它映射为对外的 `message.created`，`info.role` 为 `assistant`，客户端据此先认定这一轮的助手消息，正文随后由内容块事件和会话写入产生的 `message.updated` 带出。`info` 只带 `core-wire` 的 `AssistantMessage` 已有的字段，整条通知可以按契约严格解码；参考实现在这里使用的 `finish: started` 还不在契约的 `AssistantMessageFinish` 里，所以不带。

一次尝试没有等到成功结束（被重试取代、模型流出错或运行被中止），Loop 发布助手消息失败事件，带上它认定时的消息标识、模型和认定时刻，以及没有完成的原因。组合根把它映射为对外的 `message.updated`：`info` 是开始时的消息头，加上 `finish: failed`、`time.completed` 和 `error.message`。与参考实现一致，消息保留并标记为失败，不撤销；成功结束的回复不产生这条通知。

发布规则：

| 流分片 | 发布的事件 |
|---|---|
| `Chunk::BlockStart` | 一个助手消息开始事件。它是本次模型回复的开始标记，不代表任何内容块开始；Loop 在此时采用模型调用给出的消息标识。适配器没有给出这个标记时，改为在该回复第一个内容块分片到达时发布 |
| 正文块或推理块的第一个增量分片 | 一个 `message.part.updated`：该块的快照，文字为空，`time` 只有 `start` |
| `Chunk::TextDelta` | 一个 `message.part.delta`，`field` 为 `text` |
| `Chunk::ReasoningDelta` | 一个 `message.part.delta`，`field` 为 `thinking` |
| `Chunk::ToolCallDelta` | 一个 `message.part.delta`，`field` 为 `tool_input`，`delta` 是工具输入的片段 JSON 原文 |
| `Chunk::BlockCompleted` | 一个 `message.part.updated`：该块的完整快照，带 `time.start` 和 `time.end` |

模型流只在回复开始时给出一个 `BlockStart`，没有逐块的开始标记。因此内容块的开始快照在该块的第一个增量分片到达时发布；内容块没有增量、整块完成到达时，只发布完成快照。

字段取值：

- `id`：事件自身的标识，形如 `evt_<序号>`，序号在进程内递增。
- `properties.sessionID`：本次 Run 的会话标识。
- `part.id`、`properties.partID`：形如 `prt_<块索引>`，块索引取流分片的 `block_index`。
- `part.messageID`、`properties.messageID`：本次模型回复的标识，取自响应开始标记 `Chunk::BlockStart` 的 `message_id`，由模型调用分配，Loop 不生成。同一次回复的内容块共用；流给出新的尝试标识时采用新的标识，重试前后的内容不拼成一条消息。订阅方按它把同一次回复的内容块拼成一条完整的消息，也可以按它在会话里找到这次回复写入的消息。
- `properties.time`、`part.time`：Unix 纪元起的毫秒数。块的开始时间取该块第一个分片到达的时刻，完成时间取完成分片到达的时刻。
- 正文块对应 `Part::TextPart`，推理块对应 `Part::ReasoningPart`，工具调用块对应 `Part::ToolPart`。推理块的签名放在 `metadata.signature`；工具块在模型输出完成时状态为 `running`，工具执行过程中的状态变化不在 Model Request 阶段发布。
- `task_id`、`agent_id`、`backgroundQuery`、`displayDelta`：留空，序列化时省略。图片、脱敏推理、扩展等没有对应 part 的内容块不发布事件。

内容块事件属于通知。发布失败或监听器出错时记录 `part_event_emit_failed` 调试日志，不打断模型请求，也不影响本轮结果。

### 6.4 Tool Execution

Tool Execution 只处理 Model Request 已经解析出的 ToolCall。

~~~rust
trait ToolExecutionHandler: Send + Sync {
    async fn execute(
        &self,
        ctx: &mut LoopContext,
        calls: &[ToolCall],
        scope: &PhaseScope,
    ) -> Result<ToolBatchResult, ToolExecutionError>;
}
~~~

没有 ToolCall 时仍执行 Tool Execution Phase，默认返回空结果。

**调度方式。** 一个工具调用分两步：`prepare` 校验调用并交给 Tool Runtime，得到待执行的调用或已经确定的结果；`invoke` 执行一个待执行的调用。执行方式由 Tool Runtime 对每个调用给出的执行模式决定，Loop 只读取，不推断，也不提供按运行覆盖的配置。

一轮里的多个调用作为一个批次判定如何执行：

- 判定规则：已准备的调用里只要有一个必须独占执行，整批按模型给出的调用顺序逐个执行；全部都可以与其他调用同时执行时，整批同时执行。
- 判定过程：先准备第一个调用。它必须独占执行时整批逐个执行，后面的调用轮到时才准备，前一个调用返回之后才开始准备下一个。第一个调用可以与其他调用同时执行（或已经在准备阶段有了结果）时，把其余调用也准备出来再判定一次，后面出现的独占调用同样让整批改为逐个执行。
- 两种情况的代价不同。第一个调用就是独占调用时，后面的调用到轮到时才准备，不会提前消耗时限。第一个调用可以并行时，为了知道后面的调用里有没有独占调用，必须先把它们全部准备出来；如果判定结果是逐个执行，这些已经准备好的调用要等前面的调用执行完才轮到自己，等待时间计入各自的 deadline。一轮工具调用的总耗时接近 deadline 时，靠后的调用可能在尚未执行时超时。接受这个代价是为了保持完整判定：另一种做法是只看第一个调用的执行模式，那样独占工具会与其他工具同时执行。
- 准备阶段就已经有结果的调用（工具不存在、被策略拒绝、准备时运行已取消）没有执行模式，不参与判定，它们的结果直接进入归集。
- 查询执行模式出错时，该调用按必须独占执行处理，并沿用已有的准备凭据照常执行；Loop 不为它另外构造拒绝结果。

**归集顺序。** 批次里每个调用按它在模型回复里的位置有一个结果槽位，结果都写进自己的槽位：准备阶段已有结果的调用写入该结果，待执行的调用写入 `invoke` 的结果。全部槽位都有结果之后，按槽位顺序取出。不论这一批如何执行、各调用以何种顺序完成，`tool_results` 的第 n 项都对应本轮第 n 个工具调用。

**工具调用的终态事件。** 每个调用得到结果时，Loop 更新这个调用的内容块并发布一条 `message.part.updated`（见 [6.3.1](#631-内容块事件)）：`Completed` 对应已完成的状态，`Cancelled`、`Failed`、`Rejected` 对应出错的状态。模型输出工具调用时客户端只收到运行中的状态，没有终态时会把这次调用显示为已取消，所以每条经过都要发布：执行完成的、准备阶段就被拒绝的、取消之后没有执行的、运行时不可用的。找不到对应的内容块时没有可更新的目标，什么也不发。逐个执行的调用在各自返回时发布；同时执行的调用在整批都返回后按调用顺序发布。

**取消结算。** 运行在工具执行期间被取消时，本轮的每个调用都有结果，不遗漏：

- 已经返回的调用保留它原来的结果。
- 正在执行的调用不再等待：运行被取消时，循环释放这次调用的等待并记为 `Cancelled`。工具体之后的收尾由 Tool Runtime 和工具自己负责，循环不等它，也不把调用放进独立任务继续运行。
- 取消之后还没有开始的调用不再调用 Tool Runtime，各记为 `Cancelled`。
- 工具结果和取消同时就绪时，保留工具的真实结果。

取消只有一个来源：外部调用 `abort()`，它会触发本次运行的取消令牌。「停止」与取消不同：预算达到上限或扩展要求停止只在停止状态里登记原因，不触发取消令牌，而且只在阶段之外登记。所以工具阶段开始之前如果已经停止，整个工具阶段都不执行；工具批次执行期间不会被停止，同一轮里的工具调用照常执行。

**中止后的结算写入时限。** 运行被取消后，循环为中止补写的工具结果和终止说明共用一个 3 秒的总时限，从第一次结算写入开始计时；这些写入不使用本次运行的取消令牌。超时后，已经写入的不回滚，剩下的不再写，每次没有写成的写入都在运行报告里记一条错误：工具结果记在工具执行阶段，终止说明记在结算阶段，原因都是 `HandlerFailed`，说明里带上调用 ID 或“终止说明”以及超过了时限。循环继续结束并回到 idle。正常运行时的写入不受这个时限约束。代价是超时后会话里可能缺少工具结果，下一轮的模型请求可能被模型服务拒绝；运行报告会反映这种情况。

**取消与拒绝的区分。** Tool Runtime 报告调用出错时，Loop 按下表决定结果的种类。取消不看工具体是否启动：一个调用如果是因为运行被取消而结束，即使它的工具体没有运行，也是被取消的，不是被策略或参数拒绝的。

| 工具体是否启动 | Tool Runtime 给出的结果 | Loop 的结果 |
|---|---|---|
| 任意 | 取消 | `Cancelled` |
| 没有启动 | 其他错误 | `Rejected`，文字是错误说明 |
| 已经启动 | 其他错误 | `Failed`，文字是错误说明 |

没有启动就被取消的调用因此记为 `Cancelled`。这条规则同样作用于准备阶段就因为运行已取消而结束的调用。两种结果在会话里都写成出错的工具结果；交给模型的文字，`Cancelled` 是固定说明 `The tool call was cancelled by the user before it completed. Any partial effects are unknown.`，后半句提示模型这次调用可能已经做了一部分；`Rejected` 是 Tool Runtime 的错误说明。

**工具运行时服务不可用。** 工具运行时不可用时，有两种会在当前框架下出现的表现，另有一条针对服务调用本身出错的防御规则。Loop 在每次准备或执行一个调用之前，都先重新查找工具运行时服务，所以服务被撤下时落在第一种表现上，不会走到服务调用。

- **查找服务失败**（服务没有发布、已经被撤下，或者 Loop 的宿主上下文已经失效）：这时不会发起任何服务调用。准备一个调用时查找失败，这个调用记为 `Rejected`，文字是 `unsupported tool`；后面的调用各自再查找一次，得到同样的结果。一个已经准备好的调用在执行时查找失败，记为 `Failed`，文字是 `tool runtime is unavailable`，它的工具体没有运行。
- **运行时后端返回不可用**：运行时正常回答了这次调用，只是这次调用没有得到执行。这个调用记为 `Failed`，文字是 `tool runtime is unavailable`，只影响这一个调用，后面的调用照常准备。
- **服务调用本身返回错误**（防御规则，在当前框架下没有已知的触发方式）：服务调用返回了外层的错误。这种错误只来自两处：Loop 的宿主上下文已经失效，或者工具运行时服务的发布已经不再接纳新的调用。这两种情形都没有已知的途径落到服务调用上：Loop 在每次服务调用之前都先查找服务，宿主上下文失效或服务已被撤下时，查找这一步就直接失败，不会发起服务调用（见第一条）；而一次服务调用一旦开始，就会持有读取资格直到返回，期间服务被撤下不影响它。实现仍然保留这条规则，是为了防御：框架的保证如果改变，Loop 仍然按这条规则逐调用结算，不会丢失结果。规则是：从出错的那个调用起，本轮剩余的调用都记为 `Failed`，文字是 `tool runtime is unavailable`，不再尝试准备它们。只要运行没有被取消，出错之前已经准备好的调用仍然执行，它们的结果取自各自的返回：在这种情形下丢弃一个已准备的调用等于请求取消，而 Loop 拿不到它的终态；并且不执行它就没有结果。

以上都不是阶段错误：它们只影响各个调用的结果，本轮照常结算。

工具调用计数在阶段结束时按模型给出的调用数量一次性累计，与执行方式、完成顺序和单个调用的结果无关。

工具结果归集完成后，Loop 把本轮的每个工具结果写入会话：一个结果一条消息，角色为 `Tool`，内容是一个 `ToolResult` 块，`tool_use_id` 取对应 ToolCall 的 ID，写入顺序与调用顺序一致。写入规则见 [6.5 会话写入](#65-会话写入)。

### 6.5 会话写入

Loop 在三个时机把运行中产生的对话写回会话，都通过 `SessionService.append_message` 逐条追加：

| 时机 | 写入内容 |
|---|---|
| 轮次循环开始前 | 本次运行的用户输入，一条 `User` 消息 |
| Model Request 中每个内容块完成时 | 模型回复里已完成的思考、正文和工具调用，每个内容块一条 `Assistant` 消息，消息 ID 是这次模型回复的标识 |
| Tool Execution 归集结果后 | 本轮每个工具结果，一条 `Tool` 消息 |

写入规则：

- 会话服务未发布或未声明时不写入，运行照常进行。
- 用户输入和工具结果的消息，ID、UUID 和时间戳留空，由会话服务在写入时补全。
- 模型回复块对应的 `Assistant` 消息，ID 由 Loop 指定，取这次模型回复的标识，与内容块事件里的 `messageID`（见 [6.3.1](#631-内容块事件)）相同；UUID 和时间戳仍由会话服务补全。同一次回复写出的多条消息因此带有相同的 ID，订阅方可以按事件里的 `messageID` 在会话里找到这次回复的内容。
- 工具结果只有 `Completed` 不标记为出错，`Failed`、`Rejected`、`Cancelled`、`Skipped` 和 `OutcomeUnknown` 都标记为 `is_error`。没有文字的结果按固定说明写入。
- Loop 不校验修订。
- 写入失败时该阶段记为错误并结束本次运行：用户输入写入失败记在 Loop Start，模型回复块写入失败记在 Model Request，工具结果写入失败记在 Tool Execution。已经写入的消息不回滚。

Loop 只决定“什么时候写入什么”。是否落盘、如何压缩和裁剪历史仍由会话模块负责，Finalize 不写入会话。

## 12. 工具并发边界

ToolExecutor 属于外部工具模块，Loop 只负责调用 ToolExecutionHandler。一个批次是同时执行还是逐个执行由 Tool Runtime 对每个调用给出的执行模式决定，判定规则见 [6.4 Tool Execution](#64-tool-execution)：有一个调用必须独占执行时整批逐个执行。工具结果按原始 ToolCall 顺序归集，并区分 Completed、Failed、Rejected、Cancelled、Skipped 和 OutcomeUnknown。

Loop 不限制同时执行的工具调用数量；各个工具自己负责自己的资源限制。

工具等待用户反馈时：

- 不改变 Loop 状态
- 不占用线程
- ActionService 负责 Ask/Reply
- 必须独占执行的工具在执行期间没有其他工具运行；可以与其他调用同时执行的工具按它自己的执行模式处理
- Abort 由 Runtime 取消信号传递给工具服务
- 无法确认外部副作用时记录 OutcomeUnknown
