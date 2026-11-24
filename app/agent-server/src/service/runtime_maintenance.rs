//! 活动主库故障隔离。停写与终止监听使用不同信号。

use super::{ReasonCode, StatusFile, maintenance_notice::MaintenanceNotice};
use agent_storage_sqlite::SqliteStore;
use cordis_kernel::{ApplyContext, GenerationCancellation, InjectSpec, Plugin, Service};
use futures_util::{
    FutureExt,
    future::{BoxFuture, Shared},
};
use std::{convert::Infallible, fs::File, io, path::PathBuf, sync::Arc, time::Duration};
use tokio::{
    sync::{oneshot, watch},
    task::JoinHandle,
    time::MissedTickBehavior,
};

const SCHEMA_PROBE_INTERVAL: Duration = Duration::from_millis(500);
const PUBLICATION_RETRY: Duration = Duration::from_secs(15);

#[cfg(test)]
#[path = "../../tests/unit/service/runtime_maintenance/tests.rs"]
mod tests;

#[derive(Clone)]
pub(super) struct PrimaryWatchConfig {
    pub(super) data_dir: PathBuf,
    pub(super) lease: Arc<File>,
    pub(super) shutdown: watch::Receiver<bool>,
    pub(super) stop_primary: watch::Sender<bool>,
    pub(super) notices: watch::Sender<Option<MaintenanceNotice>>,
}

pub(super) struct PrimaryWatchService {
    completion: Shared<BoxFuture<'static, ()>>,
}

impl Service for PrimaryWatchService {
    const NAME: &'static str = "codeagent.storage.watch-primary";
}

impl PrimaryWatchService {
    pub(super) async fn wait_for_exit(&self) {
        self.completion.clone().await;
    }
}

pub(super) struct PrimaryWatchPlugin;

impl Plugin for PrimaryWatchPlugin {
    type Config = PrimaryWatchConfig;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        PrimaryWatchService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none().require::<SqliteStore>()
    }

    async fn apply(&self, ctx: ApplyContext, config: &Self::Input) -> Result<(), io::Error> {
        let store = ctx.try_service::<SqliteStore>().map_err(io::Error::other)?;
        let (register_task, task) = oneshot::channel::<JoinHandle<()>>();
        let completion = async move {
            if let Ok(task) = task.await
                && let Err(error) = task.await
            {
                tracing::warn!(
                    panic = error.is_panic(),
                    "primary storage watcher interrupted"
                );
            }
        }
        .boxed()
        .shared();
        let service = Arc::new(PrimaryWatchService { completion });
        let retired = service.clone();
        // 协作停止后等待同一个任务，已进入的 SQLite 探测或文件发布继续持有实例锁。
        ctx.effect(move || async move {
            retired.wait_for_exit().await;
            Ok::<_, Infallible>(())
        })
        .map_err(io::Error::other)?;
        ctx.provide(service).map_err(io::Error::other)?;
        // 清理入口先登记，再启动可能占用实例锁的实际任务。
        let _ = register_task.send(tokio::spawn(watch_primary(
            store,
            config.clone(),
            ctx.cancellation(),
        )));
        Ok(())
    }
}

struct WatchStop {
    shutdown: watch::Receiver<bool>,
    generation: GenerationCancellation,
}

impl WatchStop {
    fn requested(&self) -> bool {
        self.generation.is_cancelled()
            || *self.shutdown.borrow()
            || self.shutdown.has_changed().is_err()
    }

    async fn wait(&mut self) {
        tokio::select! {
            () = self.generation.cancelled() => {}
            _ = self.shutdown.wait_for(|stop| *stop) => {}
        }
    }
}

async fn watch_primary(
    store: Arc<SqliteStore>,
    config: PrimaryWatchConfig,
    generation: GenerationCancellation,
) {
    let PrimaryWatchConfig {
        data_dir,
        lease,
        shutdown,
        stop_primary,
        notices,
    } = config;
    let mut stop = WatchStop {
        shutdown,
        generation,
    };
    let mut interval = tokio::time::interval(SCHEMA_PROBE_INTERVAL);
    interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
    while !stop.requested() {
        // 写失败已在原事务锁内发布。先停后台作业，再独立发布诊断。
        if let Some(fault) = store.runtime_fault() {
            stop_primary.send_replace(true);
            tracing::error!(target: "codeagent_observability", ?fault,
                severity = "P1", scope = "primary_storage", state = "read_only_maintenance",
                suggested_action = "inspect_local_storage_and_backups_then_restart",
                "primary storage requires maintenance");
            publish_incident(data_dir, lease, stop, notices).await;
            return;
        }
        tokio::select! {
            biased;
            () = stop.wait() => break,
            _ = interval.tick() => {
                let probe = store.clone();
                let lease = lease.clone();
                // 不能以取消丢弃已开始的阻塞任务，必须等待 SQLite 调用返回。
                let _ = tokio::task::spawn_blocking(move || {
                    let _lease = lease;
                    probe.check_runtime_schema()
                }).await;
            }
        }
    }
    stop_primary.send_replace(true);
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
