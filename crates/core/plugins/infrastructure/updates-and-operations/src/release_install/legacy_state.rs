//! Project the installation journal to the separate path used by the historical coordinator.

use super::{
    Phase, ReleaseInstall, Status,
    installation::read_public_key,
    invalid,
    records::{Record, read_record},
    state_file::{FlatStatus, JOURNAL},
    sync_dir, write_atomic,
};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

const BINDING: &str = "legacy-status-config.json";
const OWNER: &str = "legacy-status-owner.json";
const LOCK: &str = "legacy-status.lock";

#[derive(Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    install: PathBuf,
    config: PathBuf,
}

#[derive(Deserialize)]
struct Acknowledgment {
    state: Phase,
    generation: u64,
    failure_count: u32,
}

impl Binding {
    fn validate(&self) -> io::Result<()> {
        if !self.install.is_absolute() || !self.config.is_absolute() || self.install == self.config
        {
            return Err(invalid("invalid legacy update status binding"));
        }
        Ok(())
    }

    fn open_config(&self) -> io::Result<ReleaseInstall> {
        let config = ReleaseInstall::open_existing(&self.config)?;
        if config.root != self.config {
            return Err(invalid("legacy update status directory has moved"));
        }
        Ok(config)
    }

    fn check_owner(&self, config: &ReleaseInstall) -> io::Result<()> {
        check_config_only(config)?;
        if read_owner(config)?.as_ref() != Some(self) {
            return Err(ownership_conflict());
        }
        Ok(())
    }

    fn remove_projection(&self) -> io::Result<()> {
        let config = self.open_config()?;
        let _task_lock = config.update_lock()?;
        let _lock = config.lock(LOCK)?;
        self.check_owner(&config)?;
        let path = config.updates.join(JOURNAL);
        if !matches!(read_record::<FlatStatus>(&path)?, Record::Missing) {
            fs::remove_file(path)?;
        }
        fs::remove_file(config.updates.join(OWNER))?;
        sync_dir(&config.updates)
    }
}

impl ReleaseInstall {
    pub(super) fn legacy_state_root(&self) -> io::Result<Option<PathBuf>> {
        Ok(self.legacy_state_binding()?.map(|binding| binding.config))
    }

