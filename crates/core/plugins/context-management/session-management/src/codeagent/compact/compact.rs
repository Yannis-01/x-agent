use std::collections::BTreeMap;
use std::future::Future;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use context_management_contracts::BoxFuture;
use context_management_contracts::DecisionAction;
use context_management_contracts::context::service::ContextService;
use context_management_contracts::pending_deps::QuerySource;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{
    Message, MessageBlock, MessageId, MessageKind, MessageRange, MessageRevision, MessageRole,
    MessageView, MessageWriteError, ReplaceMessageError, SessionError,
};
use context_management_contracts::session_management::compact::{
    CompactApi, CompactBoundary, CompactDirection, CompactEngine, CompactError, CompactRequest,
    CompactionCommitted, CompactionFailure, CompactionResult, PostCompactDecision,
    PostCompactPayload, PreCompactDecision, PreCompactPayload, SessionCompacted,
};
use context_management_contracts::session_management::service::compact::{
    CompactBoundaryEvent, CompactPostCompactEvent, CompactPreCompactEvent, SessionCompactedEvent,
};
use cordis_plugin_sdk::{CallbackError, PluginRunContext};
use core_contracts::{CancellationToken, SessionId};
use tracing::Instrument;
use uuid::Uuid;

use crate::codeagent::context::adapter_messages;

const LOG_TARGET: &str = "codeagent_compact";
const COMMIT_RETRIES: usize = 40;
const COMMIT_RETRY_DELAY: Duration = Duration::from_millis(50);

/// 获取会话上下文，调用已注册的压缩引擎，并记录摘要生成结果。
#[derive(Clone)]
pub struct Compact {
    engine: Arc<OnceLock<Box<dyn CompactEngine>>>,
    run: PluginRunContext,
}

impl Compact {
    pub fn new(run: PluginRunContext) -> Self {
        Self {
            engine: Arc::new(OnceLock::new()),
            run,
        }
    }

    /// 服务重启后，旧会话只存在于转录里；压缩前先按需恢复并登记会话。
    async fn ensure_session_open(&self, session_id: &SessionId) -> Result<(), CompactError> {
        let session = self.run.get::<SessionService>().map_err(|error| {
            CompactError::Engine(format!("session service unavailable: {error}"))
        })?;
        let sid = session_id.clone();
        let read = session
            .call_async(
                move |service, _| async move { service.api.get_session_messages(&sid, None) },
            )
            .await
            .map_err(|error| CompactError::Engine(format!("session read failed: {error}")))?;
        match read {
            Ok(_) => Ok(()),
            Err(SessionError::NotFound) => {
                let sid = session_id.clone();
                session
                    .call_async(move |service, _| async move {
                        service.api.open_session(&sid, None).await
                    })
                    .await
                    .map_err(|error| {
                        CompactError::Engine(format!("session restore failed: {error}"))
                    })?
                    .map_err(map_session_error)?;
                Ok(())
            }
            Err(error) => Err(map_session_error(error)),
        }
    }

    async fn session_messages(&self, session_id: &SessionId) -> Result<MessageView, CompactError> {
        let session = self.run.get::<SessionService>().map_err(|error| {
            CompactError::Engine(format!("session service unavailable: {error}"))
        })?;
        let sid = session_id.clone();
        session
            .call_async(
                move |service, _| async move { service.api.get_session_messages(&sid, None) },
            )
            .await
            .map_err(|error| CompactError::Engine(format!("session read failed: {error}")))?
            .map_err(map_session_error)
    }

