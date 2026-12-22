//! goal 的续推：一次 Run 结束后判断是否以新的输入开启下一次 Run。
//!
//! [`decide`] 是纯函数，按设计 4.2 节的判断表逐项判断。两个监听器把它接到 Runtime 的事件上：
//!
//! - [`GoalContinuationListener`] 监听续推询问（`agent-runtime/run.continuation`），核算这次 Run
//!   的用量，把判断的结果写进目标，并答复 Runtime；
//! - [`GoalTurnAccounting`] 监听 Loop 的生命周期事件（`agent-runtime/loop.lifecycle`），在每个 Turn
//!   结束后核算用量。
//!
//! goal 只使用 Runtime 的契约类型与事件；Runtime 不知道 goal 的存在。

use agent_runtime_contracts::execution_and_scheduling::{
    InputOrigin, LoopLimits, LoopOutcome, Prompt,
};
use agent_runtime_contracts::services::execution_and_scheduling::events::{
    LoopLifecycleWaterfall, RunContinuation, RunContinuationInput, RunContinuationWaterfall,
};
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopLifecycleHook, LoopLifecycleStage,
};
use context_management_contracts::SessionId;
use context_management_contracts::session::service::SessionService;
use cordis_plugin_sdk::{Listener, ListenerOptions, PluginRunContext, ResourceError};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Arc;

use crate::goal::accounting::{BudgetCheck, CIRCUIT_BREAKER_LIMIT, check_budget, tokens_of};
use crate::goal::evaluation::{
    EvalError, Evaluation, EvaluationFuture, GoalEvaluator, PauseDecision, PauseValidationFuture,
    PauseVerdict, apply_evaluation, apply_evaluation_failure, apply_pause_validation,
    circuit_broken,
};
use crate::goal::evidence;
use crate::goal::model_text::{ModelTextError, ModelTextStage};
use crate::goal::prompt::continuation_prompt;
use crate::goal::service::{
    CompletionDeclaration, GoalError, GoalService, Outcome, StatusAction,
};
use crate::goal::state::{Goal, GoalStatus, GoalTransition, Rejection, transition};

/// 续推决定里 `meta` 上标明生成这条输入的插件的键（设计 2.4 节、E3）。
///
/// Runtime 从续推决定的 `meta` 里读取这个键和 [`META_KIND_KEY`]，填写下一 Run 的输入来源；
/// 写入会话的消息也带上同样的两个键。
pub const META_PLUGIN_KEY: &str = "inputPlugin";

/// 续推决定里 `meta` 上标明输入类别的键。
pub const META_KIND_KEY: &str = "inputKind";

/// goal 的续推输入在 [`META_KIND_KEY`] 上的值。
pub const KIND_CONTINUATION: &str = "continuation";

/// goal 的续推输入在 [`META_PLUGIN_KEY`] 上的值。
const PLUGIN_VALUE: &str = "goal";

/// 对一次续推询问的判断结果。
///
/// [`Decision::Stop { goal: None }`] 表示不续推，目标不变。[`Decision::Stop { goal: Some }`] 表示
/// 不续推，并且目标要改成给出的那个版本。
#[derive(Clone, Debug, PartialEq)]
pub enum Decision {
    /// 不开启下一次 Run。
    Stop {
        /// 目标要改成的新版本；为空表示目标不变。
        goal: Option<Goal>,
    },
    /// 模型声明了完成，目标在等待评估：先评估，再决定续推还是停下。
    ///
    /// 判断表到这里把决定交给评估器（设计 4.2 节第 9 项、7.2 节）：评估通过则目标保持完成，
    /// 不续推；评估未通过则目标回到进行中，继续后面的判断；评估判定阻塞则目标转为暂停。评估
    /// 本身不在这个纯函数里进行，由续推监听器调用评估器完成。
    NeedsEvaluation,
    /// 以这条输入开启下一次 Run。
    Continue {
        /// 开启下一次 Run 的输入正文。
        prompt: String,
        /// 随这条输入交给 Runtime 的标记。
        meta: BTreeMap<String, Value>,
        /// 下一 Run 的限额。
        limits: LoopLimits,
    },
}

/// 续推判断之后、评估之前的结论，以及让目标停下所要做的操作。
///
/// [`judge`] 得出它，[`decide_on_usage`] 把它换算成返回给调用方的决定；监听器把它直接用于写入
/// 目标和答复 Runtime。两者因此不会对同一次询问得出不同的结论。
///
/// 让目标停下所要做的操作是 [`StatusAction`]，也就是 [`GoalService::apply`] 能接受的那几种状态
/// 变化：判断表只会让现有的目标改成另一个状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// 不续推，目标不变。
    Stop,
    /// 不续推，对目标执行给出的状态变化。
    StopWith(StatusAction),
    /// 模型声明了完成，目标在等待评估：先评估。
    NeedsEvaluation,
    /// 续推。
    Continue,
}

