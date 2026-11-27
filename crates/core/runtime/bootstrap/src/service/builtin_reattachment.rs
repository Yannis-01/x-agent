//! 开机期间的关键内建插件重装配验证与停机协调。

use super::{backup_status::BackupStatus, builtin_persistence::PendingReattachment};
use codeagent_plugin_session_management::storage::SqliteStore;
use std::{fs::File, future::Future, io, path::PathBuf, sync::Arc};

/// 返回 false 表示收到停机请求，本次尝试未进入提交阶段。
pub(super) async fn finish_startup(
    pending: PendingReattachment,
    store: Option<SqliteStore>,
    directory: PathBuf,
    backups: BackupStatus,
    lease: Arc<File>,
    stop: impl Future<Output = ()>,
) -> io::Result<bool> {
    let verify_directory = directory.clone();
    let verify_lease = lease.clone();
    let verify = move || {
        let _lease = verify_lease;
        let store = store.ok_or_else(|| io::Error::other("reattachment primary is unavailable"))?;
        pending.verify(&verify_directory, &store, &backups)
    };
    let Some(verified) = verify_until_stop(verify, stop).await? else {
        return Ok(false);
    };
    // 停机已参与最终选择。判定提交后，由持锁线程完成账本发布，即使服务 Future 被撤回。
    tokio::task::spawn_blocking(move || {
        let _lease = lease;
        verified.commit(&directory)
    })
    .await
    .map_err(io::Error::other)??;
    Ok(true)
}

async fn verify_until_stop<T: Send + 'static>(
    verify: impl FnOnce() -> io::Result<T> + Send + 'static,
    stop: impl Future<Output = ()>,
) -> io::Result<Option<T>> {
    let mut verification = None;
    tokio::select! {
        biased;
        () = stop => {
            if let Some(verification) = verification {
                // 验证只读取证据。已经开始时等它退场，再拆除装配资源。
                let _ = verification.await;
            }
            Ok(None)
        }
        result = async {
            // 在停止分支之前不提交阻塞任务，预先就绪的停止信号不触发验证。
            verification.insert(tokio::task::spawn_blocking(verify)).await
        } => result.map_err(io::Error::other)?.map(Some),
    }
}

#[cfg(test)]
#[path = "../../tests/unit/service/builtin_reattachment/tests.rs"]
mod tests;
