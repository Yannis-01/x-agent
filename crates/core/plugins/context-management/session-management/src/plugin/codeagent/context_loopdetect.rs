//! `context-loopdetect` 的 Cordis 适配入口：订阅模型请求 hook 做复读检测，命中时取消本次请求
//! 并以 hook 错误结束它，再通过续推询问要求宿主重试本轮。
//!
//! # 接线
//!
//! - `pre/model-request`（[`ModelRequestBeforeEvent`]）：登记本次请求的 Agent 与请求来源
//!   （`compact` 轮命中后不重试）。
//! - `model-chunk/received`（[`ModelChunkEvent`]）：`TextDelta` / `ReasoningDelta` 进入内容复读、
//!   `BlockCompleted` 的 `ToolUse` 进入工具复读；命中时先 `cancellation.cancel()` 打断在途请求，
//!   再以带 `error` 的输出结束本次模型请求，并发布 `loop.detected` 领域事件。
//! - `agent-runtime/loop-continuation-waterfall`（[`LoopContinuationWaterfall`]）：本轮因复读中止时
//!   返回续推，让宿主重试该轮；idle 超时与复读同时命中时改为终止恢复。
//! - `agent-runtime/loop-lifecycle`（[`LoopLifecycleWaterfall`]）：`BeforeTurnStart` 登记 Agent
//!   归属、为中止轮补齐合成 tool_result 并注入纠偏反馈；`AfterTurnEnd` 消费中止登记并驱动自愈；
//!   `BeforeLoopStart` 清理本轮检测中间态。
//! - `session-management/session/next/closed`（[`SessionClosedEvent`]）：释放会话状态与 Agent 归属。

use std::convert::Infallible;
use std::sync::Arc;

use agent_runtime_contracts::execution_and_scheduling::{Continuation, LoopErrorReason};
use agent_runtime_contracts::services::execution_and_scheduling::events::{
    LoopContinuationWaterfall, LoopLifecycleWaterfall,
};
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopContinuationInput, LoopLifecycleHook, LoopLifecycleStage,
};
use cac_llm_contracts::{
    ModelChunkArgs, ModelChunkEvent, ModelChunkOutput, ModelChunkView, ModelHookError,
    ModelRequestBeforeArgs, ModelRequestBeforeEvent,
};
use context_management_contracts::context::context_loopdetect::{
    ContentDeltaKind, ContextLoopdetectApi, LoopDetectedEvent, LoopDetectedSignal, LoopLevel,
    LoopRecoveryAction, LoopType, ModelOutputSignal,
};
use context_management_contracts::context::service::ContextLoopdetectService;
use context_management_contracts::session::service::{SessionClosedEvent, SessionService};
use context_management_contracts::{EventEnvelope, SessionEventEnvelope};
use cordis_plugin_sdk::{
    InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, ResourceError, Service,
};
use core_contracts::ErrorCategory;
use core_runtime_services::public_events::{
    ErasedMapping, EventMapping, EventVisibility, Notification, NotificationScope,
    PublicEventMappingService,
};
use model_access_contracts::inference::{ContentBlock, ReasoningDelta};

use crate::codeagent::context_loopdetect::ContextLoopdetect;
use crate::codeagent::event_envelope::envelope_for;
use crate::codeagent::event_envelope::unpack;

/// 命中复读时写入模型调用失败的错误码。
pub const LOOP_DETECTED_CODE: &str = "LOOP_DETECTED";

/// 续推请求的来源标识。
const CONTINUATION_SOURCE: &str = "context-loopdetect";

