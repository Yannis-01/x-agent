//! compact-auto：在 agent loop 的 `BeforeTurnStart` 生命周期里做阈值触发与余量告警。
//!
//! 触发方只经 compact 的 `request_compaction(trigger=Auto)` 入口启动压缩；压缩怎么压、
//! 提交与事件编排都在 compact 主流程内完成。本插件只维护阈值、告警与 per-session 熔断。
//! agent loop 等待生命周期返回：达到阈值时压缩完成后，本轮才会继续装配上下文。
//!
//! 正因为 loop 在等待，Run 被受理中止时必须由本插件结束在途的压缩：订阅 agent-runtime 的
//! `agent.aborting` / `loop.aborting`，取消该 Run 在途压缩的请求令牌，压缩主流程随即以中止结束。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agent_runtime_contracts::execution_and_scheduling::RunId;
use configuration_and_feature_flags_contracts::services::SettingsProvider;
use context_management_contracts::QuerySource;
use context_management_contracts::context::service::ContextTokenMeterService;
use context_management_contracts::session::Message;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session_management::compact::{
    CompactRequest, CompactTrigger, CompactionCommitted, CompactionDelta, CompactionEndReason,
    CompactionEnded, CompactionFailure, CompactionStarted, TokenWarningState,
    TokenWarningStateChangedArgs,
};
use context_management_contracts::session_management::service::compact::compact_auto::TokenWarningStateChangedEvent;
use context_management_contracts::session_management::service::compact::{
    CompactService, CompactionDeltaEvent, CompactionEndedEvent, CompactionStartedEvent,
};
use cordis_plugin_sdk::{PluginRunContext, ServiceRef};
use core_contracts::{
    CallContext, CancellationToken, ModelRef, RequestId, SessionId, SubjectId, TraceId, TurnId,
};
use core_runtime_services::llm::SessionModelFallback;
use model_access_contracts::LlmRuntimeService;
use uuid::Uuid;

use super::config::{
    AutoCompactConfig, MAX_CONSECUTIVE_FAILURES, Thresholds, UserAutoCompactSettings,
    autocompact_buffer, read_user_settings, recursion_guard, should_auto_compact,
    token_warning_state,
};
use super::state::{AutoCompactTrackingState, InFlightCompaction};
use crate::codeagent::compact::{SESSION_NOT_FOUND_KIND, compact_error_kind};
use crate::codeagent::event_envelope::{envelope_for, public_envelope_for};

const LOG_TARGET: &str = "codeagent_compact_auto";
/// 单次自动压缩的截止时间。
const COMPACTION_DEADLINE: Duration = Duration::from_secs(10 * 60);

/// 自动压缩关注的轮次起点：只保留触发所需的会话、Run、模型与消息快照。
struct AutoTurnStart {
    session_id: SessionId,
    /// 本轮所属的 Run：在途压缩按它归属，Run 被中止时取消。
    run_id: RunId,
    turn_id: TurnId,
    model: ModelRef,
    model_window: Option<u64>,
    messages: Vec<Message>,
    query_source: QuerySource,
}

/// 自动压缩触发插件：持有配置、进程级会话状态与当前 Cordis 代次。
#[derive(Clone)]
pub struct CompactAuto {
    run: PluginRunContext,
    config: AutoCompactConfig,
    /// 设置服务：有它时每轮判定与每次查询都读取用户配置的自动压缩开关与阈值比例。
    settings: Option<SettingsProvider>,
    sessions: Arc<Mutex<HashMap<SessionId, AutoCompactTrackingState>>>,
}

impl CompactAuto {
    pub fn new(
        run: PluginRunContext,
        config: AutoCompactConfig,
        settings: Option<SettingsProvider>,
    ) -> Self {
        Self {
            run,
            config,
            settings,
            sessions: Arc::default(),
        }
    }

