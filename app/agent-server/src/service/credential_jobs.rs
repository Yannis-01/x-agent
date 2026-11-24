//! 同一 Cordis 代次分别管理主库凭据清理和进程级短期凭据刷新。

use super::{
    access::detached_writes::DetachedWrites,
    cooperative_jobs::{Completion, CooperativeJobs},
    maintenance_credentials::MaintenanceCredentials,
    model_credentials::ModelCredentials,
    scoped_operator_token::{PublishOperatorToken, ScopedOperatorToken},
};
use cordis_kernel::{ApplyContext, InjectSpec, Plugin, ResourceError, Service};
use std::{convert::Infallible, io, net::TcpListener, sync::Arc, time::Duration};
use tokio::sync::watch;

pub(super) type PublishLauncherCredential = dyn Fn() -> io::Result<()> + Send + Sync;
pub(super) const LAUNCHER_RENEWAL_INTERVAL: Duration =
    crate::device_credentials::MAX_TOKEN_TTL.saturating_sub(Duration::from_secs(180));
const LAUNCHER_RETRY_INTERVAL: Duration = Duration::from_secs(30);

pub(super) struct CredentialJobsService {
    primary: watch::Receiver<bool>,
    primary_jobs: CooperativeJobs,
    process_jobs: CooperativeJobs,
}

impl Service for CredentialJobsService {
    const NAME: &'static str = "codeagent.credentials.jobs";
}

impl CredentialJobsService {
    pub(super) fn start_model_cleanup(
        &self,
        credentials: Arc<ModelCredentials>,
        writes: DetachedWrites,
    ) -> io::Result<Completion> {
        self.primary_jobs
            .start(|stop| tokio::spawn(credentials.run_cleanup(stop, writes)))
    }

    pub(super) fn start_maintenance(
        &self,
        issuer: MaintenanceCredentials,
        startup_maintenance: bool,
    ) -> io::Result<Completion> {
        let primary = self.primary.clone();
        // 主库停写是签发维护凭据的触发条件。刷新继续观察独立的进程停止信号。
        self.process_jobs.start(|stop| {
            tokio::spawn(issuer.refresh_when_needed(startup_maintenance, primary, stop))
        })
    }

    pub(super) fn start_emergency(
        &self,
        issuer: ScopedOperatorToken,
        publisher: Arc<PublishOperatorToken>,
    ) -> io::Result<Completion> {
        self.process_jobs
            .start(|stop| tokio::spawn(issuer.refresh(stop, "plugin_emergency", publisher)))
    }

    pub(super) fn start_launcher_renewal(
        &self,
        publish: Arc<PublishLauncherCredential>,
        listener_lease: Arc<TcpListener>,
        initial_delay: Duration,
    ) -> io::Result<Completion> {
        self.process_jobs.start(|stop| {
            tokio::spawn(refresh_launcher(
                stop,
                publish,
                listener_lease,
                initial_delay,
            ))
        })
    }

    async fn close(&self) {
        // 同时停止两类任务，等待已进入系统凭据库的阻塞发布或旧密钥清理完成。
        let _ = tokio::join!(self.primary_jobs.close(), self.process_jobs.close());
    }
}

async fn refresh_launcher(
    mut stop: watch::Receiver<bool>,
    publish: Arc<PublishLauncherCredential>,
    listener_lease: Arc<TcpListener>,
    mut delay: Duration,
) {
    loop {
        tokio::select! {
            biased;
            _ = stop.wait_for(|stopped| *stopped) => return,
            () = tokio::time::sleep(delay) => {}
        }
        let publish = publish.clone();
        let lease = listener_lease.clone();
        // 系统凭据库可能阻塞。发布结束前保留监听地址，防止旧实例覆盖新凭据。
        let issued = tokio::task::spawn_blocking(move || {
            let _lease = lease;
            publish()
        })
        .await;
        delay = if matches!(issued, Ok(Ok(()))) {
            LAUNCHER_RENEWAL_INTERVAL
        } else {
            tracing::warn!(target: "codeagent_observability", "could not renew local launcher credential");
            LAUNCHER_RETRY_INTERVAL
        };
    }
}

pub(super) struct CredentialJobsPlugin;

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
        ctx: ApplyContext,
        (primary, shutdown): &Self::Input,
    ) -> Result<(), ResourceError> {
        let service = Arc::new(CredentialJobsService {
            primary: primary.clone(),
            primary_jobs: CooperativeJobs::new(ctx.cancellation(), primary.clone()),
            process_jobs: CooperativeJobs::new(ctx.cancellation(), shutdown.clone()),
        });
        let retired = service.clone();
        ctx.effect(move || async move {
            retired.close().await;
            Ok::<_, Infallible>(())
        })?;
        ctx.provide(service)?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "../../tests/unit/service/credential_jobs/tests.rs"]
mod tests;
