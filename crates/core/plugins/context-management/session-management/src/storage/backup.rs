//! SQLite 在线备份、清单验证和异路径恢复。

use crate::storage::{RecoveryIssue, RecoveryState, SqliteStore, StorageError, session_recovery};
use rusqlite::{
    Connection, OpenFlags,
    backup::{Backup, StepResult},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    fs::{self, File},
    io::{self, BufReader, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tempfile::NamedTempFile;
use thiserror::Error;

mod control;
mod maintenance;
#[cfg(test)]
#[path = "../../tests/unit/storage/backup/tests/maintenance.rs"]
mod maintenance_tests;
mod manual_audit;
mod wal_replay;
pub use wal_replay::{WalArchive, WalSegment};
mod wal_capture;
pub use wal_capture::{WalCaptureRecord, WalGeneration};
#[cfg(test)]
#[path = "../../tests/unit/storage/backup/tests/wal_archive.rs"]
mod wal_archive_tests;

use control::BackupControl;

const FORMAT_VERSION: u32 = 1;

/// 依用户本地日历计算的每日备份和保留边界。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BackupWindow {
    pub latest_due_date: String,
    pub oldest_retained_date: String,
}

/// 对应一个独立可恢复的 SQLite 文件，调用方应将清单与文件一起保留。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BackupManifest {
    format_version: u32,
    pub file_size_bytes: u64,
    pub sha256: String,
    pub completed_at_unix_seconds: u64,
    pub sqlite_user_version: i64,
    pub migrations: Vec<BackupMigration>,
    pub sessions: Vec<BackupSession>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BackupMigration {
    pub version: String,
    pub checksum: String,
}

struct DatabaseMetadata {
    user_version: i64,
    migrations: Vec<BackupMigration>,
    sessions: Vec<BackupSession>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BackupSession {
    pub session_id: String,
    pub first_event_sequence: Option<i64>,
    pub last_event_sequence: Option<i64>,
    pub first_snapshot_sequence: Option<i64>,
    pub last_snapshot_sequence: Option<i64>,
}

#[derive(Debug, Error)]
pub enum BackupError {
    #[error("backup I/O failed: {0}")]
    Io(#[from] io::Error),
    #[error("backup manifest JSON failed: {0}")]
    ManifestJson(#[from] serde_json::Error),
    #[error("SQLite backup operation failed: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("storage operation failed: {0}")]
    Storage(#[from] StorageError),
    #[error("backup target or its SQLite sidecar already exists: {0}")]
    DestinationOccupied(PathBuf),
    #[error("backup source is busy")]
    SourceBusy,
    #[error("live WAL exceeds the capture byte limit")]
    WalLimitExceeded,
    #[error("WAL changed outside the captured generation boundary")]
    WalSourceChanged,
    #[error("backup operation was cancelled")]
    Cancelled,
    #[error("backup contains verified damage in isolated Session event history")]
    IsolatedSessionEvents,
    #[error("backup verification failed: {0}")]
    Invalid(String),
    #[error("backup completion clock is unavailable: {0}")]
    Clock(#[from] std::time::SystemTimeError),
}

impl BackupManifest {
    /// 将清单保存到新文件，使恢复流程可以在进程重启后重新加载并校验。
    pub fn write_json(&self, destination: impl AsRef<Path>) -> Result<(), BackupError> {
        self.validate_format()?;
        let destination = destination.as_ref();
        let mut staged = NamedTempFile::new_in(parent_directory(destination))?;
        serde_json::to_writer_pretty(staged.as_file_mut(), self)?;
        staged.as_file_mut().write_all(b"\n")?;
        staged.as_file().sync_all()?;
        persist_file(staged, destination)
    }

    pub fn read_json(source: impl AsRef<Path>) -> Result<Self, BackupError> {
        let manifest: Self = serde_json::from_reader(BufReader::new(File::open(source)?))?;
        manifest.validate_format()?;
        Ok(manifest)
    }

    fn validate_format(&self) -> Result<(), BackupError> {
        if self.format_version != FORMAT_VERSION {
            return Err(BackupError::Invalid(format!(
                "unsupported manifest version {}",
                self.format_version
            )));
        }
        let valid_sha256 = self.sha256.len() == 64
            && self
                .sha256
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
        if !valid_sha256 || self.file_size_bytes == 0 {
            return Err(BackupError::Invalid(
                "manifest file size or SHA-256 is invalid".into(),
            ));
        }
        Ok(())
    }
}

impl SqliteStore {
    /// 复制含已提交 WAL 的一致视图，验证完成后发布可独立恢复的数据库镜像。
    pub fn create_backup(
        &self,
        destination: impl AsRef<Path>,
    ) -> Result<BackupManifest, BackupError> {
        let control = BackupControl::default();
        create_online_backup(destination.as_ref(), &control, |image| {
            let source = self.connection.lock().map_err(|_| StorageError::Poisoned)?;
            copy_pages(&source, image, &control)
        })
    }

    /// 本机守护进程可使用独立只读连接进行备份，不占用应用的 SQLite 连接锁。
    pub fn create_file_backup(
        source: impl AsRef<Path>,
        destination: impl AsRef<Path>,
    ) -> Result<BackupManifest, BackupError> {
        create_file_backup_with_control(
            source.as_ref(),
            destination.as_ref(),
            &BackupControl::default(),
        )
    }

    /// 服务端备份使用同一暂存镜像校验恢复语义，停机时可取消复制和校验。
    pub fn create_recoverable_file_backup(
        source: impl AsRef<Path>,
        destination: impl AsRef<Path>,
        expected_snapshot_schema: &str,
        cancelled: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<BackupManifest, BackupError> {
        let control = BackupControl::recoverable(expected_snapshot_schema, cancelled);
        create_file_backup_with_control(source.as_ref(), destination.as_ref(), &control)
    }

    /// 传入仅用于注入本地日历的时间时，使用 YYYY-MM-DD HH:MM:SS；生产使用系统本地时间。
    pub fn local_backup_window(
        &self,
        backup_time: &str,
        retention_days: u32,
        local_now: Option<&str>,
    ) -> Result<BackupWindow, StorageError> {
        let valid_time = matches!(
            backup_time.as_bytes(),
            [b'0'..=b'2', b'0'..=b'9', b':', b'0'..=b'5', b'0'..=b'9']
        ) && backup_time < "24:00";
        if !valid_time || retention_days == 0 {
            return Err(StorageError::Conflict(
                "invalid daily backup calendar settings".into(),
            ));
        }
        // 依日历日回退而非减 24 小时，夏令时切换和闰日不会改变日期去重边界。
        let retained_offset = format!("-{} days", retention_days - 1);
        self.with_read_connection(|connection| {
            Ok(connection.query_row(
                "WITH local_clock(value) AS (VALUES (COALESCE(?1, datetime('now', 'localtime')))),
                      latest_due(value) AS (
                        SELECT CASE WHEN strftime('%H:%M', value) >= ?2
                                    THEN date(value) ELSE date(value, '-1 day') END
                        FROM local_clock
                      )
                 SELECT value, date(value, ?3) FROM latest_due",
                rusqlite::params![local_now, backup_time, retained_offset],
                |row| {
                    Ok(BackupWindow {
                        latest_due_date: row.get(0)?,
                        oldest_retained_date: row.get(1)?,
                    })
                },
            )?)
        })
    }

    /// 将备份复制到私有暂存文件后校验，不打开原文件附带的 WAL 或日志。
    pub fn verify_backup(
        source: impl AsRef<Path>,
        expected: &BackupManifest,
    ) -> Result<(), BackupError> {
        verify_backup_with_control(source.as_ref(), expected, &BackupControl::default())
    }

    /// 对已发布的服务端备份重新校验文件摘要和快照恢复语义。
    pub fn verify_recoverable_backup(
        source: impl AsRef<Path>,
        expected: &BackupManifest,
        expected_snapshot_schema: &str,
        cancelled: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<(), BackupError> {
        let control = BackupControl::recoverable(expected_snapshot_schema, cancelled);
        verify_backup_with_control(source.as_ref(), expected, &control)
    }

    /// 校验同一份将要发布的字节，仅允许发布到没有数据库和 sidecar 的新位置。
    pub fn restore_backup(
        source: impl AsRef<Path>,
        expected: &BackupManifest,
        destination: impl AsRef<Path>,
    ) -> Result<(), BackupError> {
        let destination = destination.as_ref();
        ensure_destination_empty(destination)?;
        let staging_dir = tempfile::tempdir_in(parent_directory(destination))?;
        let mut staged = NamedTempFile::new_in(staging_dir.path())?;
        copy_validated(
            source.as_ref(),
            expected,
            &mut staged,
            &BackupControl::default(),
        )?;
        staged.as_file().sync_all()?;
        publish(staged, destination)
    }
}

fn create_file_backup_with_control(
    source: &Path,
    destination: &Path,
    control: &BackupControl<'_>,
) -> Result<BackupManifest, BackupError> {
    create_online_backup(destination, control, |image| {
        let source = Connection::open_with_flags(source, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        if control.is_cancellable() {
            source.busy_timeout(Duration::from_millis(250))?;
        }
        copy_pages(&source, image, control)
    })
}

fn verify_backup_with_control(
    source: &Path,
    expected: &BackupManifest,
    control: &BackupControl<'_>,
) -> Result<(), BackupError> {
    let staging_dir = tempfile::tempdir()?;
    let mut staged = NamedTempFile::new_in(staging_dir.path())?;
    copy_validated(source, expected, &mut staged, control)
}

fn create_online_backup(
    destination: &Path,
    control: &BackupControl<'_>,
    copy: impl FnOnce(&mut Connection) -> Result<(), BackupError>,
) -> Result<BackupManifest, BackupError> {
    control.check()?;
    ensure_destination_empty(destination)?;
    // 在同一文件系统的私有目录暂存，失败后清理 SQLite 可能生成的附属文件。
    let staging_dir = tempfile::tempdir_in(parent_directory(destination))?;
    let mut staged = NamedTempFile::new_in(staging_dir.path())?;
    let mut image = Connection::open_with_flags(staged.path(), OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    copy(&mut image)?;
    control.check()?;
    let journal_mode: String =
        image.query_row("PRAGMA journal_mode = DELETE", [], |row| row.get(0))?;
    if !journal_mode.eq_ignore_ascii_case("delete") {
        return Err(BackupError::Invalid(
            "backup image requires a journal sidecar".into(),
        ));
    }
    image.close().map_err(|(_, error)| error)?;
    staged.as_file().sync_all()?;
    let manifest = inspect_image(&mut staged, control)?;
    control.check()?;
    publish(staged, destination)?;
    Ok(manifest)
}

fn copy_pages(
    source: &Connection,
    image: &mut Connection,
    control: &BackupControl<'_>,
) -> Result<(), BackupError> {
    // 通过 SQLite 读取已提交页面，避免单独复制主文件遗漏 WAL。
    let backup = Backup::new(source, image)?;
    let pages = if control.is_cancellable() { 128 } else { -1 };
    loop {
        control.check()?;
        match backup.step(pages)? {
            StepResult::Done => return control.check(),
            StepResult::More => (),
            _ => return Err(BackupError::SourceBusy),
        }
    }
}

fn parent_directory(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn sidecars(path: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    ["-wal", "-shm", "-journal"].into_iter().map(move |suffix| {
        let mut name = OsString::from(path);
        name.push(suffix);
        PathBuf::from(name)
    })
}

fn exists_including_symlink(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn ensure_destination_empty(path: &Path) -> Result<(), BackupError> {
    for candidate in std::iter::once(path.to_owned()).chain(sidecars(path)) {
        if exists_including_symlink(&candidate)? {
            return Err(BackupError::DestinationOccupied(candidate));
        }
    }
    Ok(())
}

fn publish(staged: NamedTempFile, destination: &Path) -> Result<(), BackupError> {
    ensure_destination_empty(destination)?;
    persist_file(staged, destination)
}

fn persist_file(staged: NamedTempFile, destination: &Path) -> Result<(), BackupError> {
    // 无覆盖发布还会检查并发创建的目标文件，失败时由暂存文件负责清理。
    let file = staged.persist_noclobber(destination).map_err(|failure| {
        if failure.error.kind() == io::ErrorKind::AlreadyExists {
            BackupError::DestinationOccupied(destination.to_owned())
        } else {
            BackupError::Io(failure.error)
        }
    })?;
    drop(file);
    Ok(())
}

fn copy_validated(
    source: &Path,
    expected: &BackupManifest,
    staged: &mut NamedTempFile,
    control: &BackupControl<'_>,
) -> Result<(), BackupError> {
    control.check()?;
    expected.validate_format()?;
    if !fs::symlink_metadata(source)?.is_file() {
        return Err(BackupError::Invalid(
            "backup source must be a regular file".into(),
        ));
    }
    for sidecar in sidecars(source) {
        if exists_including_symlink(&sidecar)? {
            return Err(BackupError::Invalid(
                "backup source has a SQLite sidecar".into(),
            ));
        }
    }
    // 清单限定复制上限，异常的大文件不会无限扩大暂存文件。
    let copied = control.copy_stream(
        &mut File::open(source)?.take(expected.file_size_bytes.saturating_add(1)),
        staged.as_file_mut(),
    )?;
    if copied != expected.file_size_bytes
        || digest(staged.as_file_mut(), control)? != expected.sha256
    {
        return Err(BackupError::Invalid(
            "file size or SHA-256 differs from manifest".into(),
        ));
    }

    validate_manifest_metadata(inspect_database(staged.path(), control)?, expected)
}

fn validate_manifest_metadata(
    metadata: DatabaseMetadata,
    expected: &BackupManifest,
) -> Result<(), BackupError> {
    if metadata.user_version != expected.sqlite_user_version
        || metadata.migrations != expected.migrations
        || metadata.sessions != expected.sessions
    {
        return Err(BackupError::Invalid(
            "database metadata differs from manifest".into(),
        ));
    }
    Ok(())
}

fn digest(file: &mut File, control: &BackupControl<'_>) -> Result<String, BackupError> {
    file.seek(SeekFrom::Start(0))?;
    let mut digest = Sha256::new();
    control.copy_stream(file, &mut digest)?;
    Ok(format!("{:x}", digest.finalize()))
}

fn inspect_image(
    image: &mut NamedTempFile,
    control: &BackupControl<'_>,
) -> Result<BackupManifest, BackupError> {
    let metadata = inspect_database(image.path(), control)?;
    let file_size_bytes = image.as_file().metadata()?.len();
    let sha256 = digest(image.as_file_mut(), control)?;
    Ok(BackupManifest {
        format_version: FORMAT_VERSION,
        file_size_bytes,
        sha256,
        completed_at_unix_seconds: SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
        sqlite_user_version: metadata.user_version,
        migrations: metadata.migrations,
        sessions: metadata.sessions,
    })
}

fn inspect_database(
    path: &Path,
    control: &BackupControl<'_>,
) -> Result<DatabaseMetadata, BackupError> {
    control.check()?;
    let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let journal_mode: String = connection.query_row("PRAGMA journal_mode", [], |row| row.get(0))?;
    if !journal_mode.eq_ignore_ascii_case("delete") {
        return Err(BackupError::Invalid(
            "database backup image must be self-contained".into(),
        ));
    }
    control.attach_sqlite(&connection);
    let database = SqliteStore {
        runtime_health: None,
        readers: None,
        snapshot_thresholds: Default::default(),
        snapshot_commit_notifier: None,
        write_observer: None,
        connection: Arc::new(Mutex::new(connection)),
        queue_limit: crate::storage::QUEUE_LIMIT,
        fact_delivery: Default::default(),
    };
    if let Some(schema_version) = control.expected_snapshot_schema {
        // 使用启动的恢复扫描和队列规划，只校验暂存镜像，不提交恢复迁移。
        let report = database.scan_recovery(schema_version);
        control.check()?;
        let report = report.map_err(inspection_error)?;
        if report.state != RecoveryState::Ready {
            if only_isolated_event_issues(&database, &report.issues)? {
                database.validate_turn_queue().map_err(inspection_error)?;
                return Err(BackupError::IsolatedSessionEvents);
            }
            let detail = report.issues.into_iter().next().map_or_else(
                || "database recovery scan did not reach Ready".to_owned(),
                |issue| format!("{}: {}", issue.code, issue.detail),
            );
            return Err(BackupError::Invalid(detail));
        }
        let queue = database.validate_turn_queue();
        control.check()?;
        queue.map_err(inspection_error)?;
    } else {
        database.validate_integrity().map_err(inspection_error)?;
    }
    let metadata = database
        .with_connection(|connection| {
            let user_version = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
            let migrations = connection
                .prepare("SELECT version, checksum FROM schema_migrations ORDER BY version")?
                .query_map([], |row| {
                    Ok(BackupMigration {
                        version: row.get(0)?,
                        checksum: row.get(1)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            let sessions = read_session_positions(connection)?;
            Ok(DatabaseMetadata {
                user_version,
                migrations,
                sessions,
            })
        })
        .map_err(inspection_error);
    control.check()?;
    metadata
}

fn only_isolated_event_issues(
    database: &SqliteStore,
    issues: &[RecoveryIssue],
) -> Result<bool, BackupError> {
    if issues.is_empty()
        || issues
            .iter()
            .any(|issue| !session_recovery::isolateable(issue))
    {
        return Ok(false);
    }
    let sessions = issues
        .iter()
        .filter_map(|issue| issue.session_id.as_deref())
        .collect::<std::collections::BTreeSet<_>>();
    for session in sessions {
        if !database
            .session_recovery(session)
            .map_err(inspection_error)?
            .is_some_and(|record| record.is_isolated())
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn inspection_error(error: StorageError) -> BackupError {
    match error {
        StorageError::Recovery(detail) => BackupError::Invalid(detail),
        other => BackupError::Storage(other),
    }
}

fn read_session_positions(connection: &Connection) -> Result<Vec<BackupSession>, StorageError> {
    let mut statement = connection.prepare(
        "SELECT s.session_id, COUNT(e.sequence), MIN(e.sequence), MAX(e.sequence),
                (SELECT MIN(last_sequence) FROM snapshots WHERE session_id = s.session_id),
                (SELECT MAX(last_sequence) FROM snapshots WHERE session_id = s.session_id)
         FROM sessions s LEFT JOIN events e ON e.session_id = s.session_id
         GROUP BY s.session_id ORDER BY s.session_id",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, i64>(1)?,
            BackupSession {
                session_id: row.get(0)?,
                first_event_sequence: row.get(2)?,
                last_event_sequence: row.get(3)?,
                first_snapshot_sequence: row.get(4)?,
                last_snapshot_sequence: row.get(5)?,
            },
        ))
    })?;
    let mut sessions = Vec::new();
    for row in rows {
        let (count, session) = row?;
        if count > 0
            && (session.first_event_sequence != Some(1)
                || session.last_event_sequence != Some(count))
        {
            return Err(StorageError::Recovery(format!(
                "session {} has a non-contiguous event sequence",
                session.session_id
            )));
        }
        sessions.push(session);
    }
    Ok(sessions)
}
