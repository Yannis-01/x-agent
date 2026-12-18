//! goal 监听器的测试基座：把监听器挂到一个真实的 Cordis 运行时上，测试因此经过真正的事件
//! 分发。
//!
//! 基座按插件装配的同样顺序搭建：发布一份会话元数据服务替身，构造业务接口（时钟换成可以
//! 推进的假时钟），登记三个监听器（Turn 用量核算、续推询问、工具可见性）。需要时再发布一份
//! Agent Runtime 替身，并把它注入业务接口。
//! 被测插件自己的装配由 `tests/plugin.rs` 覆盖。
//!
//! 用法：`Harness::new().with_goal(goal).activated().await`。`new` 起一个建造者，各个 `with_*`
//! 设定初始状态，最后的 `.await` 完成装配。

use std::convert::Infallible;
use std::future::{Future, IntoFuture};
use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};

use agent_runtime_contracts::execution_and_scheduling::{
    AgentContext, LoopPayload, RunAgentRequest, UsageSummary,
};
use agent_runtime_contracts::services::execution_and_scheduling::events::{
    LoopLifecycleWaterfall, RunContinuation, RunContinuationInput, RunContinuationWaterfall,
};
use agent_runtime_contracts::services::execution_and_scheduling::{
    AgentRuntimeService, LoopLifecycleHook, LoopLifecycleStage,
};
use codeagent_plugin_execution_plans::goal::continuation::{
    GoalContinuationListener, GoalTurnAccounting, mount_continuation, mount_turn_accounting,
};
use codeagent_plugin_execution_plans::goal::evaluation::GoalEvaluator;
use codeagent_plugin_execution_plans::goal::events::goal_update_notifier;
use codeagent_plugin_execution_plans::goal::service::GoalService;
use codeagent_plugin_execution_plans::goal::state::{Goal, GoalStatus};
use codeagent_plugin_execution_plans::goal::visibility::mapper_listener;
use context_management_contracts::context::context::events::{
    PreContextDecision, PreContextPayload,
};
use context_management_contracts::context::service::context::events::ContextPreContextEvent;
use context_management_contracts::session::Message;
use context_management_contracts::session::service::{SessionMetaService, SessionService};
use cordis_plugin_sdk::{
    CallbackError, InjectSpec, Listener, Plugin, PluginRunContext, Runtime, Service,
};
use goal_contracts::{EventEnvelope, EventSessionGoalUpdatedProperties, SessionGoalUpdatedEvent};

use super::{
    FakeClock, FakeRuntime, FakeSession, FakeSessionMeta, ProvidesAgentRuntime, meta_service,
};

/// 发布一份会话元数据服务的插件，写法照 `agent-coordination/tests/support/cordis.rs` 的 `Provides`。
pub struct ProvidesSessionMeta(pub Arc<SessionMetaService>);

impl Plugin for ProvidesSessionMeta {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        SessionMetaService::NAME
    }

    fn prepare(&self, (): ()) -> Result<(), Infallible> {
        Ok(())
    }

    fn inject(&self, _input: &()) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, context: PluginRunContext, _input: &()) -> Result<(), io::Error> {
        context
            .provide(Arc::clone(&self.0))
            .map(|_| ())
            .map_err(|_| io::Error::other("the fake session metadata could not be published"))
    }
}

/// goal 发布的目标更新事件记录器。
///
/// 记录器把收到的每条 `session.goal.updated` 的信封按先后存下来。基座在运行时的根上下文上
/// 登记它，所以 goal 的任何上下文发布的事件它都能收到。
#[derive(Clone, Default)]
pub struct GoalEvents {
    received: Arc<Mutex<Vec<EventEnvelope<EventSessionGoalUpdatedProperties>>>>,
}

impl GoalEvents {
    /// 收到的事件数。
    pub fn count(&self) -> usize {
        self.received
            .lock()
            .expect("the recorded goal events are readable")
            .len()
    }

    /// 每条事件里的目标文本，按收到的先后排列；目标被清除的那一条是 `None`。
    pub fn objectives(&self) -> Vec<Option<String>> {
        self.received
            .lock()
            .expect("the recorded goal events are readable")
            .iter()
            .map(|event| {
                event
                    .properties
                    .goal
                    .as_ref()
                    .map(|goal| goal.objective.clone())
            })
            .collect()
    }

    /// 收到的全部事件信封，按先后排列。
    pub fn events(&self) -> Vec<EventEnvelope<EventSessionGoalUpdatedProperties>> {
        self.received
            .lock()
            .expect("the recorded goal events are readable")
            .clone()
    }
}

