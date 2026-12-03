use context_management_contracts::{
    SnapshotCapture, SnapshotCaptureError, SnapshotCaptureReceipt, SnapshotCaptureRequest,
};

use context_management_contracts::services::SnapshotCaptureService;

use cordis_plugin_sdk::{
    GenerationCancellation, InjectSpec, Plugin, PluginRunContext, ResourceError, Service,
};

use std::{convert::Infallible, sync::Arc};

struct ManagedSnapshotCapture {
    backend: Arc<dyn SnapshotCapture>,
    cancellation: GenerationCancellation,
}

impl ManagedSnapshotCapture {
    fn backend(&self) -> Result<&dyn SnapshotCapture, SnapshotCaptureError> {
        if self.cancellation.is_cancelled() {
            return Err(SnapshotCaptureError::Unavailable);
        }
        Ok(self.backend.as_ref())
    }
}

impl SnapshotCapture for ManagedSnapshotCapture {
    fn capture(
        &self,
        request: SnapshotCaptureRequest<'_>,
    ) -> Result<Option<SnapshotCaptureReceipt>, SnapshotCaptureError> {
        // 已接纳的事务完成后返回数据库结果，避免把已提交快照误报为失败。
        self.backend()?.capture(request)
    }

    fn pending_sessions(&self, after: &str) -> Result<Vec<String>, SnapshotCaptureError> {
        self.backend()?.pending_sessions(after)
    }

    fn check_pending(
        &self,
        session_id: &str,
        schema_version: &str,
    ) -> Result<bool, SnapshotCaptureError> {
        self.backend()?.check_pending(session_id, schema_version)
    }
}

pub struct SnapshotCapturePlugin;

impl Plugin for SnapshotCapturePlugin {
    type Config = Arc<dyn SnapshotCapture>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        SnapshotCaptureService::NAME
    }

    fn prepare(&self, backend: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(backend)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        backend: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        context.provide(Arc::new(SnapshotCaptureService::new(Arc::new(
            ManagedSnapshotCapture {
                backend: backend.clone(),
                cancellation: context.cancellation(),
            },
        ))))?;
        Ok(())
    }
}