/// 判断是否续推。
///
/// 判断按固定的顺序进行，任何一步得出结论就返回（设计 4.2 节、D-23）：
///
/// | 顺序 | 条件 | 返回 |
/// |---|---|---|
/// | 1 | 本会话是子代理会话 | 不续推，目标不变 |
/// | 2 | 本会话没有目标 | 不续推，目标不变 |
/// | 3 | 这次 Run 的输入是插件生成的，而本进程没有激活过这个目标 | 不续推，目标不变 |
/// | 4 | 目标已是 `complete`，但这次 Run 没有匹配的完成声明 | 不续推，目标不变 |
/// | 5 | 询问期间用户按了中断 | 不续推，目标转为 `paused` |
/// | 6 | 这次 Run 结束前收到过中止请求 | 不续推，目标转为 `paused` |
/// | 7 | 这次 Run 没有正常结束 | 不续推，目标转为 `paused` |
/// | 8 | 模型在这次 Run 里声明了完成（目标状态是 `complete`） | [`Decision::NeedsEvaluation`]：先评估 |
/// | 9 | 目标不是进行中 | 不续推，目标不变 |
/// | 10 | 加上这次 Run 的用量后预算已用完 | 不续推，目标转为 `budget_limited` |
/// | 11 | 连续空转达到上限 | 不续推，目标转为 `paused` |
/// | 12 | 其余 | 续推 |
///
/// # 评估之后的判断
///
/// 第 8 步把决定交给评估器，由续推监听器完成（见 [`GoalContinuationListener`]）。评估未通过时
/// 目标回到进行中，之后的判断不在本函数里，按这个顺序进行：
///
/// 1. 预算和连续空转（[`judge_active`]，即上面第 9、10 步）；
/// 2. 连续拒绝或连续评估失败达到上限（`circuit_broken`）：不续推，目标转为 `paused`；
/// 3. 其余情况续推，续推消息带上这次评估的理由。
///
/// 预算排在熔断之前，与上面一致：预算触顶时目标转的是 `budget_limited`。
///
/// # 本轮没有实现的一项
///
/// 设计 4.2 节的第 11 项（无人值守会话的轮数上限）本轮不实现：无人值守模式的入口本轮不接线
/// （设计 1.3 节 N3），这类会话目前与交互式会话无法区分（设计 8.2.5 节）。因此这里不判断
/// 剩余轮数，续推时的限额恒为默认值。
///
/// # 三个约定
///
/// - 第 10 步把这次 Run 的用量加到目标的已用 token 上再判断。调用方传入的目标应当**还没有**包含
///   这次 Run 的用量，否则会被加两次。
/// - 第 11 步读的是目标上的连续空转轮数。它只在进程内保留（不持久化），由监听器在每次续推时
///   更新，进程重启或插件重新挂载后从 0 重新计数。
/// - 第 3 步读的是“本进程是否激活过这个目标”的标记。续推监听器在回答用户来源的询问之前先把它
///   置位（设计 5.6.2 节）；本函数仍然只按传入的值判断。
pub fn decide(input: &RunContinuationInput, goal: Option<Goal>, activated: bool) -> Decision {
    decide_with_completion(input, goal, activated, false)
}

/// [`decide`] 的完整形态：额外声明这次 Run 里模型是否成功声明了完成。
///
/// `completion_declared` 只有在目标也处于 `complete` 且与声明对应时才会让判断进入评估。它为
/// `false` 时，历史上已经完成的目标按“不续推、目标不变”处理，不会被中断或失败改成暂停。
pub fn decide_with_completion(
    input: &RunContinuationInput,
    goal: Option<Goal>,
    activated: bool,
    completion_declared: bool,
) -> Decision {
    decide_on_usage(
        input,
        goal,
        activated,
        tokens_of(&input.report.usage),
        completion_declared,
    )
}

/// [`decide`] 的另一种形态：由调用方给出这次 Run 的用量里属于当前目标的 token 数。
///
/// [`decide`] 按“这次 Run 的用量全部属于当前目标”计算，这在绝大多数情况下成立。目标在这次 Run
/// 进行期间被替换时不成立：报告里的总用量有一部分记在被替换的目标上。续推监听器用
/// [`split_run_usage`] 把那一部分分出去，再把剩下的交给本函数。
pub(crate) fn decide_on_usage(
    input: &RunContinuationInput,
    goal: Option<Goal>,
    activated: bool,
    run_tokens: u64,
    completion_declared: bool,
) -> Decision {
    let verdict = judge(input, goal.as_ref(), activated, run_tokens, completion_declared);
    match verdict {
        Verdict::Stop => Decision::Stop { goal: None },
        Verdict::NeedsEvaluation => Decision::NeedsEvaluation,
        Verdict::StopWith(action) => {
            let current = goal.expect("the verdict to stop with a change requires a goal");
            // 返回的目标带上这次 Run 的用量：它与判断时所依据的是同一个版本。
            let current = with_run_usage(current, run_tokens);
            match transition(Some(&current), action.action()) {
                // 操作对当前状态不成立：不改动目标，按“目标不变”停下。
                GoalTransition::Applied(next) => Decision::Stop { goal: next },
                GoalTransition::Rejected(_) => Decision::Stop { goal: None },
            }
        }
        Verdict::Continue => {
            let goal = goal.expect("the verdict to continue requires a goal");
            // 续推消息里的已用 token 同样包含这次 Run 的用量。
            let goal = with_run_usage(goal, run_tokens);
            let latest_reason = goal
                .latest_evaluation
                .as_ref()
                .map(|evaluation| evaluation.reason.as_str());
            Decision::Continue {
                prompt: continuation_prompt(&goal, latest_reason),
                meta: continuation_meta(),
                limits: LoopLimits::default(),
            }
        }
    }
}

/// 把这次 Run 的用量加到目标的已用 token 上，其余字段不变。
///
/// 只改内存里的这个副本：目标的写入由业务接口负责，它从元数据读取最新的版本再累加。
fn with_run_usage(mut goal: Goal, run_tokens: u64) -> Goal {
    goal.tokens_used = goal.tokens_used.saturating_add(run_tokens);
    goal
}

/// 把目标当前的已用 token 拆成两部分：这次 Run 之前的用量，和这次 Run 的用量里属于当前目标的
/// 部分。返回（之前的用量，这次 Run 属于当前目标的用量）。
///
/// `counted` 是这次 Run 已经按 Turn 累加的 token 数，`reported` 是报告里这次 Run 的总用量。
///
/// 按 Turn 累加的记录属于会话，不属于某一个目标（见 [`GoalService::run_tokens`]）。目标在这次
/// Run 进行期间被替换时，记录里有一部分记在被替换的目标上，当前目标的已用 token 里没有它。
/// 被替换后写入的目标从 0 开始，它的已用 token 都来自这次 Run；所以“记录超过目标自己的已用
/// token”说明这次 Run 期间目标被替换过，目标在这次 Run 之前没有用量。两种情况合在一起：
///
/// - 取“记录”与“目标自己的已用 token”的较小值，作为这次 Run 已经记在当前目标上的用量；目标
///   的已用 token 减去它，是这次 Run 之前的用量；
/// - 报告的总用量比记录多出来的部分还没有累加过，它发生在询问之前，属于当前目标。把它加上，
///   就是这次 Run 的用量里属于当前目标的部分。
///
/// 目标在这次 Run 期间没有被替换时，两部分分别是“目标原有的用量”和“报告里的总用量”。
pub fn split_run_usage(goal_tokens: u64, counted: u64, reported: u64) -> (u64, u64) {
    let counted_on_goal = counted.min(goal_tokens);
    let before_run = goal_tokens - counted_on_goal;
    let run_tokens = counted_on_goal.saturating_add(reported.saturating_sub(counted));
    (before_run, run_tokens)
}