    /// 引擎产摘要后，把摘要和压缩边界写回会话；写入使用读取时的修订做乐观校验。
    async fn compact_and_commit(
        &self,
        session_id: &SessionId,
        request: CompactRequest,
        operation_id: &str,
    ) -> Result<CompactionCommitted, CompactError> {
        check_request(request.deadline, &request.cancellation)?;
        self.ensure_session_open(session_id).await?;
        let CompactRequest {
            operation_id: _,
            trigger,
            custom_instructions,
            message_id,
            direction,
            model,
            deadline,
            cancellation,
        } = request;
        let session = self.run.get::<SessionService>().map_err(|error| {
            CompactError::Engine(format!("session service unavailable: {error}"))
        })?;
        let view = self.session_messages(session_id).await?;
        if view.messages.len() < 2 {
            return Err(CompactError::NotEnoughMessages);
        }
        let (start, end) = compaction_range(&view.messages, direction, message_id.as_ref())?;
        let range = MessageRange {
            start: view.messages[start].id.clone(),
            end: view.messages[end].id.clone(),
        };
        // 引擎跑之前把选择权交给插件：`pre/compact` 可以中止，也可以改写摘要指令。
        let pre_decision = self
            .run
            .context()
            .waterfall::<CompactPreCompactEvent, _, _>(
                PreCompactPayload {
                    session_id: session_id.clone(),
                    messages: view.messages.clone(),
                    model: model.clone(),
                    trigger,
                    custom_instructions: custom_instructions.clone(),
                    query_source: QuerySource("compact".to_owned()),
                },
                |payload| async move {
                    Ok::<_, CallbackError>(PreCompactDecision {
                        action: DecisionAction::Final,
                        custom_instructions_override: payload.custom_instructions,
                        strategy_override: None,
                        additional_keep_config: None,
                    })
                },
            )
            .await
            .map_err(|error| CompactError::Engine(format!("pre/compact hook failed: {error:?}")))?;
        if pre_decision.action == DecisionAction::Abort {
            return Err(CompactError::Aborted);
        }
        let custom_instructions = pre_decision
            .custom_instructions_override
            .or(custom_instructions);
        let rerun_message_id = message_id.clone();
        let engine_request = CompactRequest {
            operation_id: operation_id.to_owned(),
            trigger,
            custom_instructions,
            message_id: message_id.clone(),
            direction,
            model: model.clone(),
            deadline,
            cancellation: cancellation.clone(),
        };
        let mut raw_summary = self.run_engine(session_id, engine_request).await?;
        check_request(deadline, &cancellation)?;
        // 候选结果已出、尚未落库：`post/compact` 可以中止，或用新指令重跑一次引擎。
        let post_decision = self
            .run
            .context()
            .waterfall::<CompactPostCompactEvent, _, _>(
                PostCompactPayload {
                    session_id: session_id.clone(),
                    messages: view.messages.clone(),
                    model: model.clone(),
                    trigger,
                    query_source: QuerySource("compact".to_owned()),
                    candidate: CompactionResult {
                        boundary_marker: boundary_message(operation_id),
                        summary_messages: vec![summary_message(operation_id, &raw_summary)],
                        attachments: Vec::new(),
                        hook_results: Vec::new(),
                        messages_to_keep: None,
                        pre_compact_token_count: 0,
                        post_compact_token_count: 0,
                        true_post_compact_token_count: 0,
                        trigger,
                        messages_summarized: (end - start + 1) as u32,
                        direction,
                        raw_summary: raw_summary.clone(),
                    },
                },
                |_payload| async move {
                    Ok::<_, CallbackError>(PostCompactDecision {
                        action: DecisionAction::Final,
                        custom_instructions_override: None,
                        strategy_override: None,
                        additional_keep_config: None,
                    })
                },
            )
            .await
            .map_err(|error| {
                CompactError::Engine(format!("post/compact hook failed: {error:?}"))
            })?;
        if post_decision.action == DecisionAction::Abort {
            return Err(CompactError::Aborted);
        }
        if let Some(instructions) = post_decision.custom_instructions_override {
            raw_summary = self
                .run_engine(
                    session_id,
                    CompactRequest {
                        operation_id: operation_id.to_owned(),
                        trigger,
                        custom_instructions: Some(instructions),
                        message_id: rerun_message_id,
                        direction,
                        model: model.clone(),
                        deadline,
                        cancellation: cancellation.clone(),
                    },
                )
                .await?;
            check_request(deadline, &cancellation)?;
        }
        if post_decision.strategy_override.is_some()
            || post_decision.additional_keep_config.is_some()
        {
            tracing::warn!(
                target: LOG_TARGET,
                session_id = %session_id,
                "compact_hook_overrides_ignored"
            );
        }
        let messages = vec![
            boundary_message(operation_id),
            summary_message(operation_id, &raw_summary),
        ];
        for attempt in 0..=COMMIT_RETRIES {
            // 正常回合可能在摘要生成期间继续追加消息；用最新修订重试替换已选定的区间。
            let current = self.session_messages(session_id).await?;
            let expected = current.revision.clone();
            let sid = session_id.clone();
            let range = range.clone();
            let messages = messages.clone();
            let replaced = session
                .call_async(move |service, _| {
                    let range = range.clone();
                    let messages = messages.clone();
                    async move {
                        service
                            .api
                            .replace_message(&sid, range, messages, Some(expected))
                            .await
                    }
                })
                .await
                .map_err(|error| CompactError::Engine(format!("session write failed: {error}")))?
                .map_err(map_replace_error);
            match replaced {
                Ok(_) => break,
                Err(CompactError::RevisionConflict) if attempt < COMMIT_RETRIES => {
                    tokio::time::sleep(COMMIT_RETRY_DELAY).await;
                }
                Err(error) => return Err(error),
            }
        }

        let sid = session_id.clone();
        let committed = session
            .call_async(
                move |service, _| async move { service.api.get_session_messages(&sid, None) },
            )
            .await
            .map_err(|error| CompactError::Engine(format!("session read failed: {error}")))?
            .map_err(map_session_error)?;
        Ok(CompactionCommitted {
            revision: committed.revision,
            operation_id: operation_id.to_owned(),
            summary_text: raw_summary,
        })
    }