/// 捕获一个声明了会话元数据服务的插件代次运行上下文，写法照 `agent-runtime/tests/support`。
///
/// 它声明了会话元数据服务，所以只有在该服务发布之后才能激活。它同时可选地声明 Agent Runtime：
/// 基座要能从这里取得运行时服务并注入业务接口，而服务只有在上下文声明了它之后才能取得。
pub async fn capture_context(host: &Runtime) -> PluginRunContext {
    let captured = Arc::new(OnceLock::new());
    let cell = Arc::clone(&captured);
    host.context()
        .inject(
            "goal-test-harness",
            InjectSpec::none()
                .require::<SessionMetaService>()
                .optional::<AgentRuntimeService>(),
            move |context: PluginRunContext| {
                let cell = Arc::clone(&cell);
                async move {
                    let _ = cell.set(context);
                    Ok::<(), io::Error>(())
                }
            },
        )
        .await
        .expect("the harness context must activate");
    captured.get().expect("context captured").clone()
}

/// 测试基座。
pub struct Harness {
    /// 宿主必须在测试期间保持存活，否则运行上下文会提前关闭。
    _host: Runtime,
    /// 基座发布事件所用的上下文，与三个监听器属于同一个事件命名空间。
    context: PluginRunContext,
    clock: FakeClock,
    /// 被测插件的业务接口。
    service: Arc<GoalService>,
    /// mapper 下游的监听器最近一次看到的工具名单。
    seen_tools: Arc<Mutex<Vec<String>>>,
    /// Agent Runtime 替身；基座没有发布运行时时为空。
    runtime: Option<FakeRuntime>,
    /// goal 第一轮上下文附件写入的默认会话替身。
    default_session: FakeSession,
}

/// 基座的建造者：设定初始状态，`.await` 完成装配。
pub struct HarnessBuilder {
    meta: FakeSessionMeta,
    goal: Option<Goal>,
    activated: bool,
    /// 基座的时钟从哪一刻开始（毫秒）。默认从 0 开始。
    clock_starts_at_ms: u64,
    /// 评估器。为空时续推监听器没有评估器可用。
    evaluator: Option<Arc<dyn GoalEvaluator>>,
    /// 会话消息服务。为空时宿主上没有会话服务，监听器读不到消息。
    session: Option<Arc<SessionService>>,
    /// 相当于模型在这次 Run 里已经调用过 `update_goal(paused)`：挂载之后设置的暂停请求。
    pause_requested: Option<String>,
    /// 相当于模型在这次 Run 里已经成功调用过 `update_goal(complete)`。
    completion_declared: bool,
    /// Agent Runtime 替身。为空时宿主上没有运行时，业务接口不能提交输入。
    runtime: Option<FakeRuntime>,
}

impl Harness {
    /// 一个空的基座：没有目标，时钟从 0 开始。
    ///
    /// 返回的是建造者，而不是 `Harness`：各个 `with_*` 设定初始状态，最后的 `.await` 完成装配，
    /// 所以测试写成 `Harness::new().with_goal(goal).await`。
    #[allow(clippy::new_ret_no_self)]
    pub fn new() -> HarnessBuilder {
        HarnessBuilder {
            meta: FakeSessionMeta::new(),
            goal: None,
            activated: false,
            clock_starts_at_ms: 0,
            evaluator: None,
            session: None,
            pause_requested: None,
            completion_declared: false,
            runtime: None,
        }
    }

    /// 把会话 `s` 标记为“本进程已激活过这个目标”（调用 `GoalService::mark_activated`）。
    pub fn activate(&self) {
        self.service.mark_activated(&"s".into());
    }

    /// 发布一次续推询问，返回监听器交给 Runtime 的决定。
    pub async fn inquire(&self, input: RunContinuationInput) -> RunContinuation {
        publish_continuation(&self.context, input).await
    }

    /// 发布一次续推询问，等评估器开始运行之后取消这次询问的取消令牌，返回监听器的决定。
    ///
    /// 用在“用户在评估进行期间按了中断”的测试里：`until_started` 完成之后才取消，所以取消发生
    /// 在评估进行期间，而不是询问开始之前。`until_started` 通常等待假评估器的调用次数变化。
    pub async fn inquire_and_cancel(
        &self,
        input: RunContinuationInput,
        until_started: impl Future<Output = ()>,
    ) -> RunContinuation {
        let cancellation = input.cancellation.clone();
        let cancel = async {
            until_started.await;
            cancellation.cancel();
        };
        tokio::join!(publish_continuation(&self.context, input), cancel).0
    }