/// 按判断表得出结论。顺序和每一步的条件见 [`decide`]。
///
/// `run_tokens` 是这次 Run 的用量里属于当前目标的 token 数（见 [`split_run_usage`]）：传入的
/// 目标还没有包含这部分用量，判断表自己把它加上。
pub(crate) fn judge(
    input: &RunContinuationInput,
    goal: Option<&Goal>,
    activated: bool,
    run_tokens: u64,
    completion_declared: bool,
) -> Verdict {
    // 1. 子代理会话不续推，也不改动目标。
    if input.agent_context.parent_agent_id.is_some() {
        return Verdict::Stop;
    }
    // 2. 没有目标。
    let Some(goal) = goal else {
        return Verdict::Stop;
    };
    // 3. 重启后的保护：插件生成的输入不能自己激活目标（设计 5.6.2 节）。
    if !activated && matches!(input.input_origin, InputOrigin::System { .. }) {
        return Verdict::Stop;
    }
    // 4. 历史上已经完成的目标是惰性的：这次 Run 里没有新的完成声明时，不评估、不续推、不改
    //    状态。它必须排在中断和失败之前，否则一次普通 Run 的失败会把历史完成误改成暂停。
    if goal.status == GoalStatus::Complete && !completion_declared {
        return Verdict::Stop;
    }
    // 5、6. 用户中断：询问期间按了中断，或这次 Run 结束前收到过中止请求。
    if input.cancellation.is_cancelled() || input.abort_requested {
        return Verdict::StopWith(StatusAction::Interrupted);
    }
    // 7. 这次 Run 没有正常结束（设计 4.2.4 节、D-47）。
    if input.report.outcome != LoopOutcome::Completed {
        return Verdict::StopWith(StatusAction::RunFailedOrStopped);
    }
    // 8. 模型在这次 Run 里声明了完成，目标在等待评估（设计 4.2.2 节、7.2.1 节）：把决定交给
    //    评估器。被用户中断的 Run 在第 5 到 7 步已经停下，不会走到这里。
    if goal.status == GoalStatus::Complete {
        return Verdict::NeedsEvaluation;
    }
    // 9. 目标不是进行中。
    if goal.status != GoalStatus::Active {
        return Verdict::Stop;
    }
    judge_active(input, goal, run_tokens)
}

/// 对一个进行中的目标判断是否续推：判断表的第 9、10 步。
///
/// 续推监听器在评估之后也调用它。评估未通过时目标回到进行中，判断从预算处继续（设计 4.2 节的
/// 第 9 步）：评估之前不知道目标会回到进行中，所以预算和熔断留到评估之后再判断。
///
/// `goal` 是进行中的目标，还没有包含这次 Run 属于当前目标的用量。
pub(crate) fn judge_active(input: &RunContinuationInput, goal: &Goal, run_tokens: u64) -> Verdict {
    debug_assert_eq!(goal.status, GoalStatus::Active);
    // 9. 加上这次 Run 的用量后判断预算。
    let tokens_used = goal.tokens_used.saturating_add(run_tokens);
    if budget_reached(tokens_used, goal.token_budget) {
        return Verdict::StopWith(StatusAction::BudgetReached);
    }
    // 10. 熔断：连续空转达到上限。这一轮没有任何工具调用，算空转（设计 7.5.1 节）。模型没有声明
    //     完成的轮次，以及评估未通过（模型声明了完成、被评估拒绝）之后回到进行中的轮次，都算
    //     （设计 7.5 节）。连续拒绝和连续评估失败只在评估之后才可能达到上限，由续推监听器在评估
    //     之后用 `circuit_broken` 判断。
    if next_idle_rounds_value(goal.idle_rounds, input.report.usage.tool_calls)
        >= CIRCUIT_BREAKER_LIMIT
    {
        return Verdict::StopWith(StatusAction::CircuitBroken);
    }
    // 11. 其余情况续推。
    Verdict::Continue
}

/// 这次 Run 的完成声明是否对应当前目标。
///
/// 目标标识必须相同；版本号允许当前值不小于声明时的值，因为 Run 结算前的用量校正可能再次
/// 写入目标并增加版本号。目标已经不处于 `complete` 时，声明对当前状态不再成立。
fn completion_matches(goal: &Goal, declaration: &CompletionDeclaration) -> bool {
    goal.goal_id == declaration.goal_id
        && goal.revision >= declaration.revision
        && goal.status == GoalStatus::Complete
}

/// 累计用量是否已经达到预算。没有预算时恒为否。
fn budget_reached(tokens_used: u64, token_budget: Option<u64>) -> bool {
    token_budget.is_some_and(|budget| tokens_used >= budget)
}

/// 下一轮的连续空转轮数：这一轮有工具调用时清零，没有时加一。
///
/// 计数只累加到熔断上限。
pub(crate) fn next_idle_rounds_value(idle_rounds: u32, tool_calls: u32) -> u32 {
    if tool_calls == 0 {
        idle_rounds.saturating_add(1).min(CIRCUIT_BREAKER_LIMIT)
    } else {
        0
    }
}

/// 续推决定里的 `meta`：只有标明来源的两个键。
pub(crate) fn continuation_meta() -> BTreeMap<String, Value> {
    let mut meta = BTreeMap::new();
    meta.insert(
        META_PLUGIN_KEY.to_owned(),
        Value::String(PLUGIN_VALUE.to_owned()),
    );
    meta.insert(
        META_KIND_KEY.to_owned(),
        Value::String(KIND_CONTINUATION.to_owned()),
    );
    meta
}

