//! The public update journal and the execution metadata for signed native releases.

use super::{
    Build, Phase, ReleaseInstall, Status,
    installer::InstallerCandidate,
    native_package_type,
    records::{Record, read_record},
    sync_dir, write_atomic,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fs, io};

pub(super) const JOURNAL: &str = "update-state.json";
const WITNESSES: &str = "update-state-witness.json";

#[derive(Deserialize)]
#[serde(untagged)]
enum StoredStatus {
    Nested(Status),
    Flat(FlatStatus),
}

pub(super) enum JournalFormat {
    Current(Status, JournalEncoding),
    Legacy(FlatStatus),
}

#[derive(Clone, Copy)]
pub(super) enum JournalEncoding {
    Nested,
    Flat,
}

#[derive(Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FlatStatus {
    state: Phase,
    candidate_version: Option<String>,
    candidate_commit_id: Option<String>,
    candidate_build_time: Option<String>,
    confirmed_version: String,
    confirmed_commit_id: Option<String>,
    confirmed_build_time: Option<String>,
    previous_version: Option<String>,
    previous_commit_id: Option<String>,
    previous_build_time: Option<String>,
    staging_path: Option<String>,
    candidate_package_type: Option<String>,
    generation: u64,
    updated_at: u64,
    ready_at: Option<u64>,
    failure_count: u32,
    last_failure_reason: Option<String>,
    last_check_at: Option<u64>,
}

impl FlatStatus {
    pub(super) fn from_status(install: &ReleaseInstall, status: &Status) -> Self {
        let staged = matches!(
            status.state,
            Phase::Staged
                | Phase::WaitingForExit
                | Phase::Installing
                | Phase::Switching
                | Phase::HealthChecking
        );
        let installer = status.installer.as_ref();
        let staging_path = status
            .candidate
            .as_ref()
            .map(|build| install.version_dir(build));
        let staging_path = staged
            .then(|| {
                installer
                    .map(|installer| install.installer_path(installer.kind))
                    .or(staging_path)
            })
            .flatten()
            .and_then(|path| path.to_str().map(str::to_owned));
        let candidate = status.candidate.as_ref();
        let confirmed = status.confirmed.as_ref();
        let previous = status.previous.as_ref();
        let installed_time = |build| install.pointer_for_build(build).build_time;
        Self {
            state: status.state,
            candidate_version: candidate
                .map(|build| build.version.clone())
                .or_else(|| installer.map(|installer| installer.target.candidate_version.clone())),
            candidate_commit_id: candidate.map(|build| build.commit_id.clone()).or_else(|| {
                installer.and_then(|installer| installer.target.candidate_commit_id.clone())
            }),
            candidate_build_time: install
                .staged_build_time(status)
                .or_else(|| candidate.and_then(installed_time))
                .or_else(|| installer.and_then(|installer| installer.build_time.clone())),
            confirmed_version: confirmed.map_or_else(String::new, |build| build.version.clone()),
            confirmed_commit_id: confirmed.map(|build| build.commit_id.clone()),
            confirmed_build_time: confirmed.and_then(installed_time),
            previous_version: previous.map(|build| build.version.clone()),
            previous_commit_id: previous.map(|build| build.commit_id.clone()),
            previous_build_time: previous.and_then(installed_time),
            staging_path,
            candidate_package_type: installer
                .map(|installer| installer.kind.package_type().to_owned())
                .or_else(|| candidate.map(|_| native_package_type())),
            generation: status.generation,
            updated_at: status.updated_at,
            ready_at: status.ready_at,
            failure_count: status.failure_count,
            last_failure_reason: status.last_failure_reason.clone(),
            last_check_at: status.last_check_at,
        }
    }

