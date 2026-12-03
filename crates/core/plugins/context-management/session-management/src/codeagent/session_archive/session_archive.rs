use context_management_contracts::BoxFuture;
use context_management_contracts::session_management::session::session_archive::SessionArchiveApi;
use context_management_contracts::session_management::session::session_archive::{
    ArchiveError, DeleteReport,
};
use core_contracts::SessionId;
use std::time::Duration;

/// 归档服务桩：归档状态尚未接入持久化，必须明确报错，不能伪装成功。
#[derive(Debug, Default, Clone, Copy)]
pub struct SessionArchive;

impl SessionArchiveApi for SessionArchive {
    fn archive_session<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _archived: bool,
    ) -> BoxFuture<'a, Result<(), ArchiveError>> {
        Box::pin(async move {
            Err(ArchiveError::Persistence(
                "session archive is not implemented".to_string(),
            ))
        })
    }

    fn delete_session<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _timeout: Duration,
    ) -> BoxFuture<'a, Result<DeleteReport, ArchiveError>> {
        Box::pin(async move {
            Err(ArchiveError::Persistence(
                "session deletion is not implemented".to_string(),
            ))
        })
    }
}
