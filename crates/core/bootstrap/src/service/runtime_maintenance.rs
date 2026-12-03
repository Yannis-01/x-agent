//! 本机故障报告适配；主库观察任务由插件管理。
use super::{ReasonCode, StatusFile, maintenance_notice::MaintenanceNotice};
pub(super) use agent_runtime_contracts::services::PrimaryWatchService;
pub(super) use codeagent_plugin_runtime_diagnostics::PrimaryWatchPlugin;
#[cfg(test)]
use codeagent_plugin_session_management::storage::SqliteStore;
use cordis_rs::GenerationCancellation;
#[cfg(test)]
use cordis_rs::Service;
use futures_util::FutureExt;
use std::{fs::File, io, path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::watch;
const PUBLICATION_RETRY: Duration = Duration::from_secs(15);
#[derive(Clone)]
pub(super) struct PrimaryWatchConfig {
    pub(super) data_dir: PathBuf,
    pub(super) lease: Arc<File>,
    pub(super) shutdown: watch::Receiver<bool>,
    pub(super) stop_primary: watch::Sender<bool>,
    pub(super) notices: watch::Sender<Option<MaintenanceNotice>>,
}

impl From<PrimaryWatchConfig> for agent_runtime_contracts::services::PrimaryWatchSettings {
    fn from(config: PrimaryWatchConfig) -> Self {
        let PrimaryWatchConfig {
            data_dir,
            lease,
            shutdown,
            stop_primary,
            notices,
        } = config;
        let report_shutdown = shutdown.clone();
        let report_lease = lease.clone();
        let report = Arc::new(move |generation| {
            publish_incident(
                data_dir.clone(),
                report_lease.clone(),
                WatchStop {
                    shutdown: report_shutdown.clone(),
                    generation,
                },
                notices.clone(),
            )
            .boxed()
        });
        Self {
            lease,
            shutdown,
            stop_primary,
            report,
        }
    }
}
struct WatchStop {
    shutdown: watch::Receiver<bool>,
    generation: GenerationCancellation,
}

impl WatchStop {
    async fn wait(&mut self) {
        tokio::select! {
            () = self.generation.cancelled() => {}
            _ = self.shutdown.wait_for(|stop| *stop) => {}
        }
    }
}

async fn publish_incident(
    data_dir: PathBuf,
    lease: Arc<File>,
    mut stop: WatchStop,
    notices: watch::Sender<Option<MaintenanceNotice>>,
) {
    let mut status_written = false;
    let mut notice_written = false;
    let mut generation = None;
    loop {
        if generation.is_none() {
            match MaintenanceNotice::allocate_generation() {
                Ok(id) => generation = Some(id),
                Err(error) => log_publication_failure("notice_generation", &error),
            }
        }
        let directory = data_dir.clone();
        let lease = lease.clone();
        let notices = notices.clone();
        let id = generation.clone();
        let result = tokio::task::spawn_blocking(move || {
            let _lease = &lease;
            // 两个文件独立发布。任一侧失败都不能阻断另一侧或改变已锁存的停写状态。
            let notice_written = notice_written
                || id.is_some_and(|id| {
                    match MaintenanceNotice::open_primary_fault(&directory, lease.clone(), &id) {
                        Ok(notice) => {
                            notices.send_replace(Some(notice));
                            true
                        }
                        Err(error) => {
                            log_publication_failure("notice", &error);
                            false
                        }
                    }
                });
            let status_written = status_written
                || match StatusFile::new(&directory).publish(ReasonCode::RuntimeStorageFault) {
                    Ok(_) => true,
                    Err(error) => {
                        log_publication_failure("status", &error);
                        false
                    }
                };
            (status_written, notice_written)
        })
        .await;
        if let Ok(written) = result {
            (status_written, notice_written) = written;
        }
        if status_written && notice_written {
            return;
        }
        tokio::select! {
            biased;
            () = stop.wait() => return,
            () = tokio::time::sleep(PUBLICATION_RETRY) => {}
        }
    }
}

fn log_publication_failure(output: &'static str, error: &io::Error) {
    tracing::warn!(target: "codeagent_observability", output, kind = ?error.kind(),
        "primary storage incident publication unavailable");
}

#[cfg(test)]
#[path = "../../tests/unit/service/runtime_maintenance/tests.rs"]
mod tests;
