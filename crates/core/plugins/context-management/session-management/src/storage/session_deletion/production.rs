//! 生产删除将数据库、私有产物目录和备份删除护栏绑定为同一适配器。

use crate::storage::{
    ArtifactDirectory, SessionArtifact, SessionDeletionFence, SqliteStore, StorageError,
    StorageResult,
};
use context_management_contracts::{
    SessionDeletion, SessionDeletionCommit, SessionDeletionError, SessionDeletionPreview,
    SessionDeletionStore,
};
use std::{path::PathBuf, sync::Arc};

pub struct SqliteSessionDeletionStore {
    sqlite: Arc<SqliteStore>,
    data_dir: PathBuf,
    fence: SessionDeletionFence,
    max_artifact_bytes: usize,
}

impl SqliteSessionDeletionStore {
    pub fn new(
        sqlite: Arc<SqliteStore>,
        data_dir: PathBuf,
        fence: SessionDeletionFence,
        max_artifact_bytes: usize,
    ) -> Self {
        Self {
            sqlite,
            data_dir,
            fence,
            max_artifact_bytes,
        }
    }

    /// 锁外核对文件证据。后续持久事务重新核对数据库记录和删除视图。
    fn verified_artifacts(
        &self,
        command: SessionDeletion<'_>,
    ) -> StorageResult<Vec<SessionArtifact>> {
        let proofs = self.sqlite.session_deletion_artifacts(command)?;
        if !proofs.is_empty() {
            let directory =
                ArtifactDirectory::open_existing(&self.data_dir).map_err(|_| unverified())?;
            for proof in &proofs {
                let valid = directory
                    .matches(
                        &proof.artifact_id,
                        &proof.content_digest,
                        self.max_artifact_bytes,
                    )
                    .map_err(|_| unverified())?;
                if !valid {
                    return Err(unverified());
                }
            }
        }
        Ok(proofs)
    }
}

impl SessionDeletionStore for SqliteSessionDeletionStore {
    fn preview(
        &self,
        command: SessionDeletion<'_>,
        token_digest: [u8; 32],
    ) -> Result<SessionDeletionPreview, SessionDeletionError> {
        let proofs = self.verified_artifacts(command).map_err(deletion_error)?;
        self.sqlite
            .prepare_session_deletion_with_artifacts(command, &token_digest, &proofs)
            .map_err(deletion_error)
    }

    fn stage_confirmation<'a>(
        &'a self,
        command: SessionDeletion<'a>,
        token_digest: [u8; 32],
    ) -> Result<SessionDeletionCommit<'a>, SessionDeletionError> {
        let proofs = match self.verified_artifacts(command) {
            Ok(proofs) => proofs,
            // 精确重放时已没有 Session，由提交事务核对原命令和令牌。
            Err(StorageError::NotFound(_)) => Vec::new(),
            Err(error) => return Err(deletion_error(error)),
        };
        let (_, eligible_at) = self.sqlite.attachment_gc_window().map_err(deletion_error)?;
        Ok(Box::new(move || {
            self.sqlite
                .confirm_session_deletion_with_fence(
                    command,
                    &token_digest,
                    &eligible_at,
                    &proofs,
                    &self.fence,
                )
                .map_err(deletion_error)
        }))
    }
}

fn unverified() -> StorageError {
    StorageError::Conflict("session artifact file evidence is unavailable".into())
}

fn deletion_error(error: StorageError) -> SessionDeletionError {
    match error {
        StorageError::NotFound(_) => SessionDeletionError::NotFound,
        StorageError::Conflict(_) | StorageError::DuplicateIdempotency => {
            SessionDeletionError::Conflict
        }
        _ => SessionDeletionError::Unavailable,
    }
}
