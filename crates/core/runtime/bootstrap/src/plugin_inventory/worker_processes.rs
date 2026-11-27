//! 只按签名包身份收束精确的 Worker 进程。协调器状态锁不参与紧急停止。

use super::{InstalledPluginInventory, PluginPackagePin};
use codeagent_plugin_extension_management::InstallationError;
use codeagent_plugin_sandbox_isolation::executor::WorkerTermination;
use std::{io, sync::Mutex};

#[derive(Default)]
pub(super) struct WorkerProcesses(Mutex<Vec<RegisteredWorker>>);

struct RegisteredWorker {
    id: String,
    pin: PluginPackagePin,
    termination: WorkerTermination,
}

impl InstalledPluginInventory {
    /// 只在实际创建进程时持锁，让紧急撤销与 OS 创建共享提交顺序。
    pub(crate) fn worker_creation_permit(
        &self,
        id: &str,
        pin: &PluginPackagePin,
    ) -> io::Result<std::fs::File> {
        self.store
            .dispatch_publication_permit(id, pin)
            .map_err(|error| match error {
                InstallationError::Revoked => {
                    io::Error::new(io::ErrorKind::PermissionDenied, error)
                }
                error => io::Error::other(error),
            })
    }

    /// 进程表锁从最终验签到登记控制句柄，连接探测不占用此锁。
    pub(crate) fn track_worker_launch<T>(
        &self,
        id: &str,
        pin: &PluginPackagePin,
        launch: impl FnOnce() -> io::Result<(T, WorkerTermination)>,
    ) -> io::Result<T> {
        let mut workers = self
            .workers
            .0
            .lock()
            .map_err(|_| io::Error::other("Worker process inventory is unavailable"))?;
        workers.retain(|worker| !worker.termination.stopped_cleanly());
        // 撤销发布先释放安装库锁，随后读取进程表。启动可以按进程表、安装库的顺序取锁。
        let (started, termination) = launch()?;
        workers.push(RegisteredWorker {
            id: id.to_owned(),
            pin: pin.clone(),
            termination,
        });
        Ok(started)
    }

    /// 必须先完成精确撤销持久化。先向全部匹配进程发信号，再等待各自退出。
    pub(crate) async fn stop_revoked_workers(
        &self,
        id: &str,
        pin: &PluginPackagePin,
    ) -> io::Result<()> {
        let inventory = self.clone();
        let (id, pin) = (id.to_owned(), pin.clone());
        let terminations = tokio::task::spawn_blocking(move || {
            if !inventory
                .store
                .is_dispatch_revoked(&id, &pin)
                .map_err(io::Error::other)?
            {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "Worker package is not revoked",
                ));
            }
            let mut workers = inventory
                .workers
                .0
                .lock()
                .map_err(|_| io::Error::other("Worker process inventory is unavailable"))?;
            workers.retain(|worker| !worker.termination.stopped_cleanly());
            Ok(workers
                .iter()
                .filter(|worker| worker.id == id && worker.pin == pin)
                .map(|worker| {
                    worker.termination.request();
                    worker.termination.clone()
                })
                .collect::<Vec<_>>())
        })
        .await
        .map_err(io::Error::other)??;
        let mut outcome = Ok(());
        for termination in terminations {
            outcome = outcome.and(termination.wait().await);
        }
        outcome
    }
}
