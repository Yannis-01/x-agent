# Agent Loop 设计：结算、续推和轮次调度

> 本文是 [Agent Loop 设计](../agent-loop-design.md)的一部分，包含原设计文档的第 9、10、11 章。各章内容原样保留，章节编号沿用原设计文档。

> **已被取代的规则。** 第 9 章的“Finalize 不完整时默认禁止续推”和第 10 章的“Continuation Waterfall 在每个 Turn End 后调用，它的返回值决定是否进入下一 Turn”已由 [停止逻辑重设计](10-stop-logic-design.md) 取代：结算不完整的轮次同样允许扩展决定是否重试；模型返回了工具调用且本轮没有出错的轮次直接进入下一轮，出错的轮次和模型没有工具调用的轮次才调用 Continuation Waterfall。续推 waterfall 的调用时机和追加输入见第 10 章。

## 9. Finalize 独立结算协议

Finalize 不复用普通 Phase 的 Before/After 协议。

~~~text
建立结算义务
    ↓
归并 ModelTurnResult
    ↓
归并 ToolBatchResult
    ↓
统计请求次数和 Usage
    ↓
记录错误、停止和取消事实
    ↓
检查运行限制
    ↓
生成 TurnReport
    ↓
发布 Turn End
~~~

~~~rust
trait FinalizeHandler: Send + Sync {
    async fn execute(
        &self,
        ctx: &mut LoopContext,
        turn: &TurnHandle,
        result: &TurnResult,
    ) -> Result<FinalizeReport, FinalizeError>;
}
~~~

Finalize 负责读取并归档当前 Turn 的 `LoopError`，从 `current_turn` 读取模型和工具的已知产出，统计逻辑模型请求次数和已知 Token 用量，记录停止和中断事实，检查运行限制并生成幂等结算标记。Finalize 失败时返回 `FinalizeError`，Loop 仍生成 `complete = false` 的结算报告并禁止续推。

Finalize 不负责自动压缩上下文、启动下一次模型请求、启动工具、持久化 Session 或启动下一个 Loop。

**中止后的终止说明。** 运行被用户中止时，Finalize 在扩展的结算钩子返回之后、预算检查之前，向会话追加一条终止说明：角色为用户，内容是 `[Request interrupted by user]`，`synthesized` 为真，`kind` 为对话，落盘，静音（`is_mute` 为真，不推送给客户端），`meta` 里带 `agentInterrupted`（值为 `user`）。它排在所有工具结果之后；之后如果有排队的新输入，新输入排在它后面。没有会话服务时不写；写入失败记为结算阶段的错误（`HandlerFailed`），运行仍然以“被中断”结束。

“被用户中止”的判定是：停止状态已登记中断，或者本次运行的取消令牌已取消。后者是必要的，因为运行时层受理中止时先取消令牌、后登记中断，循环可能在两者之间就走到结算。两轮之间被受理的中止没有轮次结算：循环在运行收尾处（`BeforeLoopEnd` 之后、报告结算之前）检查一次，还没有写过终止说明时补写。同一次运行最多写一条终止说明，写入失败也不重试。

Finalize 不完整时默认禁止续推。

~~~rust
enum TurnResult {
    Completed,
    ModelFailed(ModelRequestError),
    ToolFailed(ToolExecutionError),
    Stopped(StopReason),
    Interrupted,
}

struct TurnReport {
    turn_id: TurnId,
    state: TurnState,
    result: TurnResult,
    finalize: FinalizeReport,
    request_submitted: bool,
    usage: UsageSummary,
    stop_reason: Option<StopReason>,
    errors: Vec<LoopError>,
}

struct FinalizeReport {
    complete: bool,
    errors: Vec<LoopError>,
}

struct FinalizeError {
    reason: String,
}
~~~

## 10. Turn 续推机制

Turn End 后，本轮出错或模型没有工具调用时，LoopEngine 调用一次 `ContinuationWaterfall`；本轮没有出错且有工具调用时，不调用它，直接进入下一 Turn；本轮出错且用量未知时不询问扩展，直接以失败结束。Waterfall 按注册顺序检查模块，首个返回 `is_continue = true` 的模块结束 Waterfall。Waterfall 的返回值直接决定是否进入下一 Turn，`continue_reason` 和 `source` 当前只写日志。