    fn into_status(self, witness: Option<&Witness>) -> Status {
        let prior_rollback = witness.and_then(|witness| witness.prior_rollback.clone());
        let candidate = self.candidate_version.zip(self.candidate_commit_id);
        let confirmed = self
            .confirmed_commit_id
            .map(|commit| (self.confirmed_version, commit));
        let previous = self.previous_version.zip(self.previous_commit_id);
        let build = |(version, commit_id)| Build { version, commit_id };
        Status {
            state: self.state,
            candidate: candidate.map(build),
            candidate_sha256: witness.and_then(|witness| witness.candidate_sha256.clone()),
            manifest_required: witness.is_some_and(|witness| witness.manifest_required),
            installer: None,
            confirmed: confirmed.map(build),
            previous: previous.map(build),
            prior_rollback,
            generation: self.generation,
            updated_at: self.updated_at,
            ready_at: self.ready_at,
            failure_count: self.failure_count,
            last_failure_reason: self.last_failure_reason,
            last_check_at: self.last_check_at,
        }
    }

    pub(super) fn was_switching(&self) -> bool {
        matches!(self.state, Phase::Switching | Phase::HealthChecking)
    }

    pub(super) fn status(self) -> Status {
        let mut status = self.into_status(None);
        status.candidate = None;
        status.ready_at = None;
        status.confirmed = status
            .confirmed
            .filter(|build| build.validate_installed().is_ok());
        status.previous = status
            .previous
            .filter(|build| build.validate_installed().is_ok());
        let (state, failure_reason) = match status.state {
            Phase::Idle | Phase::Committed => (Phase::Idle, None),
            Phase::Failed | Phase::RolledBack => (status.state, None),
            Phase::Staged => (Phase::Failed, Some("legacy_update_requires_prepare")),
            Phase::Switching | Phase::HealthChecking => {
                (Phase::RolledBack, Some("legacy_activation_interrupted"))
            }
            _ => (Phase::Failed, Some("legacy_update_interrupted")),
        };
        status.state = state;
        if let Some(reason) = failure_reason {
            status.record_failure(reason);
        }
        status
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Witnesses {
    current: Witness,
    previous: Option<Witness>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Witness {
    sha256: String,
    prior_rollback: Option<Build>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    candidate_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    manifest_required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    installer: Option<InstallerCandidate>,
}

impl ReleaseInstall {
    pub(super) fn initialize_journal(&self) -> io::Result<()> {
        self.write_flat_journal(&Status::default(), None)
    }

    pub(super) fn initialize_task_journal(&self) -> io::Result<()> {
        if matches!(self.read_journal()?, Record::Missing)
            && !self
                .updates
                .join(super::recovery::CHECKPOINT)
                .try_exists()?
            && !self.has_witness_file()?
        {
            self.initialize_journal()?;
        }
        Ok(())
    }

    pub(super) fn earlier_updater_changed_journal_format(&self) -> io::Result<bool> {
        Ok(self.has_witness_file()?
            && matches!(
                read_record(&self.updates.join(JOURNAL))?,
                Record::Valid(StoredStatus::Nested(status)) if status.validate().is_ok()
            ))
    }

    /// Return the recovered status using the installation's public journal format.
    pub fn status_report(&self) -> io::Result<serde_json::Value> {
        let journal = self.read_journal()?;
        let encoding = match &journal {
            Record::Valid(JournalFormat::Current(_, encoding)) => *encoding,
            Record::Valid(JournalFormat::Legacy(_)) => JournalEncoding::Flat,
            Record::Missing | Record::Damaged if self.has_witness_file()? => JournalEncoding::Flat,
            Record::Missing | Record::Damaged => JournalEncoding::Nested,
        };
        let status = self.status_from_journal(journal)?;
        Ok(match encoding {
            JournalEncoding::Flat => serde_json::to_value(FlatStatus::from_status(self, &status)),
            JournalEncoding::Nested => serde_json::to_value(status),
        }?)
    }

    pub(super) fn read_journal(&self) -> io::Result<Record<JournalFormat>> {
        let path = self.updates.join(JOURNAL);
        let mut record = read_record(&path)?;
        for _ in 0..4 {
            let flat = match record {
                Record::Valid(StoredStatus::Flat(flat)) => flat,
                Record::Valid(StoredStatus::Nested(status)) => {
                    return Ok(checked(status, JournalEncoding::Nested));
                }
                Record::Missing => return Ok(Record::Missing),
                Record::Damaged => return Ok(Record::Damaged),
            };
            if let Some(witness) = self.find_witness(&flat)? {
                let mut status = flat.into_status(Some(&witness));
                status.installer = witness.installer;
                if status.installer.is_some()
                    && !matches!(status.state, Phase::HealthChecking | Phase::Committed)
                {
                    // The flat candidate fields contain the catalog selection until installation.
                    status.candidate = None;
                }
                return Ok(checked(status, JournalEncoding::Flat));
            }
            // Lock-free readers can race several transitions. Only classify an unwitnessed
            // record as legacy if it is still the one on disk after checking the witnesses.
            record = read_record(&path)?;
            if matches!(&record, Record::Valid(StoredStatus::Flat(current)) if *current == flat) {
                return Ok(Record::Valid(JournalFormat::Legacy(flat)));
            }
        }
        Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "release state changed while reading it",
        ))
    }

    pub(super) fn write_journal(&self, status: &Status) -> io::Result<()> {
        let path = self.updates.join(JOURNAL);
        let witnesses = self.updates.join(WITNESSES);
        match read_record(&path)? {
            Record::Valid(StoredStatus::Flat(flat)) => {
                return self.write_flat_journal(status, self.find_witness(&flat)?);
            }
            Record::Valid(StoredStatus::Nested(_)) => {
                // An older installed Rust launcher/updater expects the nested format. An
                // older Core can also restore this format after a rollback on a fresh root.
                match fs::remove_file(witnesses) {
                    Ok(()) => sync_dir(&self.updates)?,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error),
                }
            }
            Record::Missing | Record::Damaged if self.has_witness_file()? => {
                return self.write_flat_journal(status, None);
            }
            Record::Missing | Record::Damaged => {}
        }
        write_atomic(&path, &serde_json::to_vec(status)?)
    }

