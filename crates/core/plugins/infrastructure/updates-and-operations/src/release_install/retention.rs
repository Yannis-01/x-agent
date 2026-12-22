use super::{
    Build, ReleaseInstall, Status,
    executable::{local_directory, local_metadata},
    strict_read, sync_dir, write_atomic,
};
use crate::release_version::ReleaseVersion;
use std::{
    fs, io,
    path::{Path, PathBuf},
    thread,
};

const RETIRED_PREFIX: &str = ".codeagent-retired-";
const RETIRED_MARKER: &str = "retired-by-codeagent";
const RETIRED_BUILDS: &str = "builds";
pub(super) const STAGE_PREFIX: &str = ".release-";
pub(super) const STAGE_MARKER: &str = "staged-by-codeagent";

impl ReleaseInstall {
    pub(super) fn prune_committed_versions(&self, state: &Status) {
        if let Err(error) = self.retire_obsolete_versions(state) {
            warn_cleanup(&error);
        }
    }

    // Called with both the operation and update locks held.
    fn retire_obsolete_versions(&self, state: &Status) -> io::Result<()> {
        let Some(current) = self.bootable_version_pointer("current.json")? else {
            return Ok(());
        };
        if !current.matches_committed_state(state) || self.previous()? != state.previous {
            return Ok(());
        }
        let versions = self.root.join("versions");
        let mut retired = Vec::new();
        let mut obsolete = Vec::new();
        for entry in fs::read_dir(&versions)?.flatten() {
            let filename = entry.file_name();
            let Some(name) = filename.to_str() else {
                continue;
            };
            let path = entry.path();
            if name.starts_with(RETIRED_PREFIX) && owned_directory(&path, RETIRED_MARKER) {
                retired.push(path);
            } else if ReleaseVersion::parse(name).is_some()
                && matches!(local_directory(&path), Ok(true))
            {
                match self.obsolete_builds(&path, name, &current.build, state.previous.as_ref()) {
                    Ok(builds) => obsolete.extend(builds),
                    Err(error) => warn_cleanup(&error),
                }
            }
        }
        if !obsolete.is_empty() {
            match retire_builds(&versions, &obsolete) {
                Ok(batch) => retired.push(batch),
                Err(error) => warn_cleanup(&error),
            }
        }
        if !retired.is_empty() {
            thread::Builder::new()
                .name("codeagent-release-cleanup".into())
                .spawn(move || {
                    for path in retired {
                        if let Err(error) = delete_retired_builds(&path)
                            && error.kind() != io::ErrorKind::NotFound
                        {
                            warn_cleanup(&error);
                        }
                    }
                })?;
        }
        Ok(())
    }

    fn obsolete_builds(
        &self,
        directory: &Path,
        version: &str,
        current: &Build,
        previous: Option<&Build>,
    ) -> io::Result<Vec<PathBuf>> {
        let mut obsolete = Vec::new();
        for entry in fs::read_dir(directory)?.flatten() {
            let filename = entry.file_name();
            let Some(name) = filename.to_str() else {
                continue;
            };
            let path = entry.path();
            if name.starts_with(STAGE_PREFIX) && owned_directory(&path, STAGE_MARKER) {
                // Holding both release locks rules out a concurrent extraction.
                obsolete.push(path);
                continue;
            }
            let Ok(build) = Build::installed(version, name) else {
                continue;
            };
            if !build.same_directory(current)
                && !previous.is_some_and(|previous| build.same_directory(previous))
                && matches!(self.version_executable(&build), Ok(Some(_)))
            {
                obsolete.push(path);
            }
        }
        Ok(obsolete)
    }
}

fn retire_builds(versions: &Path, obsolete: &[PathBuf]) -> io::Result<PathBuf> {
    let batch = tempfile::Builder::new()
        .prefix(RETIRED_PREFIX)
        .tempdir_in(versions)?;
    let builds = batch.path().join(RETIRED_BUILDS);
    fs::create_dir(&builds)?;
    write_atomic(&batch.path().join(RETIRED_MARKER), b"v1")?;
    sync_dir(versions)?;
    // A visible batch remains eligible for cleanup if the launcher exits before the worker.
    let batch = batch.keep();
    for (index, obsolete) in obsolete.iter().enumerate() {
        if let Err(error) = fs::rename(obsolete, builds.join(index.to_string())) {
            warn_cleanup(&error);
            continue;
        }
        let parent = obsolete
            .parent()
            .expect("build directory has a version parent");
        if let Err(error) = sync_dir(parent) {
            warn_cleanup(&error);
        }
        let _ = fs::remove_dir(parent);
    }
    sync_dir(&builds)?;
    sync_dir(versions)?;
    Ok(batch)
}

fn owned_directory(path: &Path, marker: &str) -> bool {
    let marker = path.join(marker);
    matches!(local_directory(path), Ok(true))
        && matches!(local_metadata(&marker), Ok(Some(metadata)) if metadata.is_file())
        && strict_read(&marker, 2).is_ok_and(|bytes| bytes == b"v1")
}

fn delete_retired_builds(path: &Path) -> io::Result<()> {
    if !owned_directory(path, RETIRED_MARKER) {
        return Ok(());
    }
    let builds = path.join(RETIRED_BUILDS);
    if local_directory(&builds)? {
        fs::remove_dir_all(builds)?;
    }
    // The ownership marker outlives deletion of the payload so cleanup can resume.
    fs::remove_file(path.join(RETIRED_MARKER))?;
    fs::remove_dir(path)
}

fn warn_cleanup(error: &io::Error) {
    agent_telemetry::event!(Warn, "release version cleanup deferred");
    tracing::warn!(target: "codeagent_updates", kind = ?error.kind(), "release version cleanup deferred");
}