~~~text
Turn End Event
    ↓
Turn End Waterfall
    ↓
Turn Finalize
    ↓
归档 TurnReport
    ↓
本轮出错，或模型没有工具调用？
    ├── 是 → Continuation Waterfall
    │       ├── 模块 A 返回 is_continue = false，检查下一个模块
    │       └── 模块 B 返回 is_continue = true，结束 Waterfall
    │       ↓
    │   ContinuationResult
    └── 否 → 不调用 Continuation Waterfall，`is_continue` 视为真
    ↓
LoopEngine 检查续推次数、Abort、硬停止和运行限制
    ├── 允许继续 → 下一 Turn
    └── 不允许继续 → Loop End
~~~

### 10.1 Continuation Waterfall

~~~rust
#[async_trait]
trait ContinuationWaterfall: Send + Sync {
    async fn apply(
        &self,
        ctx: &mut LoopContext,
        report: &TurnReport,
        scope: &ContinuationScope,
    ) -> Result<ContinuationResult, ContinuationWaterfallError>;
}

struct ContinuationResult {
    is_continue: bool,
    continue_reason: Option<String>,
    source: Option<ModuleId>,
}
~~~

Waterfall 按优先级和稳定注册顺序串行执行。每个模块完成后，LoopEngine 才调用下一个模块。模块通过 `&mut LoopContext` 读取并修改当前 Loop 的事实和扩展数据，通过只读的 `TurnReport` 读取本轮结算结果。前一个模块提交的修改对后续模块立即可见，因此多个模块可以按顺序补充事实、准备信息和续推所需的上下文。

第一个返回 `is_continue = true` 的模块结束 Waterfall，后续模块不再调用。该模块在返回前对 `LoopContext` 的修改保留，并由 LoopEngine 根据 `ContinuationResult.is_continue` 决定是否开启下一 Turn。所有模块都返回 `is_continue = false` 时，Waterfall 返回 `is_continue = false`，并将 `continue_reason` 和 `source` 置为 `None`。

`continue_reason` 是模块提供的字符串原因，例如 `context_limit`。`source` 是返回续推结果的模块标识。两者由 LoopEngine 在 Turn End 后写入日志，当前不参与其他业务决策。

LoopEngine 在每次询问扩展之后向 `continuation_history` 追加一条记录，不论是否要求继续；没有宿主上下文、没有调用 Waterfall 的运行也写一条不继续的记录。续推 Waterfall 自身出错时没有形成决定，不写记录。

~~~rust
async fn run_continuation_waterfall(
    &self,
    ctx: &mut LoopContext,
    report: &TurnReport,
) -> Result<ContinuationResult, LoopError> {
    for waterfall in self.continuation_waterfalls.snapshot() {
        if self.control.should_stop(ctx.run_id()) {
            return Ok(ContinuationResult {
                is_continue: false,
                continue_reason: None,
                source: None,
            });
        }

        let result = waterfall
            .apply(ctx, report, &self.continuation_scope)
            .await?;
        if result.is_continue {
            return Ok(result);
        }
    }

    Ok(ContinuationResult {
        is_continue: false,
        continue_reason: None,
        source: None,
    })
}
~~~

任一已调用模块返回错误时，这次询问没有形成决定：LoopEngine 把该错误记录到 `LoopErrorState`，记一条续推阶段的错误，并按扩展不要求继续处理。错误发生前已经写入 `LoopContext` 的修改不会由 Waterfall 自动回滚。运行随后按本轮是否出错结束：本轮出错的以失败结束，本轮没有出错的以完成结束。需要保证原子性的模块应先在本地构造结果，确认成功后再写入 `LoopContext`。Waterfall 本身不直接改变 Loop 生命周期状态，状态迁移仍由 LoopEngine 根据结果执行。上下文压缩模块、模型错误恢复模块和工具结果模块都可以独立注册为 Waterfall 模块。

### 10.1.1 Waterfall 对 LoopContext 的修改边界

