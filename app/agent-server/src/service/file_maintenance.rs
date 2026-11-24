//! 备份、快照检查、附件和审计清理归属同一文件维护代次。

use super::cooperative_jobs::{Completion, CooperativeJobs};
use cordis_kernel::{ApplyContext, InjectSpec, Plugin, ResourceError, Service};
use std::{convert::Infallible, io, sync::Arc};
use tokio::{sync::watch, task::JoinHandle};

pub(super) struct FileMaintenanceService(CooperativeJobs);

impl Service for FileMaintenanceService {
    const NAME: &'static str = "codeagent.storage.file-maintenance";
}

impl FileMaintenanceService {
    pub(super) fn start(
        &self,
        launch: impl FnOnce(watch::Receiver<bool>) -> JoinHandle<()>,
    ) -> io::Result<Completion> {
        self.0.start(launch)
    }
}

pub(super) struct FileMaintenancePlugin;

impl Plugin for FileMaintenancePlugin {
    type Config = watch::Receiver<bool>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        FileMaintenanceService::NAME
    }

    fn prepare(&self, signal: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(signal)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: ApplyContext, primary: &Self::Input) -> Result<(), ResourceError> {
        let service = Arc::new(FileMaintenanceService(CooperativeJobs::new(
            ctx.cancellation(),
            primary.clone(),
        )));
        let retired = service.clone();
        ctx.effect(move || async move { retired.0.close().await })?;
        ctx.provide(service)?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "../../tests/unit/service/file_maintenance/tests.rs"]
mod tests;
