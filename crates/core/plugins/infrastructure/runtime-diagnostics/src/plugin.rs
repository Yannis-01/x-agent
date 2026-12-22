use agent_runtime_contracts::services::{
    PrimaryStorageService, PrimaryWatchService, PrimaryWatchSettings,
};
use cordis_plugin_sdk::{GenerationCancellation, InjectSpec, Plugin, PluginRunContext, Service};
use futures_util::FutureExt;
use std::{convert::Infallible, io, sync::Arc, time::Duration};
use tokio::{
    sync::{oneshot, watch},
    task::JoinHandle,
    time::MissedTickBehavior,
};
const SCHEMA_PROBE_INTERVAL: Duration = Duration::from_millis(500);
pub struct PrimaryWatchPlugin;

impl Plugin for PrimaryWatchPlugin {
    type Config = PrimaryWatchSettings;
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
        InjectSpec::none().require::<PrimaryStorageService>()
    }

    async fn apply(&self, ctx: PluginRunContext, config: &Self::Input) -> Result<(), io::Error> {
        let store = ctx
            .service_snapshot::<PrimaryStorageService>()
            .map_err(io::Error::other)?;
        let (register_task, task) = oneshot::channel::<JoinHandle<()>>();
        let completion = async move {
            if let Ok(task) = task.await
                && let Err(error) = task.await
            {
                agent_telemetry::event!(Warn, "primary storage watcher interrupted");
                tracing::warn!(
                    panic = error.is_panic(),
                    "primary storage watcher interrupted"
                );
            }
        }
        .boxed()
        .shared();
        let service = Arc::new(PrimaryWatchService::new(completion));
        let retired = service.clone();
        // 协作停止后等待同一个任务，已进入的 SQLite 探测或文件发布继续持有实例锁。
        ctx.defer("effect", move || async move {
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
    store: Arc<PrimaryStorageService>,
    config: PrimaryWatchSettings,
    generation: GenerationCancellation,
) {
    let PrimaryWatchSettings {
        lease,
        shutdown,
        stop_primary,
        report,
    } = config;
    let mut stop = WatchStop {
        shutdown,
        generation,
    };
    let mut interval = tokio::time::interval(SCHEMA_PROBE_INTERVAL);
    interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
    while !stop.requested() {
        // 写失败已在原事务锁内发布。先停后台作业，再独立发布诊断。
        let fault = store.runtime_fault();
        // 后端查询可能等待旧连接。退役后返回的结果不能再停止替代代次。
        if stop.generation.is_cancelled() {
            break;
        }
        if let Some(fault) = fault {
            stop_primary.send_replace(true);
            agent_telemetry::event!(Error, "primary storage requires maintenance");
            tracing::error!(target: "codeagent_observability", ?fault,
                severity = "P1", scope = "primary_storage", state = "read_only_maintenance",
                suggested_action = "inspect_local_storage_and_backups_then_restart",
                "primary storage requires maintenance");
            report(stop.generation.clone()).await;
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
                    probe.probe_runtime_schema()
                }).await;
            }
        }
    }
    // A watcher generation can retire while its replacement serves the same
    // process. Only process shutdown (or the fault branch above) stops shared jobs.
    if *stop.shutdown.borrow() || stop.shutdown.has_changed().is_err() {
        stop_primary.send_replace(true);
    }
}

mod factory;
pub use factory::{Activation, Factory};