Continuation Waterfall 使用与 CodeAgentCore 串行 Waterfall 相同的执行模型。LoopEngine 在一次 Waterfall 调用期间持有 `LoopContext` 的唯一可变借用，每个模块依次获得该借用并在自己的异步执行完成后归还。模块之间不存在并发写入，也不需要为同一份 `LoopContext` 增加内部锁。

允许模块修改的内容包括当前 Turn 的准备信息、续推相关事实、扩展数据和由模块负责维护的统计字段。身份、`LoopControl` 的权威状态、错误归档入口、已经结算的历史 Turn 和运行限制不能被模块直接覆盖。模块应通过 LoopEngine 提供的受控方法追加错误、记录续推事实或更新受支持的扩展字段。

Waterfall 的串行修改规则如下：

1. 模块 A 的修改在模块 A 返回后对模块 B 可见。
2. 模块返回 `is_continue = true` 后立即短路，后续模块不会看到本次调用机会。
3. 模块返回错误时，已经提交到 `LoopContext` 的修改保留，这次询问按扩展不要求继续处理。
4. Waterfall 不负责决定生命周期状态，也不绕过 Abort、硬停止和运行限制检查。

### 10.2 Turn End 后的续推判定

~~~text
Finalize
    ↓
Turn End
    ↓
本轮出错，或模型没有工具调用？
    ├── 是 → Continuation Waterfall → ContinuationResult
    └── 否 → 不调用 Continuation Waterfall，`is_continue` 视为真
    ↓
检查 Abort 和硬停止
    ↓
检查 max_turns、max_tokens、max_continuations 等限制
    ↓
is_continue = true 且通过检查 → 开启下一 Turn
is_continue = false 或任一检查失败 → Loop End
~~~

Abort 和硬停止优先于 `is_continue = true`；结算失败只在本轮记录一个错误，是否继续仍由扩展决定。LoopEngine 在每次询问扩展之后写一条续推记录，再根据 `is_continue` 与运行限制决定是否开启下一 Turn；本轮没有出错且有工具调用时不询问扩展，也没有续推记录；扩展要求继续并附带追加输入时，先把追加输入写入会话，再开启下一 Turn。

## 11. Turn 调度伪代码

~~~rust
async fn run_turn(&self, ctx: &mut LoopContext) -> TurnReport {
    let turn = self.lifecycle.open_turn(ctx);
    ctx.current_turn = Some(TurnState::new(turn.id()));
    ctx.errors.current_turn.clear();

    let execution = async {
        self.lifecycle.start_turn(ctx, &turn).await?;

        let model_context = self.phase_executor
            .execute_context_assembly(ctx)
            .await?;
        ctx.current_turn_mut().record_model_context(model_context.clone());

        let model = self.phase_executor
            .execute_model_request(ctx, model_context)
            .await?;
        ctx.current_turn_mut().record_model_result(model.clone());

        let tools = self.phase_executor
            .execute_tool_execution(ctx, &model.tool_calls)
            .await?;
        ctx.current_turn_mut().record_tool_result(tools.clone());

        Ok::<TurnResult, LoopError>(TurnResult::Completed)
    }.await;

    let result = match execution {
        Ok(result) => result,
        Err(error) => classify_turn_error(error),
    };

    let finalize = match self.finalize.execute(ctx, &turn, &result).await {
        Ok(report) => report,
        Err(error) => {
            ctx.errors.record_finalize_error(&error);
            FinalizeReport {
                complete: false,
                errors: vec![LoopError::from_finalize_error(error)],
            }
        }
    };

    self.lifecycle.end_turn(ctx, &turn, &finalize).await;

    let state = ctx.current_turn.take().expect("current turn was opened");
    let report = TurnReport::from(state, result, finalize);
    ctx.turn_history.push(report.clone());
    report
}
~~~

如果 Model Request 因上下文超限失败，Tool Execution 不执行，但 Finalize 仍然执行。本轮出错或模型没有工具调用时（本轮出错且用量未知时不询问扩展，直接以失败结束），Continuation Waterfall 在 Turn End 后根据 TurnReport 返回 `ContinuationResult`，LoopEngine 根据 `is_continue` 决定是否再次执行 Context Assembly；要求继续并附带追加输入时，追加输入作为一条用户消息进入下一轮的请求。
