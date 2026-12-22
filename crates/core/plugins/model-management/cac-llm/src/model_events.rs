use agent_runtime_contracts::{
    execution_and_scheduling::{ErrorPhase, LoopOutcome},
    services::execution_and_scheduling::events::{
        AgentCompletedEvent, LoopLlmRequestPreArgs, LoopLlmRequestPreWaterfall,
    },
};
use cac_llm_contracts::{
    events::{envelope, model_session_binding, tag_model_session},
    request_log::{AttemptEvent, AttemptObserver, with_attempt_observer},
};
use cordis_plugin_sdk::{Listener, ListenerOptions, PluginRunContext};
use core_contracts::{CallContext, ErrorCategory, ModelRef, SessionId};
use futures_util::StreamExt;
use model_access_contracts::events::{
    ModelCallResult, QueueStatusChanged, QueueStatusChangedEvent, RecoveryMode,
    SessionModelRequestFailed, SessionModelRequestFailedEvent, SessionModelResultReady,
    SessionModelResultReadyEvent, SessionRetryScheduled, SessionRetryScheduledEvent,
    StreamingFallback, StreamingFallbackEvent, ThinkingChanged, ThinkingChangedEvent,
};
use model_access_contracts::inference::{Chunk, ChunkStream};
use model_providers_contracts::events::{
    CatalogEmpty, CatalogEmptyEvent, CatalogEmptyReason, PermissionLossReason,
    SessionModelPermissionLost, SessionModelPermissionLostEvent, SessionModelPermissionRestored,
    SessionModelPermissionRestoredEvent,
};
use model_selection_contracts::events::SessionModelChangedEvent;
use std::sync::Arc;
use std::{
    collections::HashMap,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
};

#[cfg(test)]
#[path = "../tests/unit/model_events.rs"]
mod tests;

#[derive(Clone)]
pub(crate) struct ModelNotifications {
    publisher: PluginRunContext,
    sessions: Arc<Mutex<HashMap<String, Availability>>>,
    requests: Arc<Mutex<Requests>>,
    binding: Option<core_runtime_services::event_scopes::EventScopeBinding>,
}

// One active turn per (session, run). Each new request supersedes a recovered failure.
type Requests = HashMap<(String, String), Submitted>;

struct Submitted {
    request_id: core_contracts::RequestId,
    turn_id: core_contracts::TurnId,
    failure: Option<SessionModelRequestFailed>,
}

#[derive(Default)]
struct Availability {
    empty: bool,
    lost: Option<(ModelRef, PermissionLossReason)>,
}