/// `context-loopdetect` 插件的装配错误。
#[derive(Debug, thiserror::Error)]
pub enum ContextLoopdetectPluginError {
    /// 监听器或服务资源发布失败。
    #[error("context-loopdetect resource registration failed")]
    Resource(#[from] ResourceError),
    /// 公开事件投影登记失败。
    #[error("context-loopdetect public event registration failed")]
    PublicEvents(#[source] std::io::Error),
}

/// `context-loopdetect` 的 Cordis 入口。
pub struct ContextLoopdetectPlugin;

impl Plugin for ContextLoopdetectPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = ContextLoopdetectPluginError;

    fn name(&self) -> &str {
        ContextLoopdetectService::NAME
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, (): &Self::Input) -> InjectSpec {
        // 检测依赖模型请求 hook 与 Agent 归属；会话服务可选：缺席时照常检测与中止，只是不注入
        // 纠偏反馈、不补齐合成 tool_result。
        InjectSpec::none().optional::<SessionService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        (): &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let session = context.service_snapshot::<SessionService>().ok();
        let detector = ContextLoopdetect::default();
        let detector = match session.clone() {
            Some(session) => detector.with_session(session),
            None => detector,
        };
        let root = context.context().clone();

        // 请求前：登记 Agent 与请求来源，`compact` 轮命中后不重试。
        context.on(Listener::<ModelRequestBeforeEvent>::around({
            let detector = detector.clone();
            move |_, args: ModelRequestBeforeArgs, next| {
                let detector = detector.clone();
                Box::pin(async move {
                    if let Some(call) = args.call.as_ref() {
                        // 路由键与会话归因保持一致：优先会话，缺省用 Agent。
                        let key = call
                            .metadata
                            .session_id
                            .as_deref()
                            .filter(|value| !value.is_empty())
                            .or_else(|| {
                                call.metadata
                                    .agent_id
                                    .as_deref()
                                    .filter(|value| !value.is_empty())
                            });
                        if let Some(key) = key {
                            let source = call.metadata.query_source.clone().unwrap_or_else(|| {
                                format!("{:?}", args.purpose).to_ascii_lowercase()
                            });
                            detector.bind_request_source(key, &source);
                        }
                    }
                    next.run(args).await
                })
            }
        })
        .options(ListenerOptions::global()))?;

        // 模型分片：内容增量与工具块进入检测；命中时先取消请求，再以 hook 错误结束它。
        context.on(Listener::<ModelChunkEvent>::around({
            let detector = detector.clone();
            let root = root.clone();
            move |_, args: ModelChunkArgs, next| {
                let detector = detector.clone();
                let root = root.clone();
                Box::pin(async move {
                    let Some(signal) = model_signal(&detector, &args) else {
                        return next.run(args).await;
                    };
                    let outcome = detector.on_model_output(
                        args.session_id.as_deref(),
                        args.agent_id.as_deref(),
                        &signal,
                    );
                    if let LoopRecoveryAction::Abort { level, loop_type } = outcome.action {
                        // 打断在途请求：适配器在分片边界观察取消令牌，立即结束流。
                        args.cancellation.cancel();
                        // 立即注入纠偏反馈：本轮可能不会再开新轮（L2 后引擎停止重试），
                        // 等到下一次 `BeforeTurnStart` 就来不及送达模型。
                        // 命中信号只在能解析出会话时产生（见 `on_model_output`），外层会话按同一规则解析。
                        let session = detector
                            .resolve_session(args.session_id.as_deref(), args.agent_id.as_deref());
                        if let Some(session_id) = session.as_ref() {
                            detector.flush_feedback(session_id).await;
                            detector.reset_after_abort(session_id);
                        }
                        if let (Some(session_id), Some(signal)) = (session.as_ref(), outcome.signal)
                        {
                            let _ =
                                root.emit::<LoopDetectedEvent>(
                                    envelope_for::<LoopDetectedEvent, _>(session_id, signal),
                                );
                        }
                        return Ok(loop_detected_output(level, loop_type));
                    }
                    next.run(args).await
                })
            }
        })
        .options(ListenerOptions::global()))?;

        // 续推询问：本轮因复读中止时要求重试；idle 超时与复读同时命中时终止恢复。
        context.on(Listener::<LoopContinuationWaterfall>::around({
            let detector = detector.clone();
            move |_, input: LoopContinuationInput, next| {
                let detector = detector.clone();
                Box::pin(async move {
                    let Some(error) = input.error.as_ref() else {
                        return next.run(input).await;
                    };
                    if is_idle_conflict(error.reason, &error.message) {
                        // idle 超时优先：按 idle 处理，不再恢复复读。
                        detector.terminate_recovery(&input.session_id);
                    } else if detector.should_retry(&input.session_id) {
                        return Ok(Continuation {
                            is_continue: true,
                            source: CONTINUATION_SOURCE.to_owned(),
                            reason: "output loop detected; retrying with corrective feedback"
                                .to_owned(),
                            input: None,
                        });
                    }
                    next.run(input).await
                })
            }
        })
        .options(ListenerOptions::global()))?;

        // 轮次生命周期：登记 Agent 归属、补齐合成结果与注入反馈、消费中止登记与清理中间态。
        context.on(Listener::<LoopLifecycleWaterfall>::around({
            let detector = detector.clone();
            let session = session.clone();
            move |_, hook: LoopLifecycleHook, next| {
                let detector = detector.clone();
                let session = session.clone();
                Box::pin(async move {
                    match hook.stage {
                        LoopLifecycleStage::BeforeLoopStart => {
                            detector.on_loop_start(&hook.session_id);
                        }
                        LoopLifecycleStage::BeforeTurnStart => {
                            let agent_id = hook.payload.agent_context.agent_id.clone();
                            if !agent_id.is_empty() {
                                detector.bind_agent(agent_id.as_str(), &hook.session_id);
                            }
                            if detector.should_retry(&hook.session_id) {
                                // 重试轮：补齐未执行工具的结果，再注入纠偏反馈；随后清除许可。
                                if let Some(session) = session.as_ref() {
                                    prepare_retry_turn(&detector, session, &hook.session_id).await;
                                }
                                detector.clear_retry(&hook.session_id);
                            }
                        }
                        LoopLifecycleStage::AfterTurnEnd => {
                            detector.on_turn_end(&hook.session_id);
                        }
                        LoopLifecycleStage::BeforeLoopEnd => {}
                    }
                    next.run(hook).await
                })
            }
        })
        .options(ListenerOptions::global()))?;

        // 会话关闭：释放该会话的检测状态与 Agent 归属。
        context.on(Listener::<SessionClosedEvent>::observer({
            let detector = detector.clone();
            move |_, envelope| {
                let (session_id, _) = unpack(envelope);
                detector.on_session_closed(&session_id);
                async { Ok(()) }
            }
        })
        .options(ListenerOptions::global()))?;

        context.provide(Arc::new(ContextLoopdetectService {
            api: Box::new(detector),
        }))?;
        // 传输适配器在场时登记 `loop.detected` 的公开投影；适配器缺席不影响检测本身。
        if let Ok(registry) = context.service_snapshot::<PublicEventMappingService>() {
            registry
                .register(&context, loop_detected_mappings())
                .map_err(ContextLoopdetectPluginError::PublicEvents)?;
        }
        Ok(())
    }
}

/// 重试轮开始：为中止轮未执行的工具调用补合成结果，并注入暂存的纠偏反馈。
async fn prepare_retry_turn(
    detector: &ContextLoopdetect,
    session: &SessionService,
    session_id: &context_management_contracts::SessionId,
) {
    if let Ok(view) = session.api.get_session_messages(session_id, None) {
        for message in detector.pending_tool_results(session_id, &view.messages) {
            if let Err(error) = session.api.append_message(session_id, message, None).await {
                tracing::warn!(
                    target: crate::codeagent::context_loopdetect::LOG_TARGET,
                    session_id = %session_id,
                    error = ?error,
                    "loop_skipped_tool_result_write_failed"
                );
            }
        }
    }
    if let Some(text) = detector.take_feedback(session_id) {
        detector.inject_feedback(session_id, &text).await;
    }
}

/// 是否 idle 超时与复读同时命中：按 idle 语义处理，不再恢复。
fn is_idle_conflict(reason: LoopErrorReason, message: &str) -> bool {
    if reason == LoopErrorReason::Transient {
        return true;
    }
    let lowered = message.to_ascii_lowercase();
    lowered.contains("idle") || lowered.contains("timeout")
}

/// `loop.detected` 的公开事件投影：宿主按会话路由，载荷只带命中摘要与重试次数。
fn loop_detected_mappings() -> Vec<ErasedMapping> {
    vec![
        EventMapping::<LoopDetectedEvent>::new(
            "loop_detected",
            &["loop.detected"],
            EventVisibility::Workspace,
            |envelope: &EventEnvelope<LoopDetectedSignal>| {
                let session_id = envelope.session_id();
                let signal = &envelope.properties;
                Some(Notification {
                    event_type: "loop.detected",
                    scope: NotificationScope::Session {
                        session_id: session_id.as_str().to_owned(),
                    },
                    parent_session_id: None,
                    payload: serde_json::json!({
                        "sessionID": session_id.as_str(),
                        "message": signal.message,
                        "level": signal.level.as_str(),
                        "retryCount": signal.retry_count,
                        "detail": signal.detail,
                        "count": signal.count,
                    }),
                })
            },
        )
        .into(),
    ]
}

/// 把模型分片归一成本插件的输出信号；无关分片返回 `None`。
fn model_signal(detector: &ContextLoopdetect, args: &ModelChunkArgs) -> Option<ModelOutputSignal> {
    // 内容检测的"一段输出"以模型请求为边界；请求键在 `pre/model-request` 推进。
    let route = args
        .session_id
        .as_deref()
        .filter(|value| !value.is_empty())
        .or(args.agent_id.as_deref())
        .unwrap_or_default();
    let message_key = detector.current_request_key(route);
    match &args.chunk {
        ModelChunkView::TextDelta { text, .. } if !text.is_empty() => {
            Some(ModelOutputSignal::Content {
                kind: ContentDeltaKind::Text,
                message_key,
                delta: text.clone(),
            })
        }
        ModelChunkView::ReasoningDelta {
            delta: ReasoningDelta::Thinking { text, .. },
            ..
        } if !text.is_empty() => Some(ModelOutputSignal::Content {
            kind: ContentDeltaKind::Thinking,
            message_key,
            delta: text.clone(),
        }),
        ModelChunkView::BlockCompleted {
            block: ContentBlock::ToolUse { name, input, .. },
            ..
        } => Some(ModelOutputSignal::ToolCall {
            name: name.clone(),
            input: input.clone(),
        }),
        _ => None,
    }
}

/// 命中后的 hook 输出：以 `Validation` 类别的自定义错误结束本次模型请求。
fn loop_detected_output(level: LoopLevel, loop_type: LoopType) -> ModelChunkOutput {
    ModelChunkOutput {
        error: Some(
            ModelHookError::new(
                LOOP_DETECTED_CODE,
                format!(
                    "{} repetition detected ({})",
                    loop_type.as_str(),
                    level.as_str()
                ),
            )
            .with_category(ErrorCategory::Validation),
        ),
        ..Default::default()
    }
}
