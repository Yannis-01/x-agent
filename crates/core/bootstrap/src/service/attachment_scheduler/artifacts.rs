//! 产物任务使用已验证的原目录和可中断的物理清理。

use super::stopped;
use crate::side_effects::MAX_ARTIFACT_BYTES;
use codeagent_plugin_session_management::storage::{
    ArtifactDirectory, AttachmentCleanupOutcome, SqliteStore, StorageResult,
};
use std::path::Path;
use tokio::sync::watch;

pub(super) fn run_batch(
    store: &SqliteStore,
    data: &Path,
    stop: &watch::Receiver<bool>,
    now: &str,
    retry_at: &str,
) -> StorageResult<()> {
    let mut directory = None;
    store.sweep_session_artifact_gc(
        now,
        retry_at,
        || stopped(stop),
        |id, digest| {
            let result = directory.get_or_insert_with(|| ArtifactDirectory::open_existing(data));
            if let Ok(directory) = result
                && directory
                    .remove_verified(id, digest, MAX_ARTIFACT_BYTES, || stopped(stop))
                    .is_ok()
            {
                return AttachmentCleanupOutcome::Removed;
            }
            AttachmentCleanupOutcome::Retry
        },
    )?;
    Ok(())
}
