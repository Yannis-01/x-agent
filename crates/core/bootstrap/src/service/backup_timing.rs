//! 最近一次成功启用只读备份恢复服务的本机记录。

use super::status_file::write_private_file;
use crate::BackupRecoveryTiming;
use codeagent_plugin_updates_and_operations::backup::timing;
use std::{fs::File, io, path::Path, sync::Arc, time::Instant};

/// 装配方只传入通过镜像校验的恢复起点，其他启动只读取已落盘的观测。
pub(super) async fn observe(
    directory: &Path,
    started: Option<Instant>,
    instance_lock: Arc<File>,
) -> Option<BackupRecoveryTiming> {
    let timing = started.and_then(timing::completed);
    let directory = directory.to_owned();
    match tokio::task::spawn_blocking(move || {
        let _guard = instance_lock;
        timing::load_or_publish(&directory, timing, |path, contents| {
            write_private_file(path, ".backup-recovery-", contents)
        })
    })
    .await
    .map_err(io::Error::other)
    .and_then(|result| result)
    {
        Ok(record) => record,
        Err(error) => {
            tracing::warn!(kind = ?error.kind(), "backup recovery timing history unavailable");
            None
        }
    }
}
