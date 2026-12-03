use std::future::Future;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Instant;

use context_management_contracts::BoxFuture;
use context_management_contracts::session_management::compact::{
    CompactApi, CompactEngine, CompactError, CompactRequest, CompactionCommitted, CompactionFailure,
};
use context_management_contracts::session_management::pending_deps::QuerySource;
use context_management_contracts::session_management::service::context::ContextService;
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{PluginRunContext, ServiceVisibility};
use core_contracts::{CancellationToken, SessionId};
use tracing::Instrument;

const LOG_TARGET: &str = "codeagent_compact";
/// 取消信号没有异步通知，按此间隔轮询。
const COMMIT_UNAVAILABLE: &str =
    "compaction commit is not implemented; use generate_summary for summary-only callers";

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
}

impl CompactApi for Compact {
    fn request_compaction<'a>(
        &'a self,
        session_id: &'a SessionId,
        request: CompactRequest,
    ) -> BoxFuture<'a, Result<CompactionCommitted, CompactionFailure>> {
        let operation_id = uuid::Uuid::new_v4().to_string();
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
                // 压缩边界的提交尚未接入 session 服务：在调用引擎前直接失败，
                // 避免每次重试都为终将丢弃的摘要支付推理成本。
                tracing::warn!(target: LOG_TARGET, "compaction_commit_unavailable");
                Err(CompactionFailure::Failed {
                    error: COMMIT_UNAVAILABLE.to_string(),
                    operation_id,
                })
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
        let engine = self.engine.get().ok_or_else(|| {
            tracing::warn!(target: LOG_TARGET, "compaction_engine_unavailable");
            CompactError::Engine("no compaction engine registered".to_string())
        })?;
        tracing::info!(target: LOG_TARGET, "compaction_context_started");
        let context_started = Instant::now();
        let context_service = self
            .run
            .context()
            .reflect()
            .get::<ContextService>(ServiceVisibility::Published)
            .ok()
            .flatten()
            .ok_or_else(|| {
                tracing::warn!(target: LOG_TARGET, "compaction_context_service_unavailable");
                CompactError::Engine("context service unavailable".to_string())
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
