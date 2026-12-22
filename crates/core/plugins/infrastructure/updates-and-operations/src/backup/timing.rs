//! 最近一次成功启用只读备份恢复服务的本机记录。

use super::catalog::{plain_directory, require_regular};
use core_wire::{BackupRecoveryReadiness, BackupRecoveryTiming};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, Metadata},
    io::{self, Read},
    path::Path,
    sync::Arc,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

const NAME: &str = "backup-recovery-timing.json";
const MAX_BYTES: u64 = 1024;
const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;
const END_OF_YEAR_9999: u64 = 253_402_300_799;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u32,
    timing: BackupRecoveryTiming,
}

/// 由本次恢复的单调时钟读数生成本机记录；UTC 钟只用于显示完成日期。
pub fn completed(started: Instant) -> Option<BackupRecoveryTiming> {
    Some(BackupRecoveryTiming {
        duration_millis: started.elapsed().as_millis().try_into().ok()?,
        completed_at_unix_seconds: SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs(),
        reached: BackupRecoveryReadiness::ReadOnlyMaintenance,
    })
}

/// 写入通过调用方注入的私有文件写入器完成，读取只接受完整且合法的记录。
pub fn load_or_publish(
    directory: &Path,
    timing: Option<BackupRecoveryTiming>,
    write: impl FnOnce(&Path, &[u8]) -> io::Result<()>,
) -> io::Result<Option<BackupRecoveryTiming>> {
    if !plain_directory(directory)? {
        return Err(invalid());
    }
    let path = directory.join(NAME);
    let present = match fs::symlink_metadata(&path) {
        Ok(metadata) => {
            require_private_file(&metadata)?;
            true
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return Err(error),
    };
    if let Some(timing) = timing {
        let record = Record { version: 1, timing };
        record.validate()?;
        write(&path, &serde_json::to_vec(&record)?)?;
        return Ok(Some(timing));
    }
    if !present {
        return Ok(None);
    }
    let file = File::open(path)?;
    require_private_file(&file.metadata()?)?;
    let mut raw = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut raw)?;
    if raw.len() as u64 > MAX_BYTES {
        return Err(invalid());
    }
    let record: Record = serde_json::from_slice(&raw).map_err(|_| invalid())?;
    record.validate()?;
    Ok(Some(record.timing))
}

impl Record {
    fn validate(&self) -> io::Result<()> {
        if self.version != 1
            || self.timing.duration_millis > MAX_SAFE_INTEGER
            || !(1..=END_OF_YEAR_9999).contains(&self.timing.completed_at_unix_seconds)
        {
            return Err(invalid());
        }
        Ok(())
    }
}

fn require_private_file(metadata: &Metadata) -> io::Result<()> {
    require_regular(metadata)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(invalid());
        }
    }
    Ok(())
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid backup recovery timing record",
    )
}

#[cfg(test)]
#[path = "../../tests/unit/backup/timing/tests.rs"]
mod tests;

/// 装配方只传入通过镜像校验的恢复起点，其他启动只读取已落盘的观测。
pub async fn observe(
    directory: &Path,
    started: Option<Instant>,
    instance_lock: Arc<File>,
) -> Option<BackupRecoveryTiming> {
    let timing = started.and_then(completed);
    let directory = directory.to_owned();
    match tokio::task::spawn_blocking(move || {
        let _guard = instance_lock;
        load_or_publish(&directory, timing, |path, contents| {
            crate::status_file::write_private_file(path, ".backup-recovery-", contents)
        })
    })
    .await
    .map_err(io::Error::other)
    .and_then(|result| result)
    {
        Ok(record) => record,
        Err(error) => {
            agent_telemetry::event!(Warn, "backup recovery timing history unavailable");
            tracing::warn!(kind = ?error.kind(), "backup recovery timing history unavailable");
            None
        }
    }
}
