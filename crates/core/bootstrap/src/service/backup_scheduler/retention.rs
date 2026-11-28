//! 保留独立于活动镜像的已验证恢复点，再清理过期目录。

use super::{BackupScheduler, verify_backup_bundle};
use codeagent_plugin_session_management::storage::BackupManifest;
use std::{
    cmp::Reverse,
    collections::HashSet,
    io,
    path::{Path, PathBuf},
};

impl BackupScheduler {
    pub(super) fn retain_verified_history<'a>(
        &self,
        active: &BackupManifest,
        candidates: impl Iterator<Item = (&'a Path, &'a BackupManifest)>,
        cancelled: impl Fn() -> bool + Send + Sync + Clone + 'static,
    ) -> io::Result<Option<(PathBuf, BackupManifest)>> {
        if !self.status.guards_retention() {
            return Ok(None);
        }
        let active_sessions: HashSet<_> = active
            .sessions
            .iter()
            .map(|s| s.session_id.as_str())
            .collect();
        let mut candidates = candidates
            .filter(|(_, manifest)| self.status.recovery_eligible(manifest))
            .map(|(path, manifest)| {
                let shared = manifest
                    .sessions
                    .iter()
                    .filter(|session| active_sessions.contains(session.session_id.as_str()))
                    .count();
                (path, manifest, shared < active_sessions.len())
            })
            .collect::<Vec<_>>();
        // 优先保留可覆盖活动镜像中新增 Session 的删除风险，再按时间选最近的旧镜像。
        candidates.sort_by_key(|(_, manifest, independent)| {
            Reverse((*independent, manifest.completed_at_unix_seconds))
        });
        for (path, _, _) in candidates {
            match verify_backup_bundle(path, cancelled.clone()) {
                Ok(manifest) if self.status.recovery_eligible(&manifest) => {
                    return Ok(Some((path.to_path_buf(), manifest)));
                }
                Ok(_) => (),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => return Err(error),
                Err(error) => {
                    tracing::warn!(kind = ?error.kind(), "historical retention candidate was rejected")
                }
            }
        }
        Ok(None)
    }
}