impl ModelNotifications {
    pub(crate) fn new(publisher: PluginRunContext) -> std::io::Result<Self> {
        use context_management_contracts::session::service::SessionClosedEvent;
        let sessions = Arc::new(Mutex::new(HashMap::<String, Availability>::new()));
        let requests = Arc::new(Mutex::new(Requests::new()));
        let submitted = requests.clone();
        publisher
            .on(Listener::<LoopLlmRequestPreWaterfall>::around(
                move |_, args: LoopLlmRequestPreArgs, next| {
                    let key = (args.session_id.to_string(), args.run_id.to_string());
                    let request = Submitted {
                        request_id: args.request.request_id.clone(),
                        turn_id: args.turn_id.clone(),
                        failure: None,
                    };
                    let submitted = submitted.clone();
                    Box::pin(async move {
                        let result = next.run(args).await?;
                        if !result.abort && result.error.is_none() {
                            submitted.lock().unwrap().insert(key, request);
                        }
                        Ok(result)
                    })
                },
            )
            .options(ListenerOptions::global()))
            .map_err(std::io::Error::other)?;
        let completed = requests.clone();
        let output = publisher.clone();
        publisher
            .on(
                Listener::<AgentCompletedEvent>::observer_sync(move |_, event| {
                    let Some(session) = event.session_id.as_ref() else {
                        return Ok(());
                    };
                    let run = &event.properties;
                    if run.identity.session_id.as_str() != session {
                        return Ok(());
                    }
                    let key = (session.clone(), run.run_id.to_string());
                    let Some(request) = completed.lock().unwrap().remove(&key) else {
                        return Ok(());
                    };
                    // The error history also contains failures recovered in earlier turns.
                    if run.outcome == LoopOutcome::Failed
                        && !run.abort_requested
                        && let Some(last) = run.errors.last()
                        && last.phase == ErrorPhase::ModelRequest
                        && last.turn_id.as_ref() == Some(&request.turn_id)
                        && let Some(payload) = request.failure
                    {
                        let failure =
                            envelope::<SessionModelRequestFailedEvent, _>("cac-llm", payload)
                                .with_visibility(SessionModelRequestFailedEvent::VISIBILITY)
                                .with_session_id(session.clone());
                        let _ = output.emit::<SessionModelRequestFailedEvent>(failure);
                    }
                    Ok(())
                })
                .options(ListenerOptions::global()),
            )
            .map_err(std::io::Error::other)?;
        let closing = requests.clone();
        let closed = sessions.clone();
        publisher
            .on(
                Listener::<SessionClosedEvent>::observer_sync(move |_, event| {
                    if let Some(id) = event.session_id.as_deref() {
                        closing
                            .lock()
                            .unwrap()
                            .retain(|(session, _), _| session != id);
                        closed
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .remove(id);
                    }
                    Ok(())
                })
                .options(ListenerOptions::global()),
            )
            .map_err(std::io::Error::other)?;
        let changed = sessions.clone();
        publisher
            .on(
                Listener::<SessionModelChangedEvent>::observer_sync(move |_, event| {
                    if let Some(id) = event.session_id.as_deref()
                        && let Some(state) = changed
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .get_mut(id)
                    {
                        state.lost = None;
                    }
                    Ok(())
                })
                .options(ListenerOptions::global()),
            )
            .map_err(std::io::Error::other)?;
        Ok(Self {
            publisher,
            sessions,
            requests,
            binding: None,
        })
    }

    pub(crate) fn for_session(mut self, id: Option<&SessionId>) -> Self {
        self.binding =
            id.and_then(|id| model_session_binding(&self.publisher.context().root(), id.as_str()));
        self
    }

    // Delayed completions must not update the availability of a replacement session.
    fn is_current(&self, id: &SessionId) -> bool {
        self.binding.as_ref().is_none_or(|bound| {
            model_session_binding(&self.publisher.context().root(), id.as_str())
                .is_some_and(|current| bound.scope() == current.scope())
        })
    }

    pub(crate) fn catalog_available(&self, session: &SessionId) {
        if !self.is_current(session) {
            return;
        }
        if let Some(state) = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_mut(session.as_str())
        {
            state.empty = false;
        }
    }

    pub(crate) fn empty(&self, session: &SessionId) {
        if !self.is_current(session) {
            return;
        }
        let mut sessions = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let state = sessions.entry(session.to_string()).or_default();
        if std::mem::replace(&mut state.empty, true) {
            return;
        }
        drop(sessions);
        let event = envelope::<CatalogEmptyEvent, _>(
            "cac-llm",
            CatalogEmpty {
                reason: CatalogEmptyReason::CatalogFetchFailed,
                message: "无法获取模型目录，请重新登录后重试。".into(),
            },
        )
        .with_visibility(CatalogEmptyEvent::VISIBILITY)
        .with_session_id(session.to_string());
        let event = tag_model_session(event, self.binding.as_ref());
        let _ = self.publisher.emit::<CatalogEmptyEvent>(event);
    }

