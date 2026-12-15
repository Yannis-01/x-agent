//! 同一 Cordis 代次分别管理主库凭据清理和进程级短期凭据刷新。

use super::{
    access::detached_writes::DetachedWrites,
    maintenance_credentials::MaintenanceCredentials,
    model_credentials::ModelCredentials,
    scoped_operator_token::{PublishOperatorToken, ScopedOperatorToken},
};
pub(super) use background_jobs_contracts::services::{Completion, CredentialJobsService};
pub(super) use codeagent_plugin_background_jobs::background::CredentialJobsPlugin;
pub(super) use codeagent_plugin_identity_and_credentials::LAUNCHER_RENEWAL_INTERVAL;
use codeagent_plugin_identity_and_credentials::refresh_launcher_credential;
use std::{io, net::TcpListener, sync::Arc, time::Duration};
#[cfg(test)]
use tokio::sync::watch;

pub(super) type PublishLauncherCredential = dyn Fn() -> io::Result<()> + Send + Sync;
pub(super) trait CredentialJobsExt {
    fn start_model_cleanup(
        &self,
        credentials: Arc<ModelCredentials>,
        writes: DetachedWrites,
    ) -> io::Result<Completion>;
    fn start_maintenance(
        &self,
        issuer: MaintenanceCredentials,
        startup_maintenance: bool,
    ) -> io::Result<Completion>;
    fn start_emergency(
        &self,
        issuer: ScopedOperatorToken,
        publisher: Arc<PublishOperatorToken>,
    ) -> io::Result<Completion>;
    fn start_launcher_renewal(
        &self,
        publish: Arc<PublishLauncherCredential>,
        listener_lease: Arc<TcpListener>,
        initial_delay: Duration,
    ) -> io::Result<Completion>;
}
impl CredentialJobsExt for CredentialJobsService {
    fn start_model_cleanup(
        &self,
        credentials: Arc<ModelCredentials>,
        writes: DetachedWrites,
    ) -> io::Result<Completion> {
        self.start_primary(|stop| tokio::spawn(credentials.run_cleanup(stop, writes)))
    }

    fn start_maintenance(
        &self,
        issuer: MaintenanceCredentials,
        startup_maintenance: bool,
    ) -> io::Result<Completion> {
        let primary = self.primary_signal();
        // 主库停写是签发维护凭据的触发条件。刷新继续观察独立的进程停止信号。
        self.start_process(|stop| {
            tokio::spawn(issuer.refresh_when_needed(startup_maintenance, primary, stop))
        })
    }

    fn start_emergency(
        &self,
        issuer: ScopedOperatorToken,
        publisher: Arc<PublishOperatorToken>,
    ) -> io::Result<Completion> {
        self.start_process(|stop| tokio::spawn(issuer.refresh(stop, "plugin_emergency", publisher)))
    }

    fn start_launcher_renewal(
        &self,
        publish: Arc<PublishLauncherCredential>,
        listener_lease: Arc<TcpListener>,
        initial_delay: Duration,
    ) -> io::Result<Completion> {
        let publish_with_lease = Arc::new(move || {
            // 发布结束前保留监听地址，防止旧实例覆盖新凭据。
            let _lease = &listener_lease;
            publish()
        });
        self.start_process(|stop| {
            tokio::spawn(refresh_launcher_credential(
                stop,
                publish_with_lease,
                initial_delay,
            ))
        })
    }
}
#[cfg(test)]
#[path = "../../tests/unit/service/credential_jobs/tests.rs"]
mod tests;