// ---------------------------------------------------------------------------
// 监听器
// ---------------------------------------------------------------------------

/// 日志 target。
use crate::LOG_TARGET;

/// 没有配置评估器时使用的评估器：每次调用都报告模型服务不可用。
///
/// 这样声明的完成按“评估失败”处理，模型请求的暂停按“不允许暂停”处理，与配置了评估器但模型服务
/// 不在位时的结果相同（设计 7.2.5 节、7.3.3 节）。插件的装配在没有模型服务时也照常构造评估器，
/// 那时不需要它；它用于只构造了 [`GoalContinuationListener::new`] 的调用方。
struct NoEvaluator;

/// 没有配置评估器：模型服务在查找阶段就不可用。
fn unavailable<T>() -> Result<T, crate::goal::evaluation::EvalError> {
    Err(crate::goal::evaluation::EvalError::Model(
        ModelTextError::Unavailable {
            stage: ModelTextStage::Lookup,
        },
    ))
}

impl GoalEvaluator for NoEvaluator {
    fn evaluate<'a>(
        &'a self,
        _session: &'a SessionId,
        _objective: &'a str,
        _evidence: &'a str,
        _cancel: core_contracts::CancellationToken,
    ) -> EvaluationFuture<'a> {
        Box::pin(async move { unavailable() })
    }

    fn validate_pause<'a>(
        &'a self,
        _session: &'a SessionId,
        _objective: &'a str,
        _evidence: &'a str,
        _reason: &'a str,
        _stage_boundary_pause: bool,
        _cancel: core_contracts::CancellationToken,
    ) -> PauseValidationFuture<'a> {
        Box::pin(async move { unavailable() })
    }
}

/// `LoopPayload.extras` 里约定给轮间通知使用的键（设计 2.7 节、E6）。
///
/// 监听器把一条要在下一个 Turn 开始前写入会话的消息正文放在这个键下，Loop 取走后写入会话。
///
/// # 与 Runtime 的约定
///
/// 这个键名必须与 Runtime 的 Loop 读取的键名相同。Loop 的常量在 Runtime 插件的 crate 里
/// （`codeagent_plugin_agent_runtime::v2::loop_runtime::LOOP_NOTICE_EXTRAS_KEY`）；goal 不能依赖
/// 那个 crate（插件之间不互相依赖），所以在这里写下同一个值。两处必须一起修改。
pub const LOOP_NOTICE_EXTRAS_KEY: &str = "loop.notice";

/// 预算用完时写给模型的通知（设计 6.4.2 节、规格 UC-GL-02）。
///
/// 预算用完时不停止 Run：这条通知在下一个 Turn 开始前写入会话，模型回复一次之后 Run 自然结束。
pub const BUDGET_NOTICE: &str = "本次目标的 token 预算已经用完。不要再开始新的实质工作。预算用完不代表目标已经完成：请如实汇报哪些内容已经验证、哪些还没有验证，以及目前遇到的阻塞。";

/// 把 [`GoalTurnAccounting`] 挂到 `agent-runtime/loop.lifecycle` 上。
///
/// 生命周期事件是 waterfall：监听器处理完后把事件交给下游，并把下游的结果原样返回。
/// 登记失败时返回错误，插件因此不会以不完整的状态激活。
pub fn mount_turn_accounting(
    context: &PluginRunContext,
    accounting: Arc<GoalTurnAccounting>,
) -> Result<(), ResourceError> {
    context
        .on(
            Listener::<LoopLifecycleWaterfall>::around(move |_ctx, hook, next| {
                let accounting = Arc::clone(&accounting);
                Box::pin(async move {
                    let hook = accounting.account(hook).await;
                    next.run(hook).await
                })
            })
            .options(ListenerOptions::global()),
        )
        .map(|_| ())
}

/// 把 [`GoalContinuationListener`] 挂到 `agent-runtime/run.continuation` 上。
///
/// 续推询问只取第一个给出决定的监听器：这个监听器给出决定之后不再把询问交给下游。
///
/// 登记失败时返回错误，插件因此不会以不完整的状态激活。
pub fn mount_continuation(
    context: &PluginRunContext,
    listener: Arc<GoalContinuationListener>,
) -> Result<(), ResourceError> {
    context
        .on(
            Listener::<RunContinuationWaterfall>::around(move |_ctx, input, _next| {
                let listener = Arc::clone(&listener);
                Box::pin(async move { Ok(listener.answer(&input).await) })
            })
            .options(ListenerOptions::global()),
        )
        .map(|_| ())
}

/// 在每个 Turn 结束后核算用量的监听器。
///
/// 它挂在 `agent-runtime/loop.lifecycle` 上，只在 `AfterTurnEnd` 阶段工作：把这个 Turn 的用量
/// 累加到目标上。核算之后（设计 6.3 节）：
///
/// - 用量低于预算的 80%：什么都不做；
/// - 达到 80%：记一条日志，只含会话标识和用量占预算的比例。不改目标、不设通知、不调用模型；
/// - 达到 100%：目标转为 `budget_limited` 并立即写入，同时请求 Loop 在下一个 Turn 开始前
///   写入 [`BUDGET_NOTICE`]。
///
/// 任何一步出错都照常把事件交给下游，不影响 Loop。
pub struct GoalTurnAccounting {
    service: Arc<GoalService>,
}

impl GoalTurnAccounting {
    /// 用 goal 的业务接口构造。
    pub fn new(service: Arc<GoalService>) -> Self {
        Self { service }
    }