    /// 轮次开始处理器：先更新告警，再按阈值与熔断决定是否触发压缩。
    async fn on_turn_start(&self, payload: AutoTurnStart) {
        // 会话不存在时整轮跳过：告警事件与跟踪状态都不该为一个不存在的会话产生，否则该 ID
        // 会留下永不回收的条目，并在连续失败后攒出一个打不开的熔断器。
        if !self.session_exists(&payload.session_id).await {
            agent_telemetry::event!(
                Debug,
                "compact_auto_skipped_unknown_session",
                session_id = &payload.session_id,
            );
            tracing::debug!(
                target: LOG_TARGET,
                session_id = %payload.session_id,
                "compact_auto_skipped_unknown_session"
            );
            return;
        }
        let Some((tokens, window)) = self.measure(&payload, payload.model_window) else {
            return;
        };
        let config = self.effective_config().await;
        let thresholds = config.thresholds(window);
        let warning = token_warning_state(tokens, window, config.auto_enabled, thresholds);
        self.publish_warning(&payload.session_id, warning);

        if self.should_skip(&payload, &config) {
            return;
        }

        if let Some(cancellation) = self.begin_attempt(&payload, tokens, thresholds, &config) {
            self.start_compaction(payload, tokens, cancellation).await;
        }
    }

    /// 轮次开始的生命周期入口：补齐会话消息和模型后复用阈值逻辑。
    ///
    /// 调用方是 agent loop 等待的 `BeforeTurnStart` waterfall：本方法返回（达到阈值时是
    /// 压缩完成返回）之后，本轮才会继续装配上下文。
    pub async fn on_before_turn_start(
        &self,
        session_id: SessionId,
        turn_id: TurnId,
        run_id: RunId,
    ) {
        let Some(session) = self.run.get::<SessionService>().ok() else {
            return;
        };
        let Some(messages) = session
            .call(|service, _| service.api.get_session_messages(&session_id, None))
            .ok()
            .and_then(Result::ok)
            .map(|view| view.messages)
        else {
            return;
        };
        // 首个轮次开始时可能还没有落库的用户消息，此时没有可压缩的对话区间；等下一轮再
        // 触发，避免把一次必然失败的压缩计入熔断。
        if messages.len() < 2 {
            return;
        }
        let Some((model, model_window)) = self.query_resolved_model(&session_id).await else {
            return;
        };
        self.on_turn_start(AutoTurnStart {
            session_id,
            run_id,
            turn_id,
            model,
            model_window,
            messages,
            query_source: QuerySource("agentloop".to_owned()),
        })
        .await;
    }

    /// `agent.aborting` / `loop.aborting` 订阅处理器：Run 被受理中止，取消它在途的自动压缩。
    ///
    /// 中止早于压缩登记到达时这里只记下该 Run，之后同一 Run 内开始的压缩拿到已取消的令牌。
    pub fn on_run_aborting(&self, session_id: &SessionId, run_id: Option<RunId>) {
        let cancelled = self
            .sessions()
            .entry(session_id.clone())
            .or_default()
            .abort_run(run_id);
        if cancelled {
            agent_telemetry::event!(
                Info,
                "compact_auto_aborted_by_run",
                session_id = &session_id
            );
            tracing::info!(
                target: LOG_TARGET,
                session_id = %session_id,
                "compact_auto_aborted_by_run"
            );
        }
    }

    fn should_skip(&self, payload: &AutoTurnStart, config: &AutoCompactConfig) -> bool {
        config.disabled || recursion_guard(&payload.query_source)
    }

    /// 会话是否存在：自动压缩是可选的优化，判定不出来（服务缺席或转录后端故障）时按不存在跳过，
    /// 不产生任何副作用，也不让轮次失败。
    async fn session_exists(&self, session_id: &SessionId) -> bool {
        let Ok(session) = self.run.get::<SessionService>() else {
            return false;
        };
        let sid = session_id.clone();
        match session
            .call_async(move |service, _| async move { service.api.session_exists(&sid).await })
            .await
        {
            Ok(Ok(exists)) => exists,
            Ok(Err(error)) => {
                agent_telemetry::event!(
                    Warn,
                    "compact_auto_session_exists_failed",
                    session_id = &session_id,
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    "error.type" = crate::diagnostics::session_error_type(&error),
                    "compact_auto_session_exists_failed"
                );
                false
            }
            Err(_) => {
                agent_telemetry::event!(
                    Warn,
                    "compact_auto_session_service_unavailable",
                    session_id = &session_id,
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    "error.type" = "service_unavailable",
                    "compact_auto_session_service_unavailable"
                );
                false
            }
        }
    }