    pub(crate) fn lost(&self, session: &SessionId, model: &ModelRef, reason: PermissionLossReason) {
        if !self.is_current(session) {
            return;
        }
        let mut sessions = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let state = sessions.entry(session.to_string()).or_default();
        if state
            .lost
            .as_ref()
            .is_some_and(|(previous, _)| previous == model)
        {
            return;
        }
        state.lost = Some((model.clone(), reason));
        drop(sessions);
        let event = envelope::<SessionModelPermissionLostEvent, _>(
            "cac-llm",
            SessionModelPermissionLost {
                model: model.model_id.clone(),
                reason,
                message: match reason {
                    PermissionLossReason::ModelNotInCatalog => {
                        "当前模型已不在目录中，请重新选择模型。"
                    }
                    PermissionLossReason::PermissionLost => {
                        "当前模型的访问权限已失效，请检查登录状态或重新选择模型。"
                    }
                }
                .into(),
            },
        )
        .with_visibility(SessionModelPermissionLostEvent::VISIBILITY)
        .with_session_id(session.to_string());
        let event = tag_model_session(event, self.binding.as_ref());
        let _ = self
            .publisher
            .emit::<SessionModelPermissionLostEvent>(event);
    }

    pub(crate) fn available(&self, session: &SessionId, model: &ModelRef, successful_call: bool) {
        if !self.is_current(session) {
            return;
        }
        let mut sessions = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(state) = sessions.get_mut(session.as_str()) else {
            return;
        };
        state.empty = false;
        let Some((previous, reason)) = &state.lost else {
            return;
        };
        // A catalog hit alone cannot prove a rejected credential now works.
        if previous.model_id != model.model_id
            || (previous.provider_id.is_some() && previous.provider_id != model.provider_id)
            || (!successful_call && *reason == PermissionLossReason::PermissionLost)
        {
            return;
        }
        state.lost = None;
        drop(sessions);
        let event = envelope::<SessionModelPermissionRestoredEvent, _>(
            "cac-llm",
            SessionModelPermissionRestored {
                model: model.model_id.clone(),
            },
        )
        .with_visibility(SessionModelPermissionRestoredEvent::VISIBILITY)
        .with_session_id(session.to_string());
        let event = tag_model_session(event, self.binding.as_ref());
        let _ = self
            .publisher
            .emit::<SessionModelPermissionRestoredEvent>(event);
    }
}

tokio::task_local! {
    static ACTIVE_MODEL_CALL: SessionModelEvents;
}

pub(crate) fn session_call_active() -> bool {
    ACTIVE_MODEL_CALL.try_with(|_| ()).is_ok()
}

pub(crate) fn report_streaming_fallback() {
    let _ = ACTIVE_MODEL_CALL.try_with(|call| {
        if call.fallback.swap(true, Ordering::Relaxed) {
            return;
        }
        agent_telemetry::event!(
            Warn,
            "model_streaming_fallback",
            session_id = call.session_id.as_str(),
            model = true,
        );
        let event = envelope::<StreamingFallbackEvent, _>(
            "cac-llm",
            StreamingFallback {
                model_request_id: call.model_request_id.clone(),

                attempt_id: call.attempt.load(Ordering::Relaxed),
                recovery_mode: RecoveryMode::NonStreaming,
                reason: "gateway_returned_json".into(),
            },
        )
        .with_visibility(StreamingFallbackEvent::VISIBILITY)
        .with_session_id(call.session_id.to_string());
        let event = tag_model_session(event, call.notifications.binding.as_ref());
        let _ = call
            .notifications
            .publisher
            .emit::<StreamingFallbackEvent>(event);
    });
}

/// Identifies a single model call across retry decisions and its final result.
#[derive(Clone)]
pub(super) struct SessionModelEvents {
    notifications: ModelNotifications,
    session_id: SessionId,
    pub(super) model_request_id: String,
    request_id: core_contracts::RequestId,
    model: ModelRef,
    attempt: Arc<AtomicU32>,
    fallback: Arc<AtomicBool>,
}