    /// 处理一次生命周期事件，返回处理之后交给下游的事件。
    ///
    /// 事件只在需要请求 Loop 写入通知时才有改动：改动在 `payload.extras` 里。
    pub async fn account(&self, mut hook: LoopLifecycleHook) -> LoopLifecycleHook {
        // 不是 Turn 结束，或者这次事件没有带来这一轮的用量：与用量核算无关。
        if hook.stage != LoopLifecycleStage::AfterTurnEnd || hook.turn_usage.is_none() {
            return hook;
        }
        let session = &hook.session_id;
        let added = tokens_of(hook.turn_usage.as_ref().expect("checked above"));
        // 先确认会话里有目标，再取时长。取时长会为这个会话建立一条进程内记录，而每个有过 Turn
        // 的会话都会走到这里，其中大部分从未使用过 goal（包括全部子代理会话）：它们不需要这条
        // 记录。读不出来时下面 `add_usage` 会再次读取并报告失败，所以这里不区分原因。
        let has_goal = matches!(self.service.get(session).await, Ok(Some(_)));
        // 这一段的时长由业务接口按它记录的上一次核算时刻计算。它必须先于 `add_usage`：顺序反了
        // 的话，这段时长会被算到下一次核算里。
        let elapsed = if has_goal {
            self.service.take_billable_seconds(session)
        } else {
            0
        };
        match self
            .service
            .add_usage(session, added, elapsed, Some(&hook.run_id))
            .await
        {
            Ok(Some(goal)) => {
                // 判断是否刚刚跨过告警线所依据的是核算之前的用量。
                let before = goal.tokens_used.saturating_sub(added);
                self.note_budget(session, before, &goal);
                if goal.status == GoalStatus::BudgetLimited {
                    hook.payload
                        .extras
                        .insert(LOOP_NOTICE_EXTRAS_KEY.to_owned(), BUDGET_NOTICE.to_owned());
                }
            }
            // 没有目标：这次 Loop 不属于任何目标。
            Ok(None) => {}
            Err(error) => {
                agent_telemetry::event!(
                    Warn,
                    "goal usage could not be accounted",
                    session_id = session.as_str(),
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = session.as_str(),
                    error = ?error,
                    "goal usage could not be accounted"
                )
            },
        }
        hook
    }

    /// 用量刚刚达到预算的 80% 时记一条日志。
    ///
    /// 只在跨过 80% 的那一次记录：之后每个 Turn 结束时用量都在 80% 以上，逐次记录会刷屏。
    fn note_budget(&self, session: &SessionId, tokens_before: u64, goal: &Goal) {
        let budget = goal.token_budget;
        if check_budget(tokens_before, budget) == BudgetCheck::Below
            && check_budget(goal.tokens_used, budget) == BudgetCheck::Warning
        {
            agent_telemetry::event!(
                Info,
                "goal token budget is nearly used up",
                session_id = session.as_str(),
            );
            tracing::info!(
                target: LOG_TARGET,
                session_id = session.as_str(),
                budget_used_percent = percent_used(goal.tokens_used, budget),
                "goal token budget is nearly used up"
            );
        }
    }
}

/// 已用 token 占预算的百分比（整数，最高 100）。没有预算时为 0。
fn percent_used(tokens_used: u64, token_budget: Option<u64>) -> u64 {
    let Some(budget) = token_budget.filter(|budget| *budget > 0) else {
        return 0;
    };
    // 两个数同时右移，避免乘以 100 时溢出。
    let bits = tokens_used.max(budget).leading_zeros();
    let shift = (64 - bits).saturating_sub(54);
    ((tokens_used >> shift) * 100 / (budget >> shift)).min(100)
}

/// 回答续推询问的监听器。
///
/// 它挂在 `agent-runtime/run.continuation` 上，依次做这几件事：
///
/// 1. 读取目标。模型在这次 Run 里请求了暂停时，先验证这次暂停（[`GoalContinuationListener::validate_pause`]）；
/// 2. 按判断表得出结论（[`judge`]）；
/// 3. 用这次 Run 的总用量校正按 Turn 累加的结果（设计 6.2 节）；
/// 4. 结论是需要评估时，评估模型声明的完成（[`GoalContinuationListener::evaluate`]）；
/// 5. 结论是续推时，更新连续空转的轮数并返回续推的输入；否则把目标的状态改动写入，返回
///    `Stop`。
///
/// 写入失败时不重试，返回 `Stop`（设计 5.4.3 节、5.4.4 节）：目标被别的写入方改过时，下一次
/// 询问按新的目标状态重新判断；写入被拒绝或会话已关闭时，不续推是安全的结果。
pub struct GoalContinuationListener {
    service: Arc<GoalService>,
    /// 评估模型声明的完成、验证模型请求的暂停。
    evaluator: Arc<dyn GoalEvaluator>,
    /// 读取这次 Run 的会话消息，用来构造证据。为空时没有证据。
    session: Option<Arc<SessionService>>,
}

impl GoalContinuationListener {
    /// 用 goal 的业务接口构造。
    ///
    /// 这样构造的监听器没有评估器，也读不到会话消息：声明的完成按评估失败处理，模型请求的暂停
    /// 不被允许。需要评估时用 [`Self::with_evaluator`] 和 [`Self::with_session`] 补上。
    pub fn new(service: Arc<GoalService>) -> Self {
        Self {
            service,
            evaluator: Arc::new(NoEvaluator),
            session: None,
        }
    }

    /// 指定评估器：评估模型声明的完成，验证模型请求的暂停。
    pub fn with_evaluator(mut self, evaluator: Arc<dyn GoalEvaluator>) -> Self {
        self.evaluator = evaluator;
        self
    }

    /// 指定会话服务：监听器从它读取这次 Run 的消息来构造证据。
    ///
    /// 不指定时证据为空：评估器仍然被调用（设计 7.2.1 节没有把“没有证据”列为不评估的条件），
    /// 模型请求的暂停不被允许（设计 7.3.3 节）。
    pub fn with_session(mut self, session: Arc<SessionService>) -> Self {
        self.session = Some(session);
        self
    }

    /// 回答一次续推询问。
    pub async fn answer(&self, input: &RunContinuationInput) -> RunContinuation {
        let decided = self.judge_and_write(input).await;
        // 这次询问处理完了：Run 结算时的校正以这次询问为准，之后的累加不再算到这次 Run 上。
        self.service
            .note_run_ended(&input.session_id, &input.run_id);
        decided
    }

