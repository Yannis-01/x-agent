use super::{FileTarget, acquire, checked_entry, io_error, load, platform::Directory, publish};
use crate::settings::io::LOCK_TIMEOUT;
use configuration_and_feature_flags_contracts::settings::SettingsError;

impl FileTarget {
    /// A schema is generated output. Compare bytes so even an interrupted or invalid
    /// previous document can be repaired without interpreting it as user settings.
    pub(in crate::settings) fn write_generated(&self, bytes: &[u8]) -> Result<(), SettingsError> {
        self.recheck()?;
        let io_error = |e| io_error(self.path(), e);
        let dir = Directory::open(self.parent(), true).map_err(io_error)?;
        let _lock = acquire(&dir, self.name(), LOCK_TIMEOUT).map_err(io_error)?;
        self.recheck()?;
        let existing = load(&dir, self.name()).map_err(io_error)?;
        if let Some(raw) = &existing {
            if raw.bytes == bytes {
                return Ok(());
            }
            if raw
                .file
                .metadata()
                .map_err(io_error)?
                .permissions()
                .readonly()
            {
                return Err(io_error(std::io::ErrorKind::PermissionDenied.into()));
            }
            dir.open_edit(self.name()).map_err(io_error)?;
        }
        let staged =
            publish::stage(&dir, existing.as_ref().map(|r| &r.file), bytes).map_err(io_error)?;
        checked_entry(&dir, self, |live| {
            if live.map(|r| &r.stamp) != existing.as_ref().map(|r| &r.stamp) {
                return Err(SettingsError::SourceBusy(
                    "schema changed during export".into(),
                ));
            }
            Ok(())
        })?;
        staged
            .publish(self.name(), existing.is_some())
            .map_err(|failure| match failure {
                publish::Failure::Atomic(e) => io_error(e),
                publish::Failure::After(stage) => {
                    SettingsError::Storage(format!("schema export unconfirmed at {stage}"))
                }
            })
    }
}
