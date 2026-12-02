//! One-time input from Core to the native preparation process.

use super::{
    Build, METADATA_LIMIT, PrepareOutcome, ReleaseInstall, installation::read_public_key, invalid,
    strict_read, sync_dir,
};
#[cfg(any(windows, target_os = "linux"))]
use super::{InstallerKind, installer::InstallerInput};
use crate::release_version::ReleaseVersion;
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReleaseSelection {
    pub candidate_version: String,
    pub candidate_commit_id: Option<String>,
}

impl ReleaseSelection {
    pub(crate) fn new(version: String, commit: Option<String>) -> io::Result<Self> {
        let selection = Self {
            candidate_version: version,
            candidate_commit_id: commit,
        };
        selection.validate()?;
        Ok(selection)
    }

    pub(super) fn validate(&self) -> io::Result<()> {
        if ReleaseVersion::parse(&self.candidate_version).is_none()
            || self.candidate_commit_id.as_ref().is_some_and(|commit| {
                !(7..=40).contains(&commit.len())
                    || !commit.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
        {
            return Err(invalid("invalid catalog release identity"));
        }
        Ok(())
    }

    pub(crate) fn matches(&self, build: &Build) -> bool {
        self.candidate_version == build.version
            && self.candidate_commit_id.as_ref().is_none_or(|commit| {
                build
                    .commit_id
                    .as_bytes()
                    .get(..commit.len())
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case(commit.as_bytes()))
            })
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateTask {
    pub generation: u64,
    pub local_path: PathBuf,
    pub signature: String,
    pub public_key: String,
    pub sha256: String,
    pub target: ReleaseSelection,
}

#[cfg(any(windows, target_os = "linux"))]
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct InstallerTask {
    pub kind: InstallerKind,
    pub generation: u64,
    pub local_path: PathBuf,
    pub sha256: String,
    pub target: ReleaseSelection,
    pub build_time: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
}

#[cfg(any(windows, target_os = "linux"))]
#[derive(Deserialize)]
#[serde(untagged)]
enum SubmittedTask {
    Archive(UpdateTask),
    Installer(InstallerTask),
}

impl ReleaseInstall {
    pub fn prepare_task(&self, task_path: &Path) -> io::Result<PrepareOutcome> {
        let _lock = self.update_lock()?;
        let directory = self.download_directory()?;
        if task_path.parent() != Some(directory.as_path()) {
            return Err(invalid("update task is outside the download directory"));
        }
        let bytes = take_task(task_path)?;
        #[cfg(any(windows, target_os = "linux"))]
        let task = match serde_json::from_slice::<SubmittedTask>(&bytes)? {
            SubmittedTask::Archive(task) => task,
            SubmittedTask::Installer(task) => {
                let source = task_source(&task.local_path, &directory)?;
                let digest = decode_hex(&task.sha256)?;
                let mut state = self.online_download_state(task.generation)?;
                let result = self.stage_installer(
                    &mut state,
                    InstallerInput {
                        kind: task.kind,
                        target: task.target,
                        build_time: task.build_time,
                        expected: Some(digest),
                        signature: task.signature.as_deref().map(decode_hex).transpose()?,
                    },
                    source,
                );
                return self.finish_prepare(&mut state, result);
            }
        };
        #[cfg(not(any(windows, target_os = "linux")))]
        let task: UpdateTask = serde_json::from_slice(&bytes)?;
        task.target.validate()?;
        let source = task_source(&task.local_path, &directory)?;
        let signature: [u8; 64] = decode_hex(&task.signature)?;
        let public_key: [u8; 32] = decode_hex(&task.public_key)?;
        if read_public_key(&self.root)?
            .is_some_and(|installed| !installed.eq_ignore_ascii_case(&task.public_key))
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "update task key does not match the installed release key",
            ));
        }
        let _: [u8; 32] = decode_hex(&task.sha256)?;
        self.prepare_verified(
            source,
            &signature,
            &public_key,
            Some(&task.sha256),
            Some(task.generation),
            |build| task.target.matches(build),
        )
    }
}

fn task_source(path: &Path, directory: &Path) -> io::Result<fs::File> {
    if path.parent() != Some(directory)
        || !super::executable::local_metadata(path)?.is_some_and(|metadata| metadata.is_file())
    {
        return Err(invalid("update artifact is outside the download directory"));
    }
    fs::File::open(path)
}

pub(super) fn take_task(path: &Path) -> io::Result<Vec<u8>> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(invalid("update task is not a regular file"));
    }
    let bytes = strict_read(path, METADATA_LIMIT);
    // Consume the handoff before executing it, including if parsing or preparation fails.
    fs::remove_file(path)?;
    sync_dir(
        path.parent()
            .ok_or_else(|| invalid("update task directory is missing"))?,
    )?;
    bytes
}

pub(super) fn decode_hex<const N: usize>(value: &str) -> io::Result<[u8; N]> {
    let mut output = [0; N];
    hex::decode_to_slice(value, &mut output)
        .map_err(|_| invalid("invalid update task digest or key"))?;
    Ok(output)
}

/// The subprocess protocol keeps NoOp separate from a staged update and classifies verification failures.
pub fn prepare_task_exit_code(result: io::Result<PrepareOutcome>) -> u8 {
    match result {
        Ok(PrepareOutcome::Staged) => 0,
        Ok(PrepareOutcome::NoUpdateNeeded) => 3,
        Err(error) => {
            eprintln!("CodeAgent updater: {error}");
            match error.kind() {
                io::ErrorKind::InvalidData => 4,
                io::ErrorKind::WouldBlock | io::ErrorKind::AlreadyExists => 5,
                io::ErrorKind::PermissionDenied => 6,
                _ => 1,
            }
        }
    }
}