    /// 发布一次 `AfterTurnEnd` 的生命周期事件，返回事件结束后载荷里的通知正文。
    pub async fn after_turn_end(&self, turn_usage: UsageSummary) -> Option<String> {
        publish_after_turn_end(&self.context, turn_usage).await
    }

    /// 发布一次 `AfterTurnEnd` 的生命周期事件，返回事件结束后交给发布方的整个载荷。
    pub async fn publish_after_turn_end(&self, turn_usage: UsageSummary) -> LoopPayload {
        publish_lifecycle(&self.context, turn_usage).await
    }

    /// 基座发布事件所用的上下文。测试用它登记自己的监听器。
    pub fn context(&self) -> &PluginRunContext {
        &self.context
    }

    /// 先把假时钟推进 `seconds` 秒，再发布一次 `AfterTurnEnd` 事件。
    pub async fn after_turn_end_for(
        &self,
        turn_usage: UsageSummary,
        seconds: u64,
    ) -> Option<String> {
        self.advance_clock(seconds);
        self.after_turn_end(turn_usage).await
    }

    /// 把假时钟推进 `seconds` 秒，不发布任何事件。
    pub fn advance_clock(&self, seconds: u64) {
        self.clock.advance(seconds);
    }

    /// 当前目标；没有目标时是 `None`。
    pub async fn goal(&self) -> Option<Goal> {
        self.service
            .get(&"s".into())
            .await
            .expect("the goal is readable")
    }

    /// 被测插件的业务接口。
    pub fn service(&self) -> Arc<GoalService> {
        Arc::clone(&self.service)
    }

    /// 在宿主上登记一个目标更新事件的记录器，返回它。
    ///
    /// 记录器由一个不依赖任何服务的插件代次持有，与发布事件的上下文不属于同一个插件。它只在
    /// 登记之后才收到事件，所以要在触发写入之前调用。
    pub async fn record_goal_events(&self) -> GoalEvents {
        let events = GoalEvents::default();
        let received = Arc::clone(&events.received);
        let recorder = self
            ._host
            .context()
            .inject(
                "goal-test-event-recorder",
                InjectSpec::none(),
                move |context: PluginRunContext| {
                    let received = Arc::clone(&received);
                    async move {
                        context
                            .on(Listener::<SessionGoalUpdatedEvent>::sync(
                                move |_, payload| {
                                    received
                                        .lock()
                                        .expect("the recorded goal events are writable")
                                        .push(payload);
                                    Ok(())
                                },
                            ))
                            .map(|_| ())
                            .map_err(|_| io::Error::other("the goal event recorder failed"))
                    }
                },
            )
            .await;
        recorder.expect("the goal event recorder is registered");
        events
    }

    /// goal 向运行时提交过的输入，按提交的先后排列。
    ///
    /// 基座没有发布运行时（没有调用 [`HarnessBuilder::with_runtime`]）时返回空列表。
    pub fn submitted(&self) -> Vec<RunAgentRequest> {
        self.runtime
            .as_ref()
            .map_or_else(Vec::new, FakeRuntime::requests)
    }

    /// 基座的运行时替身；基座没有发布运行时时为空。
    ///
    /// 测试用它让接下来的提交被拒绝，例如 Runtime 返回配置冲突时。
    pub fn runtime(&self) -> Option<&FakeRuntime> {
        self.runtime.as_ref()
    }

    /// 发布一次 `pre/context`，返回 mapper 下游的监听器在这次发布里看到的工具名单。
    ///
    /// 与 session-management 的分发方式相同：按 waterfall 发布，链尾给出不带覆盖项的 `Final` 决策。
    /// 基座先登记 goal 的 mapper，再登记一个只记录工具名单、不改变载荷的下游监听器，所以返回的名单
    /// 是 mapper 改写之后、交给决策者的名单。
    ///
    /// 返回的是**下游监听器看到的工具名单**，不是最终发给模型的请求里的名单：后者由
    /// session-management 按决策里的覆盖项（`tools_override`）决定，不在本基座的观察范围内。
    pub async fn pre_context_tool_names(&self, payload: PreContextPayload) -> Vec<String> {
        let seen = &self.seen_tools;
        seen.lock().expect("the seen tool list is readable").clear();
        self.context
            .waterfall::<ContextPreContextEvent, _, _>(payload, |inputs| async move {
                Ok::<_, CallbackError>(PreContextDecision::Continue(inputs))
            })
            .await
            .expect("the pre/context event is dispatched");
        seen.lock().expect("the seen tool list is readable").clone()
    }
}