    fn publish_committed(
        &self,
        session_id: &SessionId,
        operation_id: &str,
        revision: &MessageRevision,
    ) {
        let context = self.run.context();
        if let Err(error) = context.emit::<SessionCompactedEvent>(SessionCompacted {
            session_id: session_id.clone(),
            operation_id: operation_id.to_owned(),
            revision: revision.clone(),
        }) {
            tracing::warn!(target: LOG_TARGET, error = ?error, "session_compacted_publish_failed");
        }
        if let Err(error) = context.emit::<CompactBoundaryEvent>(CompactBoundary {
            session_id: session_id.clone(),
            operation_id: operation_id.to_owned(),
        }) {
            tracing::warn!(target: LOG_TARGET, error = ?error, "compact_boundary_publish_failed");
        }
    }
}

impl CompactApi for Compact {
    fn request_compaction<'a>(
        &'a self,
        session_id: &'a SessionId,
        request: CompactRequest,
    ) -> BoxFuture<'a, Result<CompactionCommitted, CompactionFailure>> {
        let operation_id = request.operation_id.clone();
        let span = tracing::info_span!(
            target: LOG_TARGET,
            "request_compaction",
            session_id = %session_id,
            operation_id = %operation_id,
            trigger = ?request.trigger,
            direction = ?request.direction,
        );
        Box::pin(
            async move {
                tracing::info!(target: LOG_TARGET, "compaction_requested");
                match self
                    .compact_and_commit(session_id, request, &operation_id)
                    .await
                {
                    Ok(committed) => {
                        self.publish_committed(session_id, &operation_id, &committed.revision);
                        Ok(committed)
                    }
                    Err(CompactError::Aborted) => {
                        tracing::info!(target: LOG_TARGET, "compaction_aborted");
                        Err(CompactionFailure::Aborted { operation_id })
                    }
                    Err(error) => {
                        tracing::warn!(
                            target: LOG_TARGET,
                            error = ?error,
                            "compaction_failed"
                        );
                        Err(CompactionFailure::Failed {
                            error: format!("{error:?}"),
                            operation_id,
                        })
                    }
                }
            }
            .instrument(span),
        )
    }

    fn generate_summary<'a>(
        &'a self,
        session_id: &'a SessionId,
        request: CompactRequest,
    ) -> BoxFuture<'a, Result<String, CompactError>> {
        let span = tracing::info_span!(
            target: LOG_TARGET,
            "generate_summary",
            session_id = %session_id,
            operation_id = %uuid::Uuid::new_v4(),
            trigger = ?request.trigger,
            direction = ?request.direction,
        );
        Box::pin(self.generate(session_id, request).instrument(span))
    }

    fn register_engine(&self, engine: Box<dyn CompactEngine>) -> Result<(), CompactError> {
        match self.engine.set(engine) {
            Ok(()) => {
                tracing::info!(target: LOG_TARGET, "compaction_engine_registered");
                Ok(())
            }
            Err(_) => {
                tracing::warn!(target: LOG_TARGET, "compaction_engine_already_registered");
                Err(CompactError::EngineAlreadyRegistered)
            }
        }
    }
}

impl Compact {
    async fn generate(
        &self,
        session_id: &SessionId,
        request: CompactRequest,
    ) -> Result<String, CompactError> {
        check_request(request.deadline, &request.cancellation)?;
        tracing::info!(target: LOG_TARGET, "compaction_summary_started");
        let started = Instant::now();
        let result = self.run_engine(session_id, request).await;
        tracing::info!(
            target: LOG_TARGET,
            duration_ms = started.elapsed().as_millis() as u64,
            ok = result.is_ok(),
            "compaction_summary_finished",
        );
        result
    }