    /// 本轮允许触发时开始一次压缩，返回这次压缩的请求令牌；不允许或已有在途压缩时返回 `None`。
    fn begin_attempt(
        &self,
        payload: &AutoTurnStart,
        tokens: u64,
        thresholds: Thresholds,
        config: &AutoCompactConfig,
    ) -> Option<CancellationToken> {
        let mut sessions = self.sessions();
        let state = sessions.entry(payload.session_id.clone()).or_default();
        state.on_turn_start(payload.turn_id.as_str());
        let allowed = !state.breaker_open()
            && !state.compacted
            && should_auto_compact(tokens, config.auto_enabled, thresholds);
        allowed
            .then(|| state.begin_compaction(payload.run_id.clone()))
            .flatten()
    }

    /// 本轮判定使用的配置：进程级配置叠加此刻的用户全局配置。
    ///
    /// `autoCompactEnabled` / `autoCompactThrd` 按设计在每轮判定与每次查询时读取，用户改了
    /// 设置无需重新挂载；环境覆写同样在此时重读。
    async fn effective_config(&self) -> AutoCompactConfig {
        let config = AutoCompactConfig {
            auto_enabled: self.config.auto_enabled,
            disabled: self.config.disabled,
            ..AutoCompactConfig::from_env()
        };
        match self.user_settings().await {
            Some(user) => config.with_user(user),
            None => config,
        }
    }

    /// 用户全局配置里的自动压缩设置；设置服务未发布或读取失败时返回 `None`。
    async fn user_settings(&self) -> Option<UserAutoCompactSettings> {
        let settings = self.settings.as_ref()?;
        read_user_settings(settings, &std::env::current_dir().ok()?).await
    }

    /// 发起一次自动压缩并登记结果；`cancellation` 是 [`Self::begin_attempt`] 为这次压缩登记的
    /// 请求令牌，Run 被受理中止时由 [`Self::on_run_aborting`] 取消。
    async fn start_compaction(
        &self,
        payload: AutoTurnStart,
        tokens: u64,
        cancellation: CancellationToken,
    ) {
        // 在途标记由守卫复位：流程正常结束走 `record_outcome`，future 被丢弃（运行取消）时
        // 由守卫的 Drop 兜底，避免同一会话之后的自动压缩被静默跳过。
        let _in_flight =
            InFlightCompaction::new(Arc::clone(&self.sessions), payload.session_id.clone());
        let compact = match self.run.get::<CompactService>() {
            Ok(compact) => compact,
            Err(_) => {
                agent_telemetry::event!(
                    Warn,
                    "compact_auto_compact_service_unavailable",
                    session_id = &payload.session_id,
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = %payload.session_id,
                    "error.type" = "service_unavailable",
                    "compact_auto_compact_service_unavailable"
                );
                return;
            }
        };
        let operation_id = Uuid::new_v4().to_string();
        self.publish_started(&payload.session_id, &operation_id);
        // agent loop 在这个生命周期里同步等待压缩完成；记下等待的起止，日志里才能把
        // 「轮次开始卡了多久」和 compact 主流程、模型调用的耗时对上。
        let waiting = Instant::now();
        agent_telemetry::event!(
            Info,
            "compact_auto_turn_waiting",
            session_id = &payload.session_id,
        );
        tracing::info!(
            target: LOG_TARGET,
            session_id = %payload.session_id,
            operation_id,
            tokens,
            "compact_auto_turn_waiting"
        );
        let request = CompactRequest {
            operation_id: operation_id.clone(),
            trigger: CompactTrigger::Auto,
            custom_instructions: None,
            message_id: None,
            direction: None,
            model: payload.model.clone(),
            deadline: Instant::now() + COMPACTION_DEADLINE,
            cancellation,
        };
        let session_id = payload.session_id.clone();
        let outcome = match compact
            .call_async(|service, _| async move {
                service.api.request_compaction(&session_id, request).await
            })
            .await
        {
            Ok(outcome) => outcome,
            Err(error) => Err(CompactionFailure::Failed {
                // 压缩服务本身取不到：按引擎类失败计入熔断。
                kind: "engine",
                error: error.to_string(),
                operation_id: operation_id.clone(),
            }),
        };
        let succeeded = outcome.is_ok();
        self.record_outcome(&payload.session_id, &operation_id, tokens, outcome)
            .await;
        agent_telemetry::event!(
            Info,
            "compact_auto_turn_resumed",
            session_id = &payload.session_id,
        );
        tracing::info!(
            target: LOG_TARGET,
            session_id = %payload.session_id,
            operation_id,
            waited_ms = waiting.elapsed().as_millis() as u64,
            succeeded,
            "compact_auto_turn_resumed"
        );
    }

