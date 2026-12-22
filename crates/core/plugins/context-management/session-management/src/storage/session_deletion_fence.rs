//! 已确认删除的最小恢复护栏，独立于主库、快照和 WAL 归档。

use crate::storage::{StorageError, StorageResult};
use rusqlite::{Connection, OpenFlags, TransactionBehavior};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs, io,
    path::Path,
    sync::{Arc, Mutex},
};

mod backfill;

#[derive(Clone)]
pub struct SessionDeletionFence(Arc<Mutex<FenceState>>);

struct FenceState {
    connection: Connection,
    digests: DeletedSessionDigests,
    backfill: backfill::Coverage,
}

#[derive(Clone)]
pub struct DeletedSessionDigests(HashSet<[u8; 32]>);

const APPLICATION_ID: i64 = 0x4341_4446;

/// 日志 target。
const LOG_TARGET: &str = "codeagent_storage";

impl SessionDeletionFence {
    /// 仅由持有服务实例锁的装配代码打开，现有文件损坏时禁止降级为空护栏。
    pub fn open(path: &Path) -> StorageResult<Self> {
        let exists = match fs::symlink_metadata(path) {
            Ok(metadata) if regular_file(&metadata) => true,
            Ok(_) => return Err(invalid_fence()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(error) => return Err(io_error(error)),
        };
        let mut flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW;
        if !exists {
            flags |= OpenFlags::SQLITE_OPEN_CREATE;
        }
        let mut connection = Connection::open_with_flags(path, flags)?;
        connection.pragma_update(None, "synchronous", "EXTRA")?;
        let mode: String = connection.pragma_query_value(None, "journal_mode", |row| row.get(0))?;
        if mode != "delete" {
            return Err(invalid_fence());
        }
        if !exists {
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            transaction.execute_batch(
                "CREATE TABLE deletion_fences (
                    session_digest BLOB PRIMARY KEY CHECK (length(session_digest) = 32)
                 ) STRICT, WITHOUT ROWID;",
            )?;
            transaction.pragma_update(None, "application_id", APPLICATION_ID)?;
            transaction.commit()?;
            #[cfg(unix)]
            fs::File::open(path.parent().ok_or_else(invalid_fence)?)
                .and_then(|parent| parent.sync_all())
                .map_err(io_error)?;
        } else {
            let id: i64 =
                connection.pragma_query_value(None, "application_id", |row| row.get(0))?;
            let integrity: String =
                connection.pragma_query_value(None, "quick_check", |row| row.get(0))?;
            if id != APPLICATION_ID || integrity != "ok" {
                return Err(invalid_fence());
            }
        }
        // 确认表及摘要均可读取，避免把空数据库或破损表当作未发生删除。
        let digests = load_digests(&connection)?;
        let backfill = backfill::Coverage::load(&connection)?;
        Ok(Self(Arc::new(Mutex::new(FenceState {
            connection,
            digests,
            backfill,
        }))))
    }

    pub fn contains(&self, session_id: &str) -> StorageResult<bool> {
        let state = self.0.lock().map_err(|_| StorageError::Poisoned)?;
        Ok(state.digests.0.contains(&digest(session_id)))
    }

    pub(crate) fn record(&self, session_id: &str) -> StorageResult<()> {
        let mut state = self.0.lock().map_err(|_| StorageError::Poisoned)?;
        let key = digest(session_id);
        // 不写入主体、确认令牌或会话正文。同一会话重试只保留一个摘要。
        state.connection.execute(
            "INSERT INTO deletion_fences (session_digest) VALUES (?1)
             ON CONFLICT(session_digest) DO NOTHING",
            [key.as_slice()],
        )?;
        state.digests.0.insert(key);
        Ok(())
    }

    pub fn known_deletions(&self) -> StorageResult<DeletedSessionDigests> {
        let state = self.0.lock().map_err(|_| StorageError::Poisoned)?;
        Ok(state.digests.clone())
    }

    /// 清单已经逐项核对所有 Session 时，状态查询可避开重新打开镜像。
    pub fn allows_verified_manifest(&self, manifest: &crate::storage::BackupManifest) -> bool {
        self.0
            .lock()
            .is_ok_and(|state| state.digests.allows_manifest(manifest))
    }

    /// 在清理一个过期目录时保持护栏版本一致，不能与确认删除交叉提交。
    pub fn with_verified_retention<T>(
        &self,
        active: &crate::storage::BackupManifest,
        retained: Option<&crate::storage::BackupManifest>,
        remove: impl FnOnce() -> T,
    ) -> Option<T> {
        let state = match self.0.lock() {
            Ok(state) => state,
            Err(_) => {
                // 中毒与正常拒绝不可区分时按保守拒绝返回；此处拿不到守卫，可直接记录。
                agent_telemetry::event!(Error, "deletion_fence_lock_poisoned");
                tracing::error!(
                    target: LOG_TARGET,
                    { "error.type" = "poisoned" },
                    "deletion_fence_lock_poisoned"
                );
                return None;
            }
        };
        let result = (state.digests.allows_manifest(active)
            && retained.is_none_or(|manifest| state.digests.allows_manifest(manifest)))
        .then(remove);
        // 锁内只取标量，守卫释放后再格式化日志字段。
        let fence_entries = state.digests.0.len();
        drop(state);
        if result.is_none() {
            // 保留按周期重跑；被同一份墓碑持续挡住时每轮都会走到这里，持续状态只记 DEBUG。
            agent_telemetry::event!(Debug, "retention_removal_skipped_by_deletion_fence");
            tracing::debug!(
                target: LOG_TARGET,
                fence_entries = fence_entries,
                "retention_removal_skipped_by_deletion_fence"
            );
        }
        result
    }
}

fn load_digests(connection: &Connection) -> StorageResult<DeletedSessionDigests> {
    let mut statement = connection.prepare("SELECT session_digest FROM deletion_fences")?;
    let mut rows = statement.query([])?;
    let mut digests = HashSet::new();
    while let Some(row) = rows.next()? {
        let bytes: [u8; 32] = row
            .get::<_, Vec<u8>>(0)?
            .try_into()
            .map_err(|_| invalid_fence())?;
        digests.insert(bytes);
    }
    Ok(DeletedSessionDigests(digests))
}

impl DeletedSessionDigests {
    fn allows_manifest(&self, manifest: &crate::storage::BackupManifest) -> bool {
        self.0.is_empty()
            || manifest
                .sessions
                .iter()
                .all(|session| !self.0.contains(&digest(&session.session_id)))
    }

    pub(crate) fn excludes_image(&self, connection: &Connection) -> StorageResult<bool> {
        if self.0.is_empty() {
            return Ok(true);
        }
        let mut statement = connection.prepare("SELECT session_id FROM sessions")?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            if self.0.contains(&digest(&row.get::<_, String>(0)?)) {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

fn digest(session_id: &str) -> [u8; 32] {
    Sha256::digest(session_id.as_bytes()).into()
}

fn regular_file(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return false;
        }
    }
    metadata.is_file()
}

fn invalid_fence() -> StorageError {
    StorageError::Recovery("session deletion fence cannot be verified".into())
}

fn io_error(error: io::Error) -> StorageError {
    StorageError::Recovery(format!(
        "session deletion fence unavailable: {}",
        error.kind()
    ))
}

#[cfg(test)]
#[path = "../../tests/unit/storage/session_deletion_fence/tests.rs"]
mod tests;
