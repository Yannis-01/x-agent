//! The public execution lease and the advisory lock used by earlier Rust installations.

use super::{
    METADATA_LIMIT, ReleaseInstall, ReleaseLock,
    installation::read_public_key,
    invalid, now,
    records::{Record, read_record},
    sync_dir, write_atomic,
};
use crate::release_version::ReleaseVersion;
use same_file::Handle;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read},
    path::{Path, PathBuf},
};

mod process;
use process::{ProcessState, process_state, same_name};

pub(super) const UPDATE_LOCK: &str = "update.lock";
const RECOVERY_LOCK: &str = "update-recovery.lock";
const LOCK_STATE: &str = "update-lock-state.json";
const LEASE_SECONDS: u64 = 600;

pub(super) struct UpdateLock {
    path: Option<PathBuf>,
    file: ReleaseLock,
    _recovery: ReleaseLock,
}

impl Drop for UpdateLock {
    fn drop(&mut self) {
        if let Some(path) = &self.path
            && let Err(error) = remove_if_same(path, &self.file.0)
        {
            agent_telemetry::event!(Warn, "could not remove the release update lease");
            tracing::warn!(kind = ?error.kind(), "could not remove the release update lease");
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Lease {
    pid: u32,
    process_name: String,
    timestamp: u64,
    version: String,
}

impl Lease {
    fn own() -> io::Result<Self> {
        let executable = std::env::current_exe()?;
        let name = executable
            .file_name()
            .ok_or_else(|| invalid("update process name is missing"))?;
        Ok(Self {
            pid: std::process::id(),
            process_name: name.to_string_lossy().into_owned(),
            timestamp: now(),
            version: env!("CARGO_PKG_VERSION").into(),
        })
    }

    fn decode(bytes: &[u8]) -> io::Result<Self> {
        serde_json::from_slice::<Self>(bytes)
            .ok()
            .filter(|lease| {
                bytes.len() as u64 <= METADATA_LIMIT
                    && lease.pid > 0
                    && lease.timestamp > 0
                    && !lease.process_name.is_empty()
                    && ReleaseVersion::parse(&lease.version).is_some()
            })
            .ok_or_else(|| invalid("invalid release update lock contents"))
    }

    fn is_stale(&self) -> bool {
        // The file's advisory lock has already been acquired. The deadline applies to an
        // unheld JSON lease and cannot override a live advisory lock.
        if now().saturating_sub(self.timestamp) >= LEASE_SECONDS {
            return true;
        }
        match process_state(self.pid) {
            ProcessState::Exited => true,
            ProcessState::Named(name) => !same_name(&name, &self.process_name),
            ProcessState::Unidentified => false,
        }
    }
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Protocol {
    Advisory,
    Lease,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
struct LockState {
    protocol: Protocol,
    generation: u64,
}

impl ReleaseInstall {
    pub(super) fn update_lock(&self) -> io::Result<UpdateLock> {
        // Keep the guard across the transaction and every change to the public lock path.
        let recovery = self.lock(RECOVERY_LOCK)?;
        let known = self.read_lock_state()?;
        let generation = self.native_checkpoint_generation()?;
        let path = self.updates.join(UPDATE_LOCK);
        match open_existing(&path) {
            Ok(file) => {
                let file = ReleaseLock::exclusive(file)?;
                let mut bytes = Vec::new();
                (&file.0).take(METADATA_LIMIT + 1).read_to_end(&mut bytes)?;
                if bytes.is_empty() && self.accepts_advisory_lock(&known, generation)? {
                    self.select_protocol(known, Protocol::Advisory, generation)?;
                    // An earlier updater may already be holding this inode open. Keep it in
                    // place so every participant still takes the same advisory lock.
                    return Ok(UpdateLock {
                        path: None,
                        file,
                        _recovery: recovery,
                    });
                }
                let lease = Lease::decode(&bytes)?;
                if !lease.is_stale() || !remove_if_same(&path, &file.0)? {
                    return Err(busy_lease());
                }
                agent_telemetry::event!(Debug, "removed a stale release update lease");
                tracing::debug!(pid = lease.pid, "removed a stale release update lease");
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }

        self.select_protocol(known, Protocol::Lease, generation)?;
        let mut pending = tempfile::NamedTempFile::new_in(&self.updates)?;
        serde_json::to_writer(pending.as_file_mut(), &Lease::own()?)?;
        pending.as_file().sync_all()?;
        pending.as_file().try_lock().map_err(io::Error::from)?;
        // Publish the complete, locked record using an atomic create without replacement.
        let file = pending.persist_noclobber(&path).map_err(|error| {
            if error.error.kind() == io::ErrorKind::AlreadyExists {
                busy_lease()
            } else {
                error.error
            }
        })?;
        let lease = UpdateLock {
            path: Some(path),
            file: ReleaseLock(file),
            _recovery: recovery,
        };
        sync_dir(&self.updates)?;
        Ok(lease)
    }

    fn accepts_advisory_lock(
        &self,
        known: &Record<LockState>,
        generation: Option<u64>,
    ) -> io::Result<bool> {
        // An empty file alone could be a lease that a historical process is still writing.
        // Earlier Rust roots predate this guard and have a private checkpoint or installed key.
        // An older binary on a newer root can advance the checkpoint or replace a flat journal.
        Ok(match known {
            Record::Valid(state) if state.protocol == Protocol::Advisory => true,
            Record::Valid(state) => {
                generation.is_some_and(|generation| generation > state.generation)
                    || self.earlier_updater_changed_journal_format()?
            }
            Record::Missing => generation.is_some() || read_public_key(&self.root)?.is_some(),
            Record::Damaged => false,
        })
    }

    fn read_lock_state(&self) -> io::Result<Record<LockState>> {
        read_record(&self.updates.join(LOCK_STATE))
    }

    fn select_protocol(
        &self,
        known: Record<LockState>,
        protocol: Protocol,
        generation: Option<u64>,
    ) -> io::Result<()> {
        let known = known.into_valid();
        let state = LockState {
            protocol,
            generation: generation
                .unwrap_or_default()
                .max(known.map_or(0, |state| state.generation)),
        };
        if known != Some(state) {
            self.write_lock_state(state)?;
        }
        Ok(())
    }

    pub(super) fn remember_lock_generation(&self, generation: u64) -> io::Result<()> {
        let Record::Valid(mut state) = self.read_lock_state()? else {
            return Err(invalid("release update lock state is unavailable"));
        };
        if generation > state.generation {
            // Record this writer before publishing the public generation. A later generation
            // without this record is evidence that an advisory-only updater wrote the checkpoint.
            state.generation = generation;
            self.write_lock_state(state)?;
        }
        Ok(())
    }

    fn write_lock_state(&self, state: LockState) -> io::Result<()> {
        write_atomic(&self.updates.join(LOCK_STATE), &serde_json::to_vec(&state)?)
    }
}

fn open_existing(path: &Path) -> io::Result<File> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(invalid("invalid release update lock file"));
    }
    OpenOptions::new().read(true).write(true).open(path)
}

fn remove_if_same(path: &Path, owned: &File) -> io::Result<bool> {
    let visible = match open_existing(path) {
        Ok(file) => Handle::from_file(file)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    if visible != Handle::from_file(owned.try_clone()?)? {
        return Ok(false);
    }
    fs::remove_file(path)?;
    Ok(true)
}

fn busy_lease() -> io::Error {
    io::Error::new(
        io::ErrorKind::WouldBlock,
        "a release update lock is present",
    )
}
