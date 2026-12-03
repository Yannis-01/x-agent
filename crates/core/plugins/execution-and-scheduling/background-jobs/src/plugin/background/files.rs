use background_jobs_contracts::services::{
    BackgroundLaunch, Completion, FileMaintenanceService, JobSpawner,
};
// 备份、快照检查、附件和审计清理归属同一文件维护代次。

use super::jobs::CooperativeJobs;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError, Service};
use std::{convert::Infallible, io, sync::Arc};
use tokio::sync::watch;

struct ManagedFileMaintenance(CooperativeJobs);

impl JobSpawner for ManagedFileMaintenance {
    fn start(&self, launch: BackgroundLaunch<'_>) -> io::Result<Completion> {
        self.0.start(launch)
    }
}

pub struct FileMaintenancePlugin;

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

    async fn apply(
        &self,
        ctx: PluginRunContext,
        primary: &Self::Input,
    ) -> Result<(), ResourceError> {
        let service = Arc::new(ManagedFileMaintenance(CooperativeJobs::new(
            ctx.cancellation(),
            primary.clone(),
        )));
        let retired = service.clone();
        ctx.defer("effect", move || async move { retired.0.close().await })?;
        ctx.provide(Arc::new(FileMaintenanceService::new(ManagedFileBackend(
            service,
        ))))?;
        Ok(())
    }
}

struct ManagedFileBackend(Arc<ManagedFileMaintenance>);
impl JobSpawner for ManagedFileBackend {
    fn start(&self, launch: BackgroundLaunch<'_>) -> io::Result<Completion> {
        self.0.start(launch)
    }
}