    /// `session.closed` 订阅处理器：清除会话级熔断与轮次状态。
    pub fn on_session_closed(&self, session_id: &SessionId) {
        self.sessions().remove(session_id);
    }

    /// `post/context/query` 订阅处理器：把本插件负责的自动压缩字段补进 `/context` 响应。
    ///
    /// 补齐四类信息：开关（`isAutoCompactEnabled`）、保留缓冲（`autoCompactBuffer`）、
    /// 阈值（`autoCompactThreshold`）与压缩可用性（`compact.available` / `compact.reason`）。
    /// 阈值依赖"会话当前模型 + 有效窗口"，解析不到时不写阈值，改在 `compact` 里说明原因。
    pub async fn on_context_query(&self, mut body: serde_json::Value) -> serde_json::Value {
        let config = self.effective_config().await;
        let enabled = config.auto_enabled && !config.disabled;
        body["isAutoCompactEnabled"] = serde_json::Value::Bool(enabled);
        let Some(session_id) = body
            .get("session_id")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
        else {
            return body;
        };
        let mut resolved = None;
        match self
            .auto_compact_threshold(&session_id, &body, &config)
            .await
        {
            Ok((window, threshold)) => {
                if enabled {
                    body["autoCompactThreshold"] = serde_json::Value::from(threshold);
                    resolved = Some((window, threshold));
                }
                set_compact(&mut body, enabled, None);
            }
            Err(reason) => {
                set_compact(&mut body, false, Some(reason));
            }
        }
        let (window, threshold) = resolved.unzip();
        let buffer = autocompact_buffer(window.unwrap_or(0), threshold);
        body["autoCompactBuffer"] = serde_json::Value::from(buffer);
        body
    }