    /// 判断并写入，不做询问结束后的收尾。
    async fn judge_and_write(&self, input: &RunContinuationInput) -> RunContinuation {
        let session = &input.session_id;
        // 子代理会话不续推，也不需要读取目标。
        if input.agent_context.parent_agent_id.is_some() {
            return RunContinuation::Stop;
        }

        let goal = match self.read_goal(session).await {
            Some(goal) => goal,
            None => return RunContinuation::Stop,
        };
        // 这次 Run 由用户的输入触发：把目标标记为“本进程激活过”（设计 5.6.2 节）。之后的续推
        // 询问据此放行插件生成的输入，重启后用户一旦继续对话，goal 循环就自动恢复。放在读到目标
        // 之后：没有目标的会话不留下激活标记（标记在进程内表里新建一条记录）。它不改变这一次
        // 询问的判断——重启保护只拦系统来源的输入（[`judge`] 的第 3 步）。
        if input.input_origin == InputOrigin::User {
            self.service.mark_activated(session);
        }
        // 模型在这次 Run 里请求了暂停：先验证这次暂停，再按验证之后的状态判断。
        self.validate_pause(session, input, &goal).await;

        let goal = match self.read_goal(session).await {
            Some(goal) => goal,
            None => return RunContinuation::Stop,
        };
        // 读取即清除：这次完成声明只属于这次 Run。没有声明时，历史 `complete` 目标保持惰性。
        let completion_declared = self
            .service
            .completion_declared_in_run(session)
            .is_some_and(|declaration| completion_matches(&goal, &declaration));
        let reported = tokens_of(&input.report.usage);
        // 判断所依据的目标不包含这次 Run 属于当前目标的用量：判断表自己会把它加上。
        let counted = self.service.run_tokens(session, &input.run_id);
        let (before_run, run_tokens) = split_run_usage(goal.tokens_used, counted, reported);
        let mut before = goal.clone();
        before.tokens_used = before_run;
        let verdict = judge(
            input,
            Some(&before),
            self.service.is_activated(session),
            run_tokens,
            completion_declared,
        );

        // Run 结算时的用量校正（设计 6.2 节）：按 Turn 累加的结果应当等于这次 Run 的总用量。
        // 监听器漏掉了某个 Turn 时累加值偏小，这里用总用量补上差值。时长已经在每个 Turn 结束时
        // 算过，这里只补 token。
        let reconciled = reported > counted
            && !matches!(
                self.service
                    .add_usage(session, reported - counted, 0, Some(&input.run_id))
                    .await,
                Ok(Some(_))
            );
        if reconciled {
            agent_telemetry::event!(
                Warn,
                "goal usage could not be reconciled",
                session_id = session.as_str(),
            );
            tracing::warn!(
                target: LOG_TARGET,
                session_id = session.as_str(),
                "goal usage could not be reconciled"
            );
            return RunContinuation::Stop;
        }
        // 校正之后重新读取：这次写入可能让目标的版本号加一。续推消息里的已用 token 要包含
        // 这次 Run 属于当前目标的用量，而判断与续推消息生成都自己会把它加上，所以这里传给
        // 它们的仍是不含这部分用量的目标，只是版本号取校正之后的。校正之后，这次 Run 属于
        // 当前目标的用量已经全部累加：它就是 `run_tokens`，不多也不少。
        let Some(current) = self.service.get(session).await.ok().flatten() else {
            return RunContinuation::Stop;
        };
        match verdict {
            Verdict::Stop => RunContinuation::Stop,
            Verdict::NeedsEvaluation => self.evaluate(session, input, &current, run_tokens).await,
            Verdict::StopWith(action) => self.stop_with(session, action).await,
            Verdict::Continue => {
                let mut before = current.clone();
                before.tokens_used = current.tokens_used.saturating_sub(run_tokens);
                self.continue_with(session, input, &before, run_tokens)
                    .await
            }
        }
    }

    /// 读取会话的当前目标。读不出来或没有目标时记一条日志（仅在读不出来时）并返回 `None`。
    async fn read_goal(&self, session: &SessionId) -> Option<Goal> {
        match self.service.get(session).await {
            Ok(goal) => goal,
            Err(error) => {
                agent_telemetry::event!(
                    Warn,
                    "goal could not be read for continuation",
                    session_id = session.as_str(),
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = session.as_str(),
                    error = ?error,
                    "goal could not be read for continuation"
                );
                None
            }
        }
    }

