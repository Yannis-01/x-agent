//! Filesystem observations retain real provider ownership through cancellation.
use crate::search;
use cordis_plugin_sdk::GenerationCancellation;
use core_contracts::CancellationToken;
use fs_contracts::{FileSystemService, FsError, FsErrorCode, FsStat};
use std::{future::Future, path::Path, time::Instant};
use tool_execution_contracts::{ToolCallContext, ToolRuntimeError};

pub(super) enum ObservationError {
    Control(ToolRuntimeError),
    Environment(FsErrorCode),
}

pub(super) struct Observer<'a> {
    pub files: &'a FileSystemService,
    pub context: &'a ToolCallContext,
    pub generation: &'a GenerationCancellation,
    pub deadline: Instant,
    pub stop: CancellationToken,
}

impl Observer<'_> {
    pub async fn stat(&self, path: &Path) -> Result<Option<FsStat>, ObservationError> {
        let target = self
            .wait(self.files.resolve(path, None, &self.stop))
            .await?;
        self.wait(self.files.stat(&target, &self.stop)).await
    }

    async fn wait<T>(
        &self,
        future: impl Future<Output = Result<T, FsError>>,
    ) -> Result<T, ObservationError> {
        search::active(self.context, self.generation, self.deadline)
            .map_err(ObservationError::Control)?;
        tokio::pin!(future);
        let result = tokio::select! {
            biased;
            error = search::stopped(self.context, self.generation, self.deadline) => {
                self.stop.cancel();
                // The real filesystem provider must finish its admitted operation.
                let _ = future.await;
                return Err(ObservationError::Control(error));
            },
            result = &mut future => result,
        };
        search::active(self.context, self.generation, self.deadline)
            .map_err(ObservationError::Control)?;
        result.map_err(|error| match error.code {
            FsErrorCode::Aborted => ObservationError::Control(ToolRuntimeError::Cancelled),
            FsErrorCode::Unavailable => ObservationError::Control(ToolRuntimeError::Unavailable),
            code => ObservationError::Environment(code),
        })
    }
}

impl Drop for Observer<'_> {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}
