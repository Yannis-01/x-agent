use context_management_contracts::BoxFuture;
use context_management_contracts::session_management::session::session_meta_cwd::SessionMetaCwdApi;
use context_management_contracts::session_management::session::session_meta_cwd::{
    CwdChange, CwdError,
};
use core_contracts::SessionId;
use std::path::PathBuf;

/// 空实现桩：所有契约方法返回默认值或空集合。
#[derive(Debug, Default, Clone, Copy)]
pub struct SessionMetaCwd;

impl SessionMetaCwdApi for SessionMetaCwd {
    fn set_cwd<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _target_dir: PathBuf,
    ) -> BoxFuture<'a, Result<CwdChange, CwdError>> {
        Box::pin(async move {
            Err(CwdError::Migration(
                "cwd change is not implemented".to_string(),
            ))
        })
    }
}
