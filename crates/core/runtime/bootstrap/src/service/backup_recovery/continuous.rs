//! 从服务生成的 WAL 归档恢复已验证增量，或退回独立基线。

use super::{
    DATABASE_FILE, MaintenanceRecovery, SNAPSHOT_SCHEMA_VERSION, require_regular, restore_candidate,
};
use crate::service::backup_catalog::{MANIFEST_FILE, continuous};
use codeagent_plugin_session_management::storage::{
    BackupManifest, DeletedSessionDigests, SqliteStore, WalCaptureRecord,
};
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::{Instant, UNIX_EPOCH},
};

pub(super) enum RecoveryCandidate {
    Daily {
        name: String,
        directory: PathBuf,
        manifest: BackupManifest,
        published_millis: u64,
    },
    Base {
        directory: PathBuf,
        manifest: BackupManifest,
        published_millis: u64,
    },
    Wal(PathBuf, Box<WalCaptureRecord>),
}

impl RecoveryCandidate {
    fn position(&self) -> (u64, u8, &str) {
        // 以采集位置或清单发布时间排序，完全相同时优先独立全量镜像。
        match self {
            Self::Daily {
                name,
                published_millis,
                ..
            } => (*published_millis, 2, name),
            Self::Wal(_, record) => (record.captured_at_unix_millis, 1, ""),
            Self::Base {
                published_millis, ..
            } => (*published_millis, 0, ""),
        }
    }

    pub(super) fn restore(
        self,
        maintenance: &Path,
        deadline: Instant,
        deleted: &DeletedSessionDigests,
    ) -> io::Result<Option<MaintenanceRecovery>> {
        match self {
            Self::Base {
                directory,
                manifest,
                ..
            } => restore_candidate(&directory, maintenance, manifest, deleted).map(Some),
            Self::Wal(directory, record) if Instant::now() < deadline => {
                replay(&directory, &record, maintenance, deadline, deleted).map(Some)
            }
            _ => Ok(None),
        }
    }
}

pub(super) fn recovery_candidates(
    backups: &Path,
    standalone: Vec<(String, PathBuf, BackupManifest)>,
) -> Vec<RecoveryCandidate> {
    let mut candidates = standalone
        .into_iter()
        .map(|(name, directory, manifest)| {
            let published_millis = publication_time(&directory, &manifest);
            RecoveryCandidate::Daily {
                name,
                directory,
                manifest,
                published_millis,
            }
        })
        .collect::<Vec<_>>();
    match continuous::candidates(backups) {
        Ok(generations) => {
            for generation in generations {
                let mut published_millis = publication_time(&generation.path, &generation.base);
                if let Some(record) = generation.record {
                    // 文件复制可能更新清单时间。基线不能排在同代后续提交的 WAL 之前。
                    published_millis = published_millis.min(record.captured_at_unix_millis);
                    candidates.push(RecoveryCandidate::Wal(
                        generation.path.clone(),
                        Box::new(record),
                    ));
                }
                candidates.push(RecoveryCandidate::Base {
                    directory: generation.path,
                    manifest: generation.base,
                    published_millis,
                });
            }
        }
        Err(error) => {
            tracing::warn!(kind = ?error.kind(), "continuous WAL storage could not be enumerated")
        }
    }
    candidates.sort_by(|left, right| right.position().cmp(&left.position()));
    candidates
}

fn publication_time(directory: &Path, manifest: &BackupManifest) -> u64 {
    let recorded = manifest.completed_at_unix_seconds.saturating_mul(1_000);
    // 兼容秒精度的旧清单。只在文件确实紧随镜像验证时公布的情况下补足时间精度。
    // 复制或手动修改过的目录仍按清单里的完成时间排序。
    fs::symlink_metadata(directory.join(MANIFEST_FILE))
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
        .and_then(|duration| u64::try_from(duration.as_millis()).ok())
        .filter(|published| (recorded..recorded.saturating_add(2_000)).contains(published))
        .unwrap_or(recorded)
}

fn replay(
    directory: &Path,
    record: &WalCaptureRecord,
    maintenance: &Path,
    deadline: Instant,
    deleted: &DeletedSessionDigests,
) -> io::Result<MaintenanceRecovery> {
    let segments = record
        .archive
        .segments
        .iter()
        .map(|segment| {
            let path = directory.join(format!("{}.wal", segment.sha256));
            require_regular(&fs::symlink_metadata(&path)?)?;
            Ok(path)
        })
        .collect::<io::Result<Vec<_>>>()?;
    let stage = tempfile::tempdir_in(maintenance)?;
    let mut result = SqliteStore::replay_wal_archive(
        directory.join(DATABASE_FILE),
        &record.base,
        &record.archive,
        &segments,
        stage.path().join(DATABASE_FILE),
        SNAPSHOT_SCHEMA_VERSION,
        move || Instant::now() >= deadline,
    )
    .map_err(io::Error::other)?;
    result.completed_at_unix_seconds = record.replayed.completed_at_unix_seconds;
    if result != record.replayed {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "continuous WAL result metadata differs from archive",
        ));
    }
    result.completed_at_unix_seconds = record.base.completed_at_unix_seconds;
    restore_candidate(stage.path(), maintenance, result, deleted)
}