    /// 验证模型在这次 Run 里请求的暂停（设计 7.3 节）。
    ///
    /// 模型调用 `update_goal(paused)` 时目标已经立即写成 `paused`。这里判断这次暂停是否合理：
    /// 合理则保持暂停，不合理则让目标回到进行中，续推消息带上验证器的理由。
    ///
    /// 只有“这次 Run 里模型请求了暂停”记录存在、目标确实处于暂停时才进行。记录读取即清除，所以
    /// 同一次暂停请求只验证一次；进程重启后记录不存在，旧的暂停不会被重复验证。
    ///
    /// 以下情况直接判为“不允许暂停”，不调用模型（设计 7.3.3 节）：这次 Run 没有正常结束或询问
    /// 期间用户按了中断、没有证据。目标处于暂停是这次 Run 正常结束的前提下才会有的状态，所以
    /// 被中断的 Run 里留下的暂停请求不在这里处理：目标保持暂停，由判断表按中断处理。
    ///
    /// 写入失败时不重试：目标保持暂停，续推判断按它当前的状态进行。
    async fn validate_pause(&self, session: &SessionId, input: &RunContinuationInput, goal: &Goal) {
        // 这次询问处理完了，不管下面是否验证，这条记录都不再使用。
        let Some(reason) = self.service.pause_requested_in_run(session) else {
            return;
        };
        if goal.status != GoalStatus::Paused {
            // 暂停之后目标又被改过（例如用户恢复了它）：验证结论不覆盖新的状态。
            return;
        }
        if input.cancellation.is_cancelled()
            || input.abort_requested
            || input.report.outcome != LoopOutcome::Completed
        {
            // 被中断的 Run 不验证（设计 7.3.3 节）。目标保持暂停，接下来由判断表按中断处理。
            return;
        }
        // 没有证据时直接判为不允许暂停，不调用验证器（设计 7.3.3 节）。
        let evidence = self.evidence(session, input.first_message_id.as_deref());
        let decided = if evidence.trim().is_empty() {
            PauseDecision {
                verdict: PauseVerdict::Continue,
                reason: String::new(),
            }
        } else {
            let stage_boundary_pause = goal
                .checkpoint_policy
                .as_ref()
                .is_some_and(|policy| policy.stage_boundary_pause);
            self.evaluator
                .validate_pause(
                    session,
                    &goal.objective,
                    &evidence,
                    &reason,
                    stage_boundary_pause,
                    input.cancellation.clone(),
                )
                .await
                // 验证器调用失败按“不允许暂停”处理（设计 7.1 节）。`ModelGoalEvaluator` 自己已经
                // 这样处理；这里兜住其他实现返回的错误。
                .unwrap_or(PauseDecision {
                    verdict: PauseVerdict::Continue,
                    reason: String::new(),
                })
        };
        // 询问期间用户按了中断：目标保持暂停，不再改动它。
        if input.cancellation.is_cancelled() {
            return;
        }
        // 写入失败时不重试（与评估结论的写入不同）。失败有两种原因：版本号不一致——验证期间
        // 用户恢复或重新提交了目标；存储拒绝写入或会话已关闭。两种情况下结论丢失的后果都只是
        // 这次暂停验证没有记下结果——目标保持用户留下的状态或保持暂停，不会被误报为已达成。
        if let Err(error) = self
            .service
            .record(session, goal.revision, |goal, now_ms| {
                apply_pause_validation(goal, &decided, now_ms)
            })
            .await
        {
            agent_telemetry::event!(
                Warn,
                "goal pause validation could not be recorded",
                session_id = session.as_str(),
            );
            tracing::warn!(
                target: LOG_TARGET,
                session_id = session.as_str(),
                error = ?error,
                "goal pause validation could not be recorded"
            );
        }
    }

    /// 评估模型声明的完成，按评估的结果决定续推还是停下（设计 7.2 节）。
    ///
    /// `current` 是校正用量之后的目标，处于 `complete`（模型声明了完成），它的已用 token 包含
    /// 这次 Run 的用量。`run_tokens` 是这次 Run 的用量里属于当前目标的 token 数。
    ///
    /// 评估的结果（设计 5.3 节、7.2.3 节、7.2.5 节）：
    ///
    /// | 评估 | 目标 | 续推 |
    /// |---|---|---|
    /// | 通过 | 保持 `complete` | 否 |
    /// | 判定阻塞 | 转 `paused` | 否 |
    /// | 未通过 | 回到 `active`，连续拒绝加一 | 继续判断预算和熔断，都不成立则续推 |
    /// | 评估失败 | 回到 `active`，连续评估失败加一 | 同上 |
    ///
    /// 评估进行期间用户按了中断时，目标转为 `paused`，不续推（设计 4.4.1 节）：声明完成的目标不能
    /// 留在 `complete`，而这次声明没有得到评估。
    async fn evaluate(
        &self,
        session: &SessionId,
        input: &RunContinuationInput,
        current: &Goal,
        run_tokens: u64,
    ) -> RunContinuation {
        if input.cancellation.is_cancelled() {
            return self.stop_with(session, StatusAction::Interrupted).await;
        }
        let evidence = self.evidence(session, input.first_message_id.as_deref());
        let evaluated = self
            .evaluator
            .evaluate(
                session,
                &current.objective,
                &evidence,
                input.cancellation.clone(),
            )
            .await;
        // 评估进行期间用户按了中断：不论评估有没有得出结论，都不采用它。
        if input.cancellation.is_cancelled() {
            return self.stop_with(session, StatusAction::Interrupted).await;
        }
        // 评估所依据的目标：它的已用 token 包含这次 Run 的用量，与写入时读到的目标一致。
        let recorded = self
            .service
            .record(session, current.revision, |goal, now_ms| match &evaluated {
                Ok(evaluation) => apply_evaluation(goal, evaluation, now_ms),
                Err(_) => apply_evaluation_failure(goal, now_ms),
            })
            .await;
        // 版本号不一致：评估期间（最长 60 秒）用户做过一次目标操作，版本号变了。评估所依据的
        // 证据没有变，所以重新读取目标，它仍是 `complete` 时按新的版本号再写一次结论。不重试的
        // 话结论被丢弃，目标停在声明时的 `complete`，对外显示“已达成”，而这次声明并没有被评估
        // 通过。只重试一次。
        let recorded = match recorded {
            Err(GoalError::Rejected(Rejection::Stale)) => {
                self.record_evaluation_again(session, &evaluated).await
            }
            other => other,
        };
        let goal = match recorded {
            // 结论对目标不成立：评估期间目标的状态已经不是 `complete`（例如用户暂停了它）。评估
            // 结论不覆盖它当前的状态。
            Ok(Outcome::Unchanged) => return RunContinuation::Stop,
            Ok(Outcome::Written(goal)) => goal,
            // 目标被别的写入方改过，或者写入失败：本次变更没有生效，不续推。
            Err(error) => {
                agent_telemetry::event!(
                    Warn,
                    "goal evaluation could not be recorded",
                    session_id = session.as_str(),
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = session.as_str(),
                    error = ?error,
                    "goal evaluation could not be recorded"
                );
                return RunContinuation::Stop;
            }
        };
        match goal.status {
            GoalStatus::Active => {
                self.after_evaluation(session, input, &goal, run_tokens)
                    .await
            }
            // 评估通过（`complete`）或判定阻塞（`paused`）：不续推。
            GoalStatus::Complete | GoalStatus::Paused | GoalStatus::BudgetLimited => {
                RunContinuation::Stop
            }
        }
    }