    fn has_witness_file(&self) -> io::Result<bool> {
        Ok(!matches!(
            read_record::<Witnesses>(&self.updates.join(WITNESSES))?,
            Record::Missing
        ))
    }

    fn write_flat_journal(&self, status: &Status, previous: Option<Witness>) -> io::Result<()> {
        let bytes = serde_json::to_vec(&FlatStatus::from_status(self, status))?;
        let witnesses = Witnesses {
            current: Witness {
                sha256: hex::encode(Sha256::digest(&bytes)),
                prior_rollback: status.prior_rollback.clone(),
                candidate_sha256: status.candidate_sha256.clone(),
                manifest_required: status.manifest_required,
                installer: status.installer.clone(),
            },
            previous,
        };
        // Publish the evidence before the public journal and retain evidence for the current
        // public record in case power fails before the second atomic write.
        write_atomic(
            &self.updates.join(WITNESSES),
            &serde_json::to_vec(&witnesses)?,
        )?;
        write_atomic(&self.updates.join(JOURNAL), &bytes)
    }

    fn find_witness(&self, flat: &FlatStatus) -> io::Result<Option<Witness>> {
        let Record::Valid(witnesses) = read_record::<Witnesses>(&self.updates.join(WITNESSES))?
        else {
            return Ok(None);
        };
        let digest = hex::encode(Sha256::digest(serde_json::to_vec(flat)?));
        Ok([Some(witnesses.current), witnesses.previous]
            .into_iter()
            .flatten()
            .find(|witness| witness.sha256 == digest))
    }
}

fn checked(status: Status, encoding: JournalEncoding) -> Record<JournalFormat> {
    match status.validate() {
        Ok(()) => Record::Valid(JournalFormat::Current(status, encoding)),
        Err(_) => Record::Damaged,
    }
}