impl SessionModelEvents {
    pub(super) fn for_call(
        notifications: ModelNotifications,
        context: &CallContext,
        model: ModelRef,
    ) -> Option<Self> {
        Some(Self {
            notifications,
            session_id: context.session_id.clone()?,
            model_request_id: uuid::Uuid::new_v4().to_string(),
            request_id: context.request_id.clone(),
            model,
            attempt: Arc::new(AtomicU32::new(0)),
            fallback: Arc::new(AtomicBool::new(false)),
        })
    }

    pub(super) fn observe_retries(&self, mut source: ChunkStream) -> ChunkStream {
        let call = self.clone();
        let observer: AttemptObserver = Arc::new(move |observation| {
            let decision = match observation {
                AttemptEvent::Start => {
                    call.attempt.fetch_add(1, Ordering::Relaxed);
                    return;
                }
                AttemptEvent::RetryScheduled(decision) => decision,
                _ => return,
            };
            // A hook may already have replayed the request inside the adapter.
            let retry_number = call.attempt.load(Ordering::Relaxed);
            let remaining = decision.max_retries.saturating_sub(decision.retry_number);
            let event = envelope::<SessionRetryScheduledEvent, _>(
                "cac-llm",
                SessionRetryScheduled {
                    model_request_id: call.model_request_id.clone(),
                    retry_number,
                    max_retries: retry_number.saturating_add(remaining),
                    delay_ms: u64::try_from(decision.delay.as_millis()).unwrap_or(u64::MAX),
                    error_category: decision.error_category,
                },
            )
            .with_visibility(SessionRetryScheduledEvent::VISIBILITY)
            .with_session_id(call.session_id.to_string());
            agent_telemetry::event!(
                Warn,
                "model_retry_scheduled",
                session_id = call.session_id.as_str(),
                retry_number = event.properties.retry_number,
                retry_delay_ms = event.properties.delay_ms,
                model = true,
            );
            let event = tag_model_session(event, call.notifications.binding.as_ref());
            let _ = call
                .notifications
                .publisher
                .emit::<SessionRetryScheduledEvent>(event);
        });
        let active = self.clone();
        Box::pin(async_stream::stream! {
            let mut queue = QueueNotifications::new(
                active.notifications.publisher.clone(),
                active.model_request_id.clone(),
                active.session_id.clone(),
            );
            while let Some(chunk) = ACTIVE_MODEL_CALL
                .scope(active.clone(), with_attempt_observer(observer.clone(), source.next()))
                .await
            {
                if let Chunk::Extension { kind, payload, .. } = &chunk
                    && kind == "queue.status_changed"
                    && let Some(count) = payload["queueCount"].as_u64().and_then(|n| u32::try_from(n).ok())
                    && let Some(wait) = payload["estimatedWaitSeconds"].as_u64() {
                    queue.update(count, wait);
                }
                yield chunk;
            }
        })
    }

    pub(super) fn observe_result(self, mut source: ChunkStream) -> ChunkStream {
        Box::pin(async_stream::stream! {
            while let Some(chunk) = source.next().await {
                if let Chunk::Finish(outcome) = &chunk {
                    match outcome {
                        Ok(reply) => {
                            self.notifications.available(&self.session_id, &self.model, true);
                            self.publish_result(ModelCallResult::Succeeded {
                                message_id: reply.message_id.clone(),
                                content: reply.content.clone(),
                                usage: reply.usage,
                                stop_reason: reply.finish.clone(),
                            });
                        }
                        Err(error) if error.category == ErrorCategory::Cancelled => {}
                        Err(error) => {
                            if matches!(error.status_code, Some(401 | 403)) {
                                self.notifications.lost(&self.session_id, &self.model, PermissionLossReason::PermissionLost);
                            }
                            let public = error.to_public_error();
                            self.stage_failure(error.category, public.message);
                            self.publish_result(ModelCallResult::Failed(public));
                        }
                    }
                    yield chunk;
                    return;
                }
                yield chunk;
            }
        })
    }

