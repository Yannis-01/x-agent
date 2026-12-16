//! Adapt Session Management manifests and the deletion fence to operations retention.

use super::{BackupScheduler, verify_backup_bundle};
use codeagent_plugin_session_management::storage::BackupManifest;
use codeagent_plugin_updates_and_operations::backup::retention::RetentionBackend;
use std::{io, path::Path};

impl RetentionBackend for BackupScheduler {
    type Manifest = BackupManifest;

    fn guards_retention(&self) -> bool {
        self.status.guards_retention()
    }

    fn eligible(&self, manifest: &BackupManifest) -> bool {
        self.status.recovery_eligible(manifest)
    }

    fn session_ids(manifest: &BackupManifest) -> impl Iterator<Item = &str> {
        manifest
            .sessions
            .iter()
            .map(|session| session.session_id.as_str())
    }

    fn completed_at(manifest: &BackupManifest) -> u64 {
        manifest.completed_at_unix_seconds
    }

    fn verify(
        &self,
        path: &Path,
        cancelled: impl Fn() -> bool + Send + Sync + Clone + 'static,
    ) -> io::Result<BackupManifest> {
        verify_backup_bundle(path, cancelled)
    }

    fn with_removal_permit(
        &self,
        active: &BackupManifest,
        retained: Option<&BackupManifest>,
        remove: impl FnOnce() -> io::Result<()>,
    ) -> Option<io::Result<()>> {
        self.status.with_retention_permit(active, retained, remove)
    }
}