    /// 自动压缩阈值；失败时返回可对外的原因（写进 `/context` 的 `compact.reason`）。
    ///
    /// 窗口优先取响应里的 `maxTokens`：上下文端点已按会话当前模型解析出有效窗口，`model` 与
    /// `maxTokens` 同源；再经模型运行时解析会落到别的模型上（例如默认模型），阈值就与同一份
    /// 响应里的窗口对不上。没有该字段（直接发 waterfall 的调用方）时才走运行时/计量兜底。
    async fn auto_compact_threshold(
        &self,
        session_id: &str,
        body: &serde_json::Value,
        config: &AutoCompactConfig,
    ) -> Result<(u64, u64), &'static str> {
        if !config.auto_enabled || config.disabled {
            return Err("auto compaction is disabled");
        }
        if let Some(window) = body
            .get("maxTokens")
            .and_then(serde_json::Value::as_u64)
            .filter(|window| *window > 0)
        {
            return Ok((window, config.thresholds(window).auto_compact));
        }
        let id = SessionId::from(session_id.to_owned());
        // 与会话触发同一条解析路径：模型运行时给出本轮模型与模型声明的窗口。
        let (model, model_window) = self
            .query_resolved_model(&id)
            .await
            .ok_or("no model is bound to this session")?;
        let window = match model_window {
            Some(window) if window > 0 => window,
            _ => {
                let meter = self
                    .run
                    .get::<ContextTokenMeterService>()
                    .map_err(|_| "token meter is unavailable")?;
                meter
                    .call(|service, _| service.api.get_effective_context_window_size(&id, &model))
                    .map_err(|_| "context window is unavailable")?
                    .map_err(|_| "context window is unavailable")?
                    .context_window
            }
        };
        Ok((window, config.thresholds(window).auto_compact))
    }

    fn sessions(&self) -> std::sync::MutexGuard<'_, HashMap<SessionId, AutoCompactTrackingState>> {
        self.sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 读取当前 token 与有效窗口；任一不可用时跳过本轮（响应式压缩兜底）。
    fn measure(&self, payload: &AutoTurnStart, model_window: Option<u64>) -> Option<(u64, u64)> {
        let meter = self.meter(payload)?;
        self.measure_with_meter(payload, &meter, model_window)
    }

    fn meter(&self, payload: &AutoTurnStart) -> Option<ServiceRef<ContextTokenMeterService>> {
        let meter = match self.run.get::<ContextTokenMeterService>() {
            Ok(meter) => meter,
            Err(_) => {
                agent_telemetry::event!(
                    Debug,
                    "compact_auto_meter_unavailable",
                    session_id = &payload.session_id,
                );
                tracing::debug!(
                    target: LOG_TARGET,
                    session_id = %payload.session_id,
                    "error.type" = "service_unavailable",
                    "compact_auto_meter_unavailable"
                );
                return None;
            }
        };
        Some(meter)
    }

    fn measure_with_meter(
        &self,
        payload: &AutoTurnStart,
        meter: &ServiceRef<ContextTokenMeterService>,
        model_window: Option<u64>,
    ) -> Option<(u64, u64)> {
        // TODO(design): LoopStage 轮次起点当前不带工具清单；工具定义 token 由 meter 侧兜底。
        let tools = Vec::new();
        let measured = meter.call(|service, _| {
            let tokens = service
                .api
                .get_token(
                    &payload.session_id,
                    &payload.messages,
                    &tools,
                    &payload.model,
                    true,
                )
                .map_err(|_| {
                    agent_telemetry::event!(
                        Debug,
                        "compact_auto_token_estimate_failed",
                        session_id = &payload.session_id,
                    );
                    tracing::debug!(
                        target: LOG_TARGET,
                        session_id = %payload.session_id,
                        "error.type" = "token_estimate",
                        "compact_auto_token_estimate_failed"
                    );
                })
                .ok()?;
            let context_window = match model_window {
                Some(window) => window,
                None => {
                    service
                        .api
                        .get_effective_context_window_size(&payload.session_id, &payload.model)
                        .map_err(|_| {
                            agent_telemetry::event!(
                                Debug,
                                "compact_auto_window_unavailable",
                                session_id = &payload.session_id,
                            );
                            tracing::debug!(
                                target: LOG_TARGET,
                                session_id = %payload.session_id,
                                "error.type" = "context_window",
                                "compact_auto_window_unavailable"
                            );
                        })
                        .ok()?
                        .context_window
                }
            };
            Some((tokens, context_window))
        });
        match measured {
            Ok(Some(measured)) => Some(measured),
            Ok(None) => None,
            Err(_) => {
                agent_telemetry::event!(
                    Debug,
                    "compact_auto_meter_call_failed",
                    session_id = &payload.session_id,
                );
                tracing::debug!(
                    target: LOG_TARGET,
                    session_id = %payload.session_id,
                    "error.type" = "service_call",
                    "compact_auto_meter_call_failed"
                );
                None
            }
        }
    }

    /// 通过模型运行时的会话作用域解析本轮模型；窗口未知时返回 `None`，由 meter 兜底。
    async fn query_resolved_model(
        &self,
        session_id: &SessionId,
    ) -> Option<(ModelRef, Option<u64>)> {
        let service = match self.run.get::<LlmRuntimeService>() {
            Ok(service) => service,
            Err(_) => {
                agent_telemetry::event!(
                    Debug,
                    "compact_auto_llm_runtime_unavailable",
                    session_id = &session_id,
                );
                tracing::debug!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    "error.type" = "service_unavailable",
                    "compact_auto_llm_runtime_unavailable"
                );
                return None;
            }
        };
        let mut context = model_call_context(session_id);
        let routes = core_runtime_services::llm::SessionModelRoutes::resolve(
            self.run.context(),
            &mut context,
        )
        .ok()?;
        let scope_context = context.clone();
        let session_id = session_id.clone();
        service
            .call_async(|service, _| async move {
                let api = match service.bind(context, routes.as_ref()) {
                    Ok(api) => api,
                    Err(_) => {
                        agent_telemetry::event!(
                            Debug,
                            "compact_auto_llm_bind_failed",
                            session_id = &session_id,
                        );
                        tracing::debug!(
                            target: LOG_TARGET,
                            session_id = %session_id,
                            "error.type" = "model_bind",
                            "compact_auto_llm_bind_failed"
                        );
                        return None;
                    }
                };
                let window = SessionModelFallback::Initial
                    .scope(&scope_context, api.model_context_window(None))
                    .await;
                match window {
                    Ok(window) => Some((window.model, Some(u64::from(window.context_window)))),
                    Err(_) => {
                        match SessionModelFallback::Initial
                            .scope(&scope_context, api.prepare_call(None, None))
                            .await
                        {
                            Ok(prepared) => {
                                let model = prepared.model_info.model.clone();
                                let window = prepared
                                    .model_info
                                    .capabilities
                                    .context_window
                                    .filter(|window| *window > 0);
                                Some((model, window.map(u64::from)))
                            }
                            Err(_) => None,
                        }
                    }
                }
            })
            .await
            .ok()
            .flatten()
    }

    fn publish_warning(&self, session_id: &SessionId, state: TokenWarningState) {
        if let Err(_publish) =
            self.run
                .context()
                .emit::<TokenWarningStateChangedEvent>(envelope_for::<
                    TokenWarningStateChangedEvent,
                    _,
                >(
                    session_id,
                    TokenWarningStateChangedArgs { state },
                ))
        {
            agent_telemetry::event!(
                Warn,
                "compact_auto_warning_publish_failed",
                session_id = &session_id,
            );
            tracing::warn!(
                target: LOG_TARGET,
                session_id = %session_id,
                "error.type" = "publish",
                "compact_auto_warning_publish_failed"
            );
        }
    }

    fn publish_started(&self, session_id: &SessionId, operation_id: &str) {
        if let Err(_publish) =
            self.run
                .context()
                .emit::<CompactionStartedEvent>(public_envelope_for::<CompactionStartedEvent, _>(
                    session_id,
                    CompactionStarted {
                        operation_id: operation_id.to_owned(),
                        trigger: CompactTrigger::Auto,
                    },
                ))
        {
            agent_telemetry::event!(
                Warn,
                "compact_auto_started_publish_failed",
                session_id = &session_id,
            );
            tracing::warn!(
                target: LOG_TARGET,
                session_id = %session_id,
                operation_id,
                "error.type" = "publish",
                "compact_auto_started_publish_failed"
            );
        }
    }

    async fn record_outcome(
        &self,
        session_id: &SessionId,
        operation_id: &str,
        pre_tokens: u64,
        outcome: Result<
            context_management_contracts::session_management::compact::CompactionCommitted,
            CompactionFailure,
        >,
    ) {
        let summary_text = match &outcome {
            Ok(committed) => Some(committed.summary_text.clone()),
            Err(_) => None,
        };
        let (reason, error, record) = classify_outcome(outcome);
        self.apply_tracking(session_id, record);
        self.publish_ended(
            session_id,
            operation_id,
            pre_tokens,
            reason,
            error,
            summary_text,
        )
        .await;
    }

    fn apply_tracking(&self, session_id: &SessionId, record: Option<bool>) {
        // 只在计数恰好跨过阈值的那一次记熔断打开，避免熔断打开后每轮都记一条。
        let opened = {
            let mut sessions = self.sessions();
            // 会话已关闭时不再重建状态，避免在途压缩把已清理的会话复活。
            let Some(state) = sessions.get_mut(session_id) else {
                return;
            };
            state.end_compaction();
            match record {
                Some(true) => {
                    state.record_success();
                    None
                }
                Some(false) => {
                    let before = state.consecutive_failures;
                    state.record_failure();
                    (before < MAX_CONSECUTIVE_FAILURES
                        && state.consecutive_failures >= MAX_CONSECUTIVE_FAILURES)
                        .then_some((state.consecutive_failures, MAX_CONSECUTIVE_FAILURES))
                }
                None => None,
            }
        };
        if let Some((consecutive_failures, max_failures)) = opened {
            agent_telemetry::event!(
                Warn,
                "compact_auto_breaker_opened",
                session_id = &session_id
            );
            tracing::warn!(
                target: LOG_TARGET,
                session_id = %session_id,
                consecutive_failures,
                max_failures,
                "compact_auto_breaker_opened"
            );
        }
    }

    async fn publish_ended(
        &self,
        session_id: &SessionId,
        operation_id: &str,
        pre_tokens: u64,
        reason: CompactionEndReason,
        error: Option<String>,
        summary_text: Option<String>,
    ) {
        // 摘要不做真实流式增量：提交完成后把整段摘要作为一条 delta，与 ended 一起发送。
        if let Some(text) = &summary_text {
            let delta = CompactionDelta {
                operation_id: operation_id.to_owned(),
                text: text.clone(),
            };
            if let Err(_publish) =
                self.run
                    .context()
                    .emit::<CompactionDeltaEvent>(public_envelope_for::<CompactionDeltaEvent, _>(
                        session_id, delta,
                    ))
            {
                agent_telemetry::event!(
                    Warn,
                    "compact_auto_delta_publish_failed",
                    session_id = &session_id,
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    operation_id,
                    "error.type" = "publish",
                    "compact_auto_delta_publish_failed"
                );
            }
        }
        let ended = CompactionEnded {
            operation_id: operation_id.to_owned(),
            message_id: None,
            reason,
            trigger: CompactTrigger::Auto,
            recent: None,
            error,
            pre_tokens: Some(pre_tokens),
            post_tokens: None,
            summary_text,
        };
        if let Err(_publish) =
            self.run
                .context()
                .emit::<CompactionEndedEvent>(public_envelope_for::<CompactionEndedEvent, _>(
                    session_id, ended,
                ))
        {
            agent_telemetry::event!(
                Warn,
                "compact_auto_ended_publish_failed",
                session_id = &session_id,
            );
            tracing::warn!(
                target: LOG_TARGET,
                session_id = %session_id,
                operation_id,
                "error.type" = "publish",
                "compact_auto_ended_publish_failed"
            );
        }
    }
}