impl HarnessBuilder {
    /// 在元数据里预置一个目标。
    pub fn with_goal(mut self, goal: Goal) -> Self {
        self.goal = Some(goal);
        self
    }

    /// 使用给定的元数据替身（需要观察它的写入次数时使用）。
    pub fn with_meta(mut self, meta: FakeSessionMeta) -> Self {
        self.meta = meta;
        self
    }

    /// 把会话 `s` 标记为“本进程已激活过这个目标”。
    pub fn activated(mut self) -> Self {
        self.activated = true;
        self
    }

    /// 让基座的时钟从 `now_ms` 开始，而不是从 0 开始。
    ///
    /// 用来表达“被测的业务接口启动时时钟已经走到了某个时刻”，例如进程重启之后目标早已存在。
    pub fn clock_starts_at(mut self, now_ms: u64) -> Self {
        self.clock_starts_at_ms = now_ms;
        self
    }

    /// 让续推监听器用这个评估器评估声明的完成、验证模型请求的暂停。
    ///
    /// 没有指定评估器时，监听器按“没有配置评估器”工作：声明的完成按评估失败处理，模型请求的
    /// 暂停不被允许。
    pub fn with_evaluator(mut self, evaluator: Arc<dyn GoalEvaluator>) -> Self {
        self.evaluator = Some(evaluator);
        self
    }

    /// 让续推监听器从这个会话服务读取这次 Run 的消息，用来构造证据。
    pub fn with_session(mut self, session: Arc<SessionService>) -> Self {
        self.session = Some(session);
        self
    }

    /// 预置会话 `s` 的消息，供评估器和暂停验证器读取。
    pub fn with_messages(self, messages: Vec<Message>) -> Self {
        self.with_session(FakeSession::new().with_messages(messages).service())
    }

    /// 相当于模型在这次 Run 里已经调用过 `update_goal(paused)` 并给出了这个理由。
    ///
    /// 实现是挂载之后调用 `GoalService::set_pause_requested_in_run`，与工具写入成功之后所做的
    /// 相同。
    pub fn with_pause_requested_in_run(mut self, reason: &str) -> Self {
        self.pause_requested = Some(reason.to_owned());
        self
    }

    /// 相当于模型在这次 Run 里已经成功调用过 `update_goal(complete)`。
    ///
    /// 只允许与 `complete` 目标一起使用；预置一个不等待评估的目标会让测试静默失去声明。
    pub fn with_completion_declared_in_run(mut self) -> Self {
        self.completion_declared = true;
        self
    }

    /// 让基座发布一份 Agent Runtime 替身，并把它注入被测的业务接口。
    ///
    /// 不指定时宿主上没有运行时：业务接口不能提交输入，[`Harness::submitted`] 恒为空。
    pub fn with_runtime(mut self, runtime: FakeRuntime) -> Self {
        self.runtime = Some(runtime);
        self
    }
}

/// 一次 `AfterTurnEnd` 的生命周期事件：累计用量与这一轮的用量相同（这是第一轮）。
///
/// `LoopPayload` 的默认实现里 `agent_context` 是一个空指针，不能解引用；这里给它一个真实的
/// 上下文，与 Runtime 发布事件时的做法一致。
pub fn after_turn_end(turn_usage: UsageSummary) -> LoopLifecycleHook {
    LoopLifecycleHook {
        session_id: "s".into(),
        run_id: "run-1".into(),
        turn_id: Some("turn-1".into()),
        stage: LoopLifecycleStage::AfterTurnEnd,
        payload: LoopPayload {
            agent_context: Arc::new(AgentContext::default()),
            ..Default::default()
        },
        run_usage: turn_usage.clone(),
        turn_usage: Some(turn_usage),
    }
}

/// 在给定的上下文上发布一次续推询问，返回监听器交给 Runtime 的决定。
///
/// 与 Runtime 的做法相同：没有监听器给出决定时按不续推处理。
pub async fn publish_continuation(
    context: &PluginRunContext,
    input: RunContinuationInput,
) -> RunContinuation {
    context
        .waterfall::<RunContinuationWaterfall, _, _>(input, |_| async { Ok(RunContinuation::Stop) })
        .await
        .expect("the continuation inquiry is dispatched")
}

/// 在给定的上下文上发布一次 `AfterTurnEnd` 的生命周期事件，返回事件结束后载荷里的通知正文。
pub async fn publish_after_turn_end(
    context: &PluginRunContext,
    turn_usage: UsageSummary,
) -> Option<String> {
    publish_lifecycle(context, turn_usage)
        .await
        .extras
        .get(codeagent_plugin_execution_plans::goal::continuation::LOOP_NOTICE_EXTRAS_KEY)
        .cloned()
}