    /// 评估结论的写入因为版本号不一致而失败之后，重新读取目标再写一次。
    ///
    /// 目标仍是 `complete` 时按它当前的版本号写入评估结论；评估所依据的证据没有变，变的只是
    /// 版本号（评估期间用户改过目标的其他字段）。目标已经不是 `complete`（例如用户暂停了它）或
    /// 被清除时，[`GoalService::record`] 返回 [`Outcome::Unchanged`] 或“没有目标”，结论不写入。
    /// 第二次写入仍然失败时把错误交给调用方，由它按“写入失败”处理，不再重试。
    async fn record_evaluation_again(
        &self,
        session: &SessionId,
        evaluated: &Result<Evaluation, EvalError>,
    ) -> Result<Outcome, GoalError> {
        let Some(current) = self.read_goal(session).await else {
            return Err(GoalError::Rejected(Rejection::NoGoal));
        };
        self.service
            .record(session, current.revision, |goal, now_ms| match evaluated {
                Ok(evaluation) => apply_evaluation(goal, evaluation, now_ms),
                Err(_) => apply_evaluation_failure(goal, now_ms),
            })
            .await
    }

    /// 评估未通过之后目标回到进行中：继续判断预算和熔断，都不成立才续推。
    ///
    /// `goal` 是写入评估结论之后的目标，进行中，已用 token 包含这次 Run 的用量。
    async fn after_evaluation(
        &self,
        session: &SessionId,
        input: &RunContinuationInput,
        goal: &Goal,
        run_tokens: u64,
    ) -> RunContinuation {
        // 预算和连续空转：与评估之前的判断顺序一致，预算在前。
        let before = Goal {
            tokens_used: goal.tokens_used.saturating_sub(run_tokens),
            ..goal.clone()
        };
        match judge_active(input, &before, run_tokens) {
            Verdict::StopWith(action) => return self.stop_with(session, action).await,
            Verdict::Stop | Verdict::NeedsEvaluation => return RunContinuation::Stop,
            Verdict::Continue => {}
        }
        // 连续拒绝或连续评估失败达到上限：熔断（设计 7.5 节）。
        if circuit_broken(goal) {
            return self.stop_with(session, StatusAction::CircuitBroken).await;
        }
        self.continue_with(session, input, &before, run_tokens)
            .await
    }

    /// 这次 Run 的证据：从首条消息标识起的消息，渲染成文本（设计 7.4 节）。
    ///
    /// 没有会话服务，或者读取失败时，证据是空字符串：评估器仍然被调用，暂停验证器按“没有证据”
    /// 处理。读取会话消息不改动任何状态，所以读取失败只记一条日志。
    fn evidence(&self, session: &SessionId, first_message_id: Option<&str>) -> String {
        let Some(service) = &self.session else {
            return String::new();
        };
        match service.api.get_session_messages(session, None) {
            Ok(view) => evidence::build(&view.messages, first_message_id),
            Err(_) => {
                agent_telemetry::event!(
                    Warn,
                    "goal evidence could not be read",
                    session_id = session.as_str(),
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = session.as_str(),
                    "goal evidence could not be read"
                );
                String::new()
            }
        }
    }

    /// 不续推，把让目标停下的状态变化写入目标，返回 `Stop`。
    ///
    /// 写入失败时记一条日志并返回 `Stop`：本次变更没有生效，但续推同样停止。
    async fn stop_with(&self, session: &SessionId, action: StatusAction) -> RunContinuation {
        if let Err(error) = self.service.apply(session, action).await {
            // 用量校正可能已经把目标转成了想要的状态：核算时发现预算触顶，目标已经转成了
            // `budget_limited`。这时同一个状态迁移会被拒绝，但目标已经停下，不算失败。
            if !self.already_stopped(session, &error).await {
                agent_telemetry::event!(
                    Warn,
                    "goal change for continuation failed",
                    session_id = session.as_str(),
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = session.as_str(),
                    error = ?error,
                    "goal change for continuation failed"
                );
            }
        }
        RunContinuation::Stop
    }

    /// 让目标停下的写入被拒绝，是否因为目标已经停下。
    ///
    /// 只有“操作对当前状态不成立”这一种拒绝，并且目标当前确实不在进行中，才算：其余的写入
    /// 失败都要报告。
    async fn already_stopped(&self, session: &SessionId, error: &GoalError) -> bool {
        if *error != GoalError::Rejected(Rejection::NotActive) {
            return false;
        }
        // 读不出来时按“没有停下”处理：这种情况下丢失的只是一条日志。
        !self
            .service
            .get(session)
            .await
            .is_ok_and(|goal| goal.is_some_and(|goal| goal.status == GoalStatus::Active))
    }

    /// 续推：记下连续空转的轮数，返回开启下一次 Run 的输入。
    ///
    /// `current` 是不含这次 Run 用量的目标，`run_tokens` 是这次 Run 的用量里属于当前目标的
    /// token 数：判断表和续推消息把它加上。
    async fn continue_with(
        &self,
        session: &SessionId,
        input: &RunContinuationInput,
        current: &Goal,
        run_tokens: u64,
    ) -> RunContinuation {
        // 更新连续空转的轮数。这次写入同时确认目标自判断以来没有被别人改过：版本号不一致时
        // 不续推。
        let idle_rounds =
            next_idle_rounds_value(current.idle_rounds, input.report.usage.tool_calls);
        if let Err(error) = self
            .service
            .revise(session, current.revision, |goal| {
                goal.idle_rounds = idle_rounds
            })
            .await
        {
            agent_telemetry::event!(
                Warn,
                "goal idle round count could not be recorded",
                session_id = session.as_str(),
            );
            tracing::warn!(
                target: LOG_TARGET,
                session_id = session.as_str(),
                error = ?error,
                "goal idle round count could not be recorded"
            );
            return RunContinuation::Stop;
        }
        match decide_on_usage(input, Some(current.clone()), true, run_tokens, false) {
            Decision::Continue {
                prompt,
                meta,
                limits,
            } => RunContinuation::Continue {
                prompt: Prompt::text(prompt),
                meta,
                limits,
            },
            // 目标是进行中的，不会得到“需要评估”；即使得到了，这里也没有做评估，不续推。
            Decision::NeedsEvaluation | Decision::Stop { .. } => RunContinuation::Stop,
        }
    }
}
