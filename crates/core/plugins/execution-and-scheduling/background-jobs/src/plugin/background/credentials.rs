use super::jobs::CooperativeJobs;
use background_jobs_contracts::services::{
    BackgroundLaunch, Completion, CredentialJobsBackend, CredentialJobsService,
};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError, Service};
use std::{convert::Infallible, io, sync::Arc};
use tokio::sync::watch;
struct ManagedCredentials {
    primary: watch::Receiver<bool>,
    primary_jobs: CooperativeJobs,
    process_jobs: CooperativeJobs,
}
impl ManagedCredentials {
    async fn close(&self) {
        // 同时停止两类任务，等待已进入系统凭据库的阻塞发布或旧密钥清理完成。
        let _ = tokio::join!(self.primary_jobs.close(), self.process_jobs.close());
    }
}
impl CredentialJobsBackend for ManagedCredentials {
    fn primary_signal(&self) -> watch::Receiver<bool> {
        self.primary.clone()
    }
    fn start_primary(&self, launch: BackgroundLaunch<'_>) -> io::Result<Completion> {
        self.primary_jobs.start(launch)
    }
    fn start_process(&self, launch: BackgroundLaunch<'_>) -> io::Result<Completion> {
        self.process_jobs.start(launch)
    }
}
struct ManagedCredentialBackend(Arc<ManagedCredentials>);
impl CredentialJobsBackend for ManagedCredentialBackend {
    fn primary_signal(&self) -> watch::Receiver<bool> {
        self.0.primary_signal()
    }
    fn start_primary(&self, launch: BackgroundLaunch<'_>) -> io::Result<Completion> {
        self.0.start_primary(launch)
    }
    fn start_process(&self, launch: BackgroundLaunch<'_>) -> io::Result<Completion> {
        self.0.start_process(launch)
    }
}
pub struct CredentialJobsPlugin;

impl Plugin for CredentialJobsPlugin {
    type Config = (watch::Receiver<bool>, watch::Receiver<bool>);
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        CredentialJobsService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        (primary, shutdown): &Self::Input,
    ) -> Result<(), ResourceError> {
        let service = Arc::new(ManagedCredentials {
            primary: primary.clone(),
            primary_jobs: CooperativeJobs::new(ctx.cancellation(), primary.clone()),
            process_jobs: CooperativeJobs::new(ctx.cancellation(), shutdown.clone()),
        });
        let retired = service.clone();
        ctx.defer("effect", move || async move {
            retired.close().await;
            Ok::<_, Infallible>(())
        })?;
        ctx.provide(Arc::new(CredentialJobsService::new(
            ManagedCredentialBackend(service),
        )))?;
        Ok(())
    }
}