/// 在给定的上下文上发布一次 `AfterTurnEnd` 的生命周期事件，返回事件结束后的载荷。
pub async fn publish_lifecycle(
    context: &PluginRunContext,
    turn_usage: UsageSummary,
) -> LoopPayload {
    context
        .waterfall::<LoopLifecycleWaterfall, _, _>(after_turn_end(turn_usage), |hook| async move {
            Ok(hook.payload)
        })
        .await
        .expect("the lifecycle event is dispatched")
}

impl IntoFuture for HarnessBuilder {
    type Output = Harness;
    type IntoFuture = Pin<Box<dyn Future<Output = Harness> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let HarnessBuilder {
                meta,
                goal,
                activated,
                clock_starts_at_ms,
                evaluator,
                session,
                pause_requested,
                completion_declared,
                runtime,
            } = self;
            if let Some(goal) = goal {
                meta.insert(
                    "goal",
                    "thread_goal",
                    serde_json::to_value(&goal).expect("a goal serializes"),
                );
            }
            let host = Runtime::new(tokio::runtime::Handle::current());
            host.context()
                .plugin(ProvidesSessionMeta(meta_service(meta)), ())
                .await
                .expect("the fake session metadata is published");
            // 运行时替身在基座自己的上下文之外发布，与插件装配时取得它的方式相同。
            if let Some(runtime) = &runtime {
                host.context()
                    .plugin(ProvidesAgentRuntime(runtime.service()), ())
                    .await
                    .expect("the fake agent runtime is published");
            }
            let context = capture_context(&host).await;
            let clock = FakeClock::starting_at(clock_starts_at_ms);
            let mut service = GoalService::new(
                context
                    .service_snapshot::<SessionMetaService>()
                    .expect("the session metadata service is declared"),
            )
            .with_clock(Arc::new(clock.clone()));
            // 与插件的装配相同：运行时在位时注入它，并把目标更新事件接到这个上下文上。
            if let Ok(runtime) = context.service_snapshot::<AgentRuntimeService>() {
                service = service.with_runtime(runtime);
            }
            let message_session = session
                .as_ref()
                .map(Arc::clone)
                .unwrap_or_else(|| FakeSession::new().service());
            service = service.with_session(Arc::clone(&message_session));
            service.set_notifier(goal_update_notifier(&context));
            let service = Arc::new(service);
            // 与插件的装配使用同一组登记函数：这里登记的监听器和生产环境里的是同一份代码。
            mount_turn_accounting(
                &context,
                Arc::new(GoalTurnAccounting::new(Arc::clone(&service))),
            )
            .expect("the turn accounting listener is registered");
            let mut listener = GoalContinuationListener::new(Arc::clone(&service));
            if let Some(evaluator) = evaluator {
                listener = listener.with_evaluator(evaluator);
            }
            if let Some(ref session) = session {
                listener = listener.with_session(Arc::clone(session));
            }
            mount_continuation(&context, Arc::new(listener))
                .expect("the continuation listener is registered");
            // 先登记 goal 的 mapper，再登记观察它的下游监听器：waterfall 按登记顺序依次调用。
            context
                .on(mapper_listener())
                .expect("the visibility mapper is registered");
            let seen_tools = Arc::new(Mutex::new(Vec::new()));
            context
                .on(Listener::<ContextPreContextEvent>::around({
                    let seen_tools = Arc::clone(&seen_tools);
                    move |_, payload, next| {
                        let seen_tools = Arc::clone(&seen_tools);
                        Box::pin(async move {
                            *seen_tools.lock().expect("the seen tool list is writable") =
                                payload.tools.iter().map(|tool| tool.name.clone()).collect();
                            next.run(payload).await
                        })
                    }
                }))
                .expect("the downstream observer is registered");
            let harness = Harness {
                _host: host,
                context,
                clock,
                service,
                seen_tools,
                runtime,
                default_session: FakeSession::default(),
            };
            if activated {
                harness.activate();
            }
            if let Some(reason) = pause_requested {
                harness
                    .service
                    .set_pause_requested_in_run(&"s".into(), &reason);
            }
            if completion_declared {
                let goal = harness
                    .goal()
                    .await
                    .expect("a completion declaration requires a goal");
                assert_eq!(
                    goal.status,
                    GoalStatus::Complete,
                    "a completion declaration requires a goal waiting for evaluation"
                );
                harness.service.set_completion_declared_in_run(
                    &"s".into(),
                    &goal.goal_id,
                    goal.revision,
                );
            }
            harness
        })
    }
}