    async fn run_engine(
        &self,
        session_id: &SessionId,
        options: CompactRequest,
    ) -> Result<String, CompactError> {
        self.ensure_session_open(session_id).await?;
        let engine = self.engine.get().ok_or_else(|| {
            tracing::warn!(target: LOG_TARGET, "compaction_engine_unavailable");
            CompactError::Engine("no compaction engine registered".to_string())
        })?;
        tracing::info!(target: LOG_TARGET, "compaction_context_started");
        let context_started = Instant::now();
        let context_service = self
            .run
            .service_snapshot::<ContextService>()
            .map_err(|error| {
                tracing::warn!(target: LOG_TARGET, "compaction_context_service_unavailable");
                CompactError::Engine(format!("context service unavailable: {error}"))
            })?;
        let request = self
            .guarded(
                // 压缩请求携带本次使用的模型：上下文视图按它组装（不再传空模型）。
                context_service.api.get_request_context(
                    session_id,
                    None,
                    options.model.clone(),
                    QuerySource("compact".into()),
                ),
                options.deadline,
                &options.cancellation,
            )
            .await?;
        tracing::info!(
            target: LOG_TARGET,
            duration_ms = context_started.elapsed().as_millis() as u64,
            ok = request.is_ok(),
            "compaction_context_finished",
        );
        check_request(options.deadline, &options.cancellation)?;
        let request = request.map_err(|error| {
            CompactError::Engine(format!("context view unavailable: {error:?}"))
        })?;
        let request = if options.direction.is_some() || options.message_id.is_some() {
            let view = self.session_messages(session_id).await?;
            let (start, end) = compaction_range(
                &view.messages,
                options.direction,
                options.message_id.as_ref(),
            )?;
            let selected = view.messages[start..=end].to_vec();
            let mut request = request;
            request.messages = adapter_messages(selected);
            request
        } else {
            request
        };

        tracing::info!(
            target: LOG_TARGET,
            message_count = request.messages.len(),
            "compaction_engine_started",
        );
        let engine_started = Instant::now();
        let summary = self
            .guarded(
                engine.compact(
                    session_id,
                    &request,
                    options.custom_instructions,
                    options.direction,
                    options.message_id,
                ),
                options.deadline,
                &options.cancellation,
            )
            .await?;
        tracing::info!(
            target: LOG_TARGET,
            duration_ms = engine_started.elapsed().as_millis() as u64,
            ok = summary.is_ok(),
            "compaction_engine_finished",
        );
        check_request(options.deadline, &options.cancellation)?;
        let summary = summary?;

        if summary.trim().is_empty() {
            tracing::warn!(target: LOG_TARGET, "compaction_summary_empty");
            return Err(CompactError::ValidationFailed("empty summary".to_string()));
        }
        tracing::info!(target: LOG_TARGET, "compaction_summary_validated");
        Ok(summary)
    }

    /// 等待 `future`，截止时间到达或取消信号触发时提前返回。
    /// 提前返回会丢弃 `future`，仍在进行的上下文查询与引擎工作随之停止。
    async fn guarded<F: Future>(
        &self,
        future: F,
        deadline: Instant,
        cancellation: &CancellationToken,
    ) -> Result<F::Output, CompactError> {
        check_request(deadline, cancellation)?;
        // 不使用 tokio::time：该接口不要求调用方启用时间驱动。独立线程在截止时间或请求结束时
        // 退出；请求结束由 guard 唤醒，避免提前完成/取消后线程继续睡到截止时间。
        let (deadline_tx, deadline_rx) = tokio::sync::oneshot::channel();
        let remaining = deadline.saturating_duration_since(Instant::now());
        let signal = Arc::new((Mutex::new(false), Condvar::new()));
        let thread_signal = Arc::clone(&signal);
        std::thread::Builder::new()
            .name("compaction-deadline".to_string())
            .spawn(move || {
                let (lock, wake) = &*thread_signal;
                let done = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                let (done, _) = wake
                    .wait_timeout_while(done, remaining, |done| !*done)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if !*done {
                    let _ = deadline_tx.send(());
                }
            })
            .map_err(|error| {
                CompactError::Engine(format!("deadline timer unavailable: {error}"))
            })?;
        let _notifier = DeadlineNotifier(signal);
        tokio::select! {
            output = future => Ok(output),
            _ = deadline_rx => {
                check_request(deadline, cancellation)?;
                Err(CompactError::DeadlineExceeded)
            }
            _ = cancellation.cancelled() => Err(CompactError::Aborted),
        }
    }
}

/// 请求结束时唤醒截止时间线程；Drop 在 future 完成、取消或提前返回时都会执行。
struct DeadlineNotifier(Arc<(Mutex<bool>, Condvar)>);

