//! Worker 运行监督与 WASI 探测的 Cordis 生命周期。

use super::{
    access::detached_writes::DetachedWrites, plugin_admin_runtime::PluginAdminRuntime,
    wasi_online::WasiOnline, worker_startup::InstalledWorkerRuntime,
};
pub(super) use background_jobs_contracts::services::{
    SupervisedLaunch as Launch, WasiHealthConfig, WasiHealthService, WorkerSupervisionConfig,
    WorkerSupervisionService,
};
pub(super) use codeagent_plugin_background_jobs::background::{
    WasiHealthPlugin, WorkerSupervisionPlugin,
};
use codeagent_plugin_configuration_and_feature_flags::PublishedProfile;
use futures_util::FutureExt;
use std::{fs::File, sync::Arc};
use tokio::sync::watch;

pub(super) trait WorkerSupervisionConfigExt {
    fn new(
        installed: Option<InstalledWorkerRuntime>,
        managed: Option<PluginAdminRuntime>,
        drain: watch::Receiver<bool>,
        primary: watch::Receiver<bool>,
        writes: DetachedWrites,
        lease: Arc<File>,
    ) -> Self;
}
impl WorkerSupervisionConfigExt for WorkerSupervisionConfig {
    fn new(
        installed: Option<InstalledWorkerRuntime>,
        managed: Option<PluginAdminRuntime>,
        drain: watch::Receiver<bool>,
        primary: watch::Receiver<bool>,
        writes: DetachedWrites,
        lease: Arc<File>,
    ) -> Self {
        let installed =
            installed.map(|worker| Box::new(move |stop| worker.run(stop).boxed()) as Launch);
        let managed = managed.map(|admin| {
            Box::new(move |stop| {
                async move { admin.run(stop, drain, primary, writes).await }.boxed()
            }) as Launch
        });
        Self {
            installed,
            managed,
            lease,
        }
    }
}
pub(super) trait WasiHealthConfigExt {
    fn new(
        wasi: WasiOnline,
        profile: Option<PublishedProfile>,
        primary: watch::Receiver<bool>,
        lease: Arc<File>,
    ) -> Self;
}
impl WasiHealthConfigExt for WasiHealthConfig {
    fn new(
        wasi: WasiOnline,
        profile: Option<PublishedProfile>,
        primary: watch::Receiver<bool>,
        lease: Arc<File>,
    ) -> Self {
        let job = Box::new(move |stop| {
            async move {
                wasi.supervise_health(stop, profile).await;
                Ok(())
            }
            .boxed()
        });
        Self {
            job,
            primary,
            lease,
        }
    }
}
#[cfg(test)]
#[path = "../../tests/unit/service/plugin_supervision/tests.rs"]
mod tests;

#[cfg(test)]
use std::io;
