//! 维护作业对主库、会话事件尾部和全量备份执行有时间预算的只读校验。

use super::{super::manual_health::ExitCheckLease, Failure};
use crate::service::backup_catalog::{is_backup_name, latest_verified, plain_directory};
use crate::service::backup_status::BackupStatus;
use codeagent_plugin_session_management::storage::{SqliteStore, VerifiedEventPage};
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const BUDGET: Duration = Duration::from_secs(10);

pub(super) async fn verify(
    store: SqliteStore,
    backups: PathBuf,
    backup_status: BackupStatus,
    lease: ExitCheckLease,
) -> Result<(), Failure> {
    let deadline = Instant::now() + BUDGET;
    run_check(lease, BUDGET, move || {
        verify_store_and_backups(&store, &backups, &backup_status, deadline)
            .map_err(|_| Failure::Unavailable)
    })
    .await
}

/// 在写入及派发暂停时，由持有实例锁的阻塞线程执行。
pub(in crate::service) fn verify_store_and_backups(
    store: &SqliteStore,
    backups: &Path,
    backup_status: &BackupStatus,
    deadline: Instant,
) -> io::Result<()> {
    check_deadline(deadline)?;
    store.check_runtime_schema().map_err(io::Error::other)?;
    for session in store.list_session_ids().map_err(io::Error::other)? {
        check_deadline(deadline)?;
        let head = store
            .event_head(&session)
            .map_err(io::Error::other)?
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "missing Session event head")
            })?;
        let after = head.saturating_sub(1).max(0);
        match store
            .read_verified_events(&session, after, 1)
            .map_err(io::Error::other)?
        {
            VerifiedEventPage::Page(rows)
                if head == 0 || rows.first().is_some_and(|event| event.sequence == head) => {}
            // 已明确隔离的会话继续保持隔离，其余会话可恢复服务。
            VerifiedEventPage::Blocked(_) => {}
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unverifiable Session event tail",
                ));
            }
        }
    }
    check_deadline(deadline)?;
    check_backups(backups, backup_status, deadline)?;
    check_deadline(deadline)
}

fn check_deadline(deadline: Instant) -> io::Result<()> {
    if Instant::now() >= deadline {
        return Err(io::ErrorKind::TimedOut.into());
    }
    Ok(())
}

async fn run_check(
    lease: ExitCheckLease,
    budget: Duration,
    check: impl FnOnce() -> Result<(), Failure> + Send + 'static,
) -> Result<(), Failure> {
    let mut checks = tokio::task::spawn_blocking(move || {
        // 超时只终止等待。已开始的磁盘读取继续占用检查名额和实例锁，直到读取退出。
        let _lease = lease;
        check()
    });
    match tokio::time::timeout(budget, &mut checks).await {
        Ok(result) => result.map_err(|_| Failure::Unavailable)?,
        Err(_) => {
            // 尚未开始的阻塞任务可以取消，无需在超时后重新访问数据目录。
            checks.abort();
            Err(Failure::Unavailable)
        }
    }
}

fn check_backups(
    backups: &Path,
    backup_status: &BackupStatus,
    deadline: Instant,
) -> io::Result<()> {
    match plain_directory(backups) {
        Ok(true) => {}
        // 全新数据目录可能尚无首份备份。
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
        Ok(false) => return Err(io::Error::other("backup directory is unavailable")),
    }
    for entry in fs::read_dir(backups)? {
        check_deadline(deadline)?;
        let entry = entry?;
        if entry.file_name().to_str().is_some_and(is_backup_name) {
            // 目录已有全量备份记录时，至少需要一个可验证的恢复镜像。
            return latest_verified(
                backups,
                is_backup_name,
                |manifest| backup_status.recovery_eligible(manifest),
                move || Instant::now() >= deadline,
            )?
            .map(|_| ())
            .ok_or_else(|| io::Error::other("no verified full backup"));
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "../../../tests/unit/service/operator_maintenance/exit_health/tests.rs"]
mod tests;