    pub(super) fn check_legacy_state_destination(&self, config: &Self) -> io::Result<()> {
        check_config_only(config)?;
        let _ = read_record::<FlatStatus>(&config.updates.join(JOURNAL))?;
        if let Some(owner) = read_owner(config)?
            && owner.install != self.root
        {
            match Self::open_existing(&owner.install) {
                Ok(install) if install.legacy_state_binding()?.as_ref() == Some(&owner) => {
                    return Err(ownership_conflict());
                }
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    pub(super) fn bind_legacy_state(&self, config: &Self, status: &Status) -> io::Result<()> {
        let _lock = config.lock(LOCK)?;
        self.check_legacy_state_destination(config)?;
        let binding = Binding {
            install: self.root.clone(),
            config: config.root.clone(),
        };
        let previous = self.legacy_state_binding()?;
        if previous.as_ref() == Some(&binding) && read_owner(config)?.as_ref() == Some(&binding) {
            return Ok(());
        }
        let flat = FlatStatus::from_status(self, status);
        // Publish before recording ownership so uninstall only removes a file we wrote.
        write_atomic(&config.updates.join(JOURNAL), &serde_json::to_vec(&flat)?)?;
        let metadata = serde_json::to_vec(&binding)?;
        write_atomic(&config.updates.join(OWNER), &metadata)?;
        write_atomic(&self.updates.join(BINDING), &metadata)?;
        if let Some(previous) = previous.filter(|previous| *previous != binding)
            && let Err(error) = previous.remove_projection()
        {
            agent_telemetry::event!(Warn, "former legacy update status cleanup deferred");
            tracing::warn!(kind = ?error.kind(), "former legacy update status cleanup deferred");
        }
        Ok(())
    }

    pub(super) fn publish_legacy_state(&self, status: &Status) -> io::Result<()> {
        let Some(binding) = self.legacy_state_binding()? else {
            return Ok(());
        };
        let config = binding.open_config()?;
        let _lock = config.lock(LOCK)?;
        binding.check_owner(&config)?;
        let path = config.updates.join(JOURNAL);
        let flat = FlatStatus::from_status(self, status);
        if matches!(read_record::<FlatStatus>(&path)?, Record::Valid(published) if published == flat)
            || acknowledges(&path, status)?
        {
            return Ok(());
        }
        write_atomic(&path, &serde_json::to_vec(&flat)?)
    }

    pub(super) fn refresh_legacy_state(&self, status: &Status) {
        if let Err(error) = self.publish_legacy_state(status) {
            agent_telemetry::event!(Warn, "legacy update status publication deferred");
            tracing::warn!(kind = ?error.kind(), "legacy update status publication deferred");
        }
    }

    pub(super) fn apply_legacy_reset(&self, status: &mut Status) -> bool {
        if !matches!(status.state, Phase::Failed | Phase::RolledBack)
            || !self.legacy_state_acknowledges(status).unwrap_or(false)
        {
            return false;
        }
        // Acknowledgments carry no executable identity or path back into the installation.
        status.state = Phase::Idle;
        status.candidate = None;
        status.ready_at = None;
        status.prior_rollback = None;
        true
    }

    pub(super) fn remove_legacy_state_after_uninstall(&self, retired: &Path) {
        let result = (|| {
            let Some(binding) = self.read_legacy_state_binding(&retired.join("updates"))? else {
                return Ok(());
            };
            binding.remove_projection()
        })();
        if let Err(error) = result {
            agent_telemetry::event!(Warn, "legacy update status cleanup deferred");
            tracing::warn!(kind = ?error.kind(), "legacy update status cleanup deferred");
        }
    }

    fn legacy_state_acknowledges(&self, status: &Status) -> io::Result<bool> {
        let Some(binding) = self.legacy_state_binding()? else {
            return Ok(false);
        };
        let config = binding.open_config()?;
        binding.check_owner(&config)?;
        acknowledges(&config.updates.join(JOURNAL), status)
    }

    fn legacy_state_binding(&self) -> io::Result<Option<Binding>> {
        self.read_legacy_state_binding(&self.updates)
    }

    fn read_legacy_state_binding(&self, updates: &Path) -> io::Result<Option<Binding>> {
        let Some(binding) = self.read_json::<Binding>(&updates.join(BINDING))? else {
            return Ok(None);
        };
        binding.validate()?;
        Ok((binding.install == self.root).then_some(binding))
    }
}

fn acknowledges(path: &Path, status: &Status) -> io::Result<bool> {
    Ok(matches!(status.state, Phase::Failed | Phase::RolledBack)
        && matches!(
            read_record::<Acknowledgment>(path)?,
            Record::Valid(reset) if reset.state == Phase::Idle
                && reset.generation == status.generation
                && reset.failure_count == status.failure_count
        ))
}

fn check_config_only(config: &ReleaseInstall) -> io::Result<()> {
    if read_public_key(&config.root)?.is_some()
        || config.current()?.is_some()
        || config.native_checkpoint_generation()?.is_some()
    {
        return Err(ownership_conflict());
    }
    Ok(())
}

fn read_owner(config: &ReleaseInstall) -> io::Result<Option<Binding>> {
    let Some(owner) = config.read_json::<Binding>(&config.updates.join(OWNER))? else {
        return Ok(None);
    };
    owner.validate()?;
    if owner.config != config.root {
        return Err(invalid(
            "legacy update status owner names a different directory",
        ));
    }
    Ok(Some(owner))
}

fn ownership_conflict() -> io::Error {
    io::Error::new(
        io::ErrorKind::AlreadyExists,
        "legacy update status belongs to a different installation",
    )
}