    fn stage_failure(&self, error_category: ErrorCategory, message: &str) {
        if !self.notifications.is_current(&self.session_id) {
            return;
        }
        // The pre-request hook owns the run/turn association. Trace IDs are opaque.
        let mut submitted = self.notifications.requests.lock().unwrap();
        let mut matches = submitted.iter_mut().filter(|((session, _), request)| {
            session == self.session_id.as_str() && request.request_id == self.request_id
        });
        if let Some((_, request)) = matches.next()
            && matches.next().is_none()
        {
            request.failure = Some(SessionModelRequestFailed {
                model_request_id: self.model_request_id.clone(),
                attempt_count: self.attempt.load(Ordering::Relaxed),
                error_category,
                error_message: message.to_owned(),
            });
        }
    }

    fn publish_result(&self, result: ModelCallResult) {
        let event = envelope::<SessionModelResultReadyEvent, _>(
            "cac-llm",
            SessionModelResultReady {
                model_request_id: self.model_request_id.clone(),
                model_id: self.model.model_id.clone(),
                result,
            },
        )
        .with_visibility(SessionModelResultReadyEvent::VISIBILITY)
        .with_session_id(self.session_id.to_string());
        let event = tag_model_session(event, self.notifications.binding.as_ref());
        let _ = self
            .notifications
            .publisher
            .emit::<SessionModelResultReadyEvent>(event);
    }
}

/// Owned by a queue driver for one request. Repeated polling of an identical
/// position is not a change. A background driver need not have a session.
pub struct QueueNotifications {
    publisher: PluginRunContext,
    model_request_id: String,
    origin: QueueOrigin,
    last: Option<(u32, u64)>,
}

enum QueueOrigin {
    Session(SessionId),
    Workspace(String),
}

impl QueueNotifications {
    pub fn new(
        publisher: PluginRunContext,
        model_request_id: String,
        session_id: SessionId,
    ) -> Self {
        Self {
            publisher,
            model_request_id,
            origin: QueueOrigin::Session(session_id),
            last: None,
        }
    }

    pub fn for_workspace(
        publisher: PluginRunContext,
        model_request_id: String,
        workspace: String,
    ) -> Self {
        Self {
            publisher,
            model_request_id,
            origin: QueueOrigin::Workspace(workspace),
            last: None,
        }
    }

    pub fn update(&mut self, queue_count: u32, estimated_wait_seconds: u64) {
        let status = (queue_count, estimated_wait_seconds);
        if self.last.replace(status) == Some(status) {
            return;
        }
        let event = envelope::<QueueStatusChangedEvent, _>(
            "cac-llm-enterprise",
            QueueStatusChanged {
                model_request_id: self.model_request_id.clone(),

                queue_count,
                estimated_wait_seconds,
            },
        )
        .with_visibility(QueueStatusChangedEvent::VISIBILITY);
        let event = match &self.origin {
            QueueOrigin::Session(id) => event.with_session_id(id.to_string()),
            QueueOrigin::Workspace(path) => event.with_workspace(path.clone()),
        };
        let _ = self.publisher.emit::<QueueStatusChangedEvent>(event);
    }
}

/// Called by the settings writer after a committed session change. Per-call
/// overrides and catalog defaults have no bearing on this notification.
pub(crate) fn thinking_saved(
    publisher: &PluginRunContext,
    session_id: &SessionId,
    previous: bool,
    thinking_enabled: bool,
) {
    if previous == thinking_enabled {
        return;
    }
    let event =
        envelope::<ThinkingChangedEvent, _>("cac-llm", ThinkingChanged { thinking_enabled })
            .with_visibility(ThinkingChangedEvent::VISIBILITY)
            .with_session_id(session_id.to_string());
    let _ = publisher.emit::<ThinkingChangedEvent>(event);
}
