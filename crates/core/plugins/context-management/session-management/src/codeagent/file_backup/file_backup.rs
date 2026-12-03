use context_management_contracts::session_management::session::file_backup::FileBackupApi;
use context_management_contracts::session_management::session::file_backup::{
    FILE_BACKUP_SERVICE_KEY, FileHistoryError, SessionFile, TurnDiff,
};
use context_management_contracts::session_management::session::session_history::{
    BackupService, CheckpointCtx, EffectRollbackReport, HistoryError, ReversibleEffect,
};
use core_contracts::SessionId;

/// 空实现桩：所有契约方法返回默认值或空集合。
#[derive(Debug, Default, Clone, Copy)]
pub struct FileBackup;

impl FileBackupApi for FileBackup {
    fn get_session_files(
        &self,
        _session_id: &SessionId,
    ) -> Result<Vec<SessionFile>, FileHistoryError> {
        Ok(Vec::new())
    }

    fn get_turn_diffs(&self, _session_id: &SessionId) -> Result<Vec<TurnDiff>, FileHistoryError> {
        Ok(Vec::new())
    }
}

impl BackupService for FileBackup {
    fn service_key(&self) -> &'static str {
        FILE_BACKUP_SERVICE_KEY
    }

    fn rollback(
        &self,
        _session_id: &SessionId,
        _effect: &ReversibleEffect,
    ) -> Result<EffectRollbackReport, HistoryError> {
        Err(HistoryError::Service(
            FILE_BACKUP_SERVICE_KEY.into(),
            "file rollback is not implemented".into(),
        ))
    }

    fn checkpoint(
        &self,
        _session_id: &SessionId,
        _ctx: &CheckpointCtx,
    ) -> Result<(), HistoryError> {
        Ok(())
    }

    fn restore(&self, _session_id: &SessionId) -> Result<(), HistoryError> {
        Ok(())
    }
}
