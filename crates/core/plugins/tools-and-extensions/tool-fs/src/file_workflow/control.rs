use crate::kia_files::{
    KiaFileDecision, KiaFileInterceptor, KiaFileVerdict, KiaFilesError, KiaFilesRequest,
};
use cordis_plugin_sdk::GenerationCancellation;
use core_contracts::{CallContext, CancellationToken};
use std::{
    future::Future,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use tool_execution_contracts::{ToolCallOrigin, ToolCancellationView, ToolRuntimeError};

/// Only the domain-private stop is passed to another service. No callback can
/// retrieve or cancel the original caller token from the shared origin/view.
pub(crate) struct FileControl {
    origin: ToolCallOrigin,
    caller: ToolCancellationView,
    owner: GenerationCancellation,
    private: CancellationToken,
    poll: Duration,
}
impl Drop for FileControl {
    fn drop(&mut self) {
        self.private.cancel();
    }
}
impl FileControl {
    pub(crate) fn new(
        origin: ToolCallOrigin,
        caller: ToolCancellationView,
        owner: GenerationCancellation,
        poll: Duration,
    ) -> Self {
        Self {
            origin,
            caller,
            owner,
            private: CancellationToken::new(),
            poll,
        }
    }
    pub(super) fn bound_session(&self) -> Option<&str> {
        super::session_cwd(&self.origin)?;
        Some(self.origin.session_id()?.as_str())
    }

    pub(crate) fn signal(&self) -> &CancellationToken {
        &self.private
    }
    pub(crate) fn stopped(&self) -> Option<ToolRuntimeError> {
        if self.owner.is_cancelled() {
            Some(ToolRuntimeError::Unavailable)
        } else if self.caller.is_cancelled() {
            Some(ToolRuntimeError::Cancelled)
        } else if Instant::now() >= self.origin.deadline() {
            Some(ToolRuntimeError::Timeout)
        } else {
            None
        }
    }
    /// Signal cooperative cancellation, then observe this exact actual service
    /// future to completion. A timeout is not proof that physical work drained.
    pub(crate) async fn run<F: Future>(&self, future: F) -> Result<F::Output, ToolRuntimeError> {
        if let Some(error) = self.stopped() {
            self.private.cancel();
            return Err(error);
        }
        tokio::pin!(future);
        loop {
            tokio::select! {
                value = &mut future => {
                    return self.stopped().map_or(Ok(value), Err);
                },
                () = tokio::time::sleep(self.poll) => {
                    if let Some(error) = self.stopped() {
                        self.private.cancel();
                        let _ = future.await;
                        return Err(error);
                    }
                }
            }
        }
    }
    /// Unlike a readonly preflight, an admitted mutation preserves its actual
    /// completion receipt even when cancellation/deadline/owner stop arrives
    /// meanwhile. Stop remains cooperative and never discards the real future.
    pub(crate) async fn settle_write<F: Future>(
        &self,
        future: F,
    ) -> Result<F::Output, ToolRuntimeError> {
        if let Some(error) = self.stopped() {
            self.private.cancel();
            return Err(error);
        }
        tokio::pin!(future);
        loop {
            tokio::select! {
                value = &mut future => return Ok(value),
                () = tokio::time::sleep(self.poll) => {
                    if self.stopped().is_some() {
                        self.private.cancel();
                        return Ok(future.await);
                    }
                }
            }
        }
    }
    pub(crate) async fn kia(
        &self,
        kia: &Arc<dyn KiaFileInterceptor>,
        cwd: &Path,
        path: &Path,
    ) -> Result<bool, ToolRuntimeError> {
        let mut context = CallContext::new(
            self.origin.request_id().clone(),
            self.origin.trace_id().clone(),
            self.origin.deadline(),
            self.origin.subject_id().clone(),
        );
        context.workspace_id = self.origin.workspace_id().cloned();
        context.session_id = self.origin.session_id().cloned();
        context.turn_id = self.origin.turn_id().cloned();
        context.cancellation_token = self.private.clone();
        let decisions: Vec<KiaFileDecision> = self
            .run(kia.intercept_files(KiaFilesRequest {
                context,
                main_cwd: super::session_cwd(&self.origin).unwrap_or(cwd).to_owned(),
                files: vec![PathBuf::from(path)],
            }))
            .await?
            .map_err(|e: KiaFilesError| match e {
                KiaFilesError::Cancelled => ToolRuntimeError::Cancelled,
                KiaFilesError::Timeout => ToolRuntimeError::Timeout,
                _ => ToolRuntimeError::Unavailable,
            })?;
        match decisions.as_slice() {
            [decision] if decision.input_index == 0 && decision.path == path => {
                Ok(matches!(decision.verdict, KiaFileVerdict::Pass))
            }
            _ => Err(ToolRuntimeError::Unavailable),
        }
    }
}