impl Drop for DeadlineNotifier {
    fn drop(&mut self) {
        let (lock, wake) = &*self.0;
        let mut done = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        *done = true;
        wake.notify_one();
    }
}

fn check_request(deadline: Instant, cancellation: &CancellationToken) -> Result<(), CompactError> {
    if cancellation.is_cancelled() {
        tracing::info!(target: LOG_TARGET, "compaction_cancelled");
        return Err(CompactError::Aborted);
    }
    if Instant::now() >= deadline {
        tracing::warn!(target: LOG_TARGET, "compaction_deadline_exceeded");
        return Err(CompactError::DeadlineExceeded);
    }
    Ok(())
}

fn compaction_range(
    messages: &[Message],
    direction: Option<CompactDirection>,
    message_id: Option<&MessageId>,
) -> Result<(usize, usize), CompactError> {
    let Some(direction) = direction else {
        if message_id.is_some() {
            return Err(CompactError::ValidationFailed(
                "message_id requires a compact direction".to_owned(),
            ));
        }
        return Ok((0, messages.len() - 1));
    };
    let Some(message_id) = message_id else {
        return Err(CompactError::ValidationFailed(
            "compact direction requires a message_id".to_owned(),
        ));
    };
    let pivot = messages
        .iter()
        .position(|message| &message.id == message_id)
        .ok_or_else(|| CompactError::ValidationFailed("compact pivot not found".to_owned()))?;
    match direction {
        CompactDirection::UpTo => {
            if pivot == 0 {
                return Err(CompactError::NotEnoughMessages);
            }
            Ok((0, pivot - 1))
        }
        CompactDirection::From => Ok((pivot, messages.len() - 1)),
    }
}

fn boundary_message(operation_id: &str) -> Message {
    Message {
        id: MessageId(format!("compact-boundary-{operation_id}")),
        uuid: Uuid::new_v4().to_string(),
        role: MessageRole::System,
        kind: MessageKind::CompactBoundary,
        content: Vec::new(),
        timestamp: chrono::Utc::now().to_rfc3339(),
        model_response_id: None,
        usage: None,
        synthesized: false,
        is_api_error: false,
        stop_reason: None,
        is_persist: true,
        is_mute: false,
        meta: BTreeMap::new(),
    }
}

fn summary_message(operation_id: &str, raw_summary: &str) -> Message {
    Message {
        id: MessageId(format!("compact-summary-{operation_id}")),
        uuid: Uuid::new_v4().to_string(),
        role: MessageRole::User,
        kind: MessageKind::Conversation,
        content: vec![MessageBlock::Text(format_compact_summary(raw_summary))],
        timestamp: chrono::Utc::now().to_rfc3339(),
        model_response_id: None,
        usage: None,
        synthesized: true,
        is_api_error: false,
        stop_reason: None,
        is_persist: true,
        is_mute: false,
        meta: BTreeMap::from([("isCompactSummary".to_owned(), serde_json::Value::Bool(true))]),
    }
}

/// 摘要消息正文：引擎返回纯摘要；仍防御性去掉可能残留的 `<analysis>` 草稿。
fn format_compact_summary(raw: &str) -> String {
    let text = raw.trim();
    let text = match (text.find("<analysis>"), text.find("</analysis>")) {
        (Some(start), Some(end)) if end > start => {
            let after = &text[end + "</analysis>".len()..];
            after.trim()
        }
        _ => text,
    };
    let text = match (text.find("<summary>"), text.find("</summary>")) {
        (Some(start), Some(end)) if end > start => {
            let inner = &text[start + "<summary>".len()..end];
            inner.trim()
        }
        _ => text,
    };
    format!("Compact summary\n{text}")
}

fn map_session_error(error: SessionError) -> CompactError {
    match error {
        SessionError::NotFound => CompactError::Engine("SessionNotFound".to_owned()),
        error => CompactError::Engine(format!("session unavailable: {error:?}")),
    }
}

fn map_replace_error(error: ReplaceMessageError) -> CompactError {
    match error {
        ReplaceMessageError::Write(MessageWriteError::StaleRevision { .. }) => {
            CompactError::RevisionConflict
        }
        ReplaceMessageError::InvalidRange(_) => {
            CompactError::ValidationFailed("invalid compact range".to_owned())
        }
        ReplaceMessageError::InvalidMessage(message) => CompactError::ValidationFailed(message),
        ReplaceMessageError::Write(error) => {
            CompactError::Engine(format!("session write failed: {error:?}"))
        }
    }
}