fn classify_outcome(
    outcome: Result<CompactionCommitted, CompactionFailure>,
) -> (CompactionEndReason, Option<String>, Option<bool>) {
    match outcome {
        Ok(_) => (CompactionEndReason::Auto, None, Some(true)),
        Err(CompactionFailure::Aborted { .. }) => {
            // abort 不计入熔断计数。
            (CompactionEndReason::Aborted, None, None)
        }
        Err(CompactionFailure::Failed { kind, error, .. }) if kind == SESSION_NOT_FOUND_KIND => {
            // 会话不存在不是压缩失败：不计入熔断，否则拼错或已删除的 ID 会被永久熔断。
            (CompactionEndReason::Auto, Some(error), None)
        }
        Err(CompactionFailure::Failed { error, .. }) => {
            (CompactionEndReason::Auto, Some(error), Some(false))
        }
    }
}

fn model_call_context(session_id: &SessionId) -> CallContext {
    let request_id = Uuid::new_v4().to_string();
    let mut context = CallContext::new(
        RequestId::new(request_id.clone()),
        TraceId::new(request_id),
        Instant::now() + Duration::from_secs(5),
        SubjectId::new("compact-auto"),
    );
    context.session_id = Some(session_id.clone());
    context
}

/// 写入 `compact` 对象：保留上下文端点已填的字段（例如 `last_compacted_at`）。
fn set_compact(body: &mut serde_json::Value, available: bool, reason: Option<&str>) {
    let mut compact = body
        .get("compact")
        .cloned()
        .filter(serde_json::Value::is_object)
        .unwrap_or_else(|| serde_json::json!({}));
    compact["available"] = serde_json::Value::Bool(available);
    if let Some(reason) = reason {
        compact["reason"] = serde_json::Value::from(reason);
    }
    body["compact"] = compact;
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/compact_auto/tests.rs"]
mod tests;
