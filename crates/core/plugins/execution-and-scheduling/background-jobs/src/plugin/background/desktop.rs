use super::jobs::CooperativeJobs;
use background_jobs_contracts::services::{
    BackgroundLaunch, Completion, DesktopDeliveryService, JobSpawner,
};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError, Service};
use std::{
    convert::Infallible,
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::sync::watch;
struct ManagedDesktop {
    jobs: CooperativeJobs,
    started: AtomicBool,
}
impl JobSpawner for ManagedDesktop {
    fn start(&self, launch: BackgroundLaunch<'_>) -> io::Result<Completion> {
        if self.started.swap(true, Ordering::AcqRel) {
            return Err(io::Error::other("desktop delivery already started"));
        }
        self.jobs.start(launch)
    }
}
struct ManagedDesktopBackend(Arc<ManagedDesktop>);
impl JobSpawner for ManagedDesktopBackend {
    fn start(&self, launch: BackgroundLaunch<'_>) -> io::Result<Completion> {
        self.0.start(launch)
    }
}
pub struct DesktopDeliveryPlugin;

impl Plugin for DesktopDeliveryPlugin {
    type Config = watch::Receiver<bool>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        DesktopDeliveryService::NAME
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
        shutdown: &Self::Input,
    ) -> Result<(), ResourceError> {
        let service = Arc::new(ManagedDesktop {
            jobs: CooperativeJobs::new(ctx.cancellation(), shutdown.clone()),
            started: AtomicBool::new(false),
        });
        let retired = service.clone();
        ctx.defer("effect", move || async move { retired.jobs.close().await })?;
        ctx.provide(Arc::new(DesktopDeliveryService::new(
            ManagedDesktopBackend(service),
        )))?;
        Ok(())
    }
}
