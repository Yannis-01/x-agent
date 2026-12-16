//! Record private execution ownership without retaining prompt or output text.
use codeagent_plugin_cli_headless_commands::HeadlessAccepted;
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};

const MARKER: &str = "private-run-v1.json";
pub(super) type Delivery = Arc<OnceLock<Run>>;

#[derive(Clone)]
pub(super) struct Run {
    dir: PathBuf,
    completed: Arc<OnceLock<String>>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    directory: String,
    accepted: Option<HeadlessAccepted>,
    run_id: Option<String>,
    delivered_at: Option<u64>,
    #[serde(default)]
    reclaim_candidate: bool,
}

fn now() -> io::Result<u64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_secs())
}

impl Run {
    pub(super) fn create(root: &Path) -> io::Result<Self> {
        let runs = root.join("runs");
        core_bootstrap_runtime::host::create_data_dir(&runs)?;
        let runs = checked_directory(&runs)?;
        let dir = tempfile::Builder::new()
            .prefix("headless-")
            .tempdir_in(runs)?;
        write(
            dir.path(),
            &Record {
                directory: name(dir.path())?.to_owned(),
                accepted: None,
                run_id: None,
                delivered_at: None,
                reclaim_candidate: false,
            },
        )?;
        Ok(Self {
            dir: dir.keep(),
            completed: Arc::default(),
        })
    }
    pub(super) fn path(&self) -> &Path {
        &self.dir
    }
    pub(super) fn accept(&self, receipt: HeadlessAccepted) -> io::Result<()> {
        let mut record = read(&self.dir)?;
        record.accepted = Some(receipt);
        write(&self.dir, &record)
    }
    pub(super) fn settled(&self, run_id: String) {
        let _ = self.completed.set(run_id);
    }
    pub(super) fn delivered(&self) -> io::Result<()> {
        let Some(id) = self.completed.get() else {
            return Ok(());
        };
        let mut record = read(&self.dir)?;
        if record.accepted.is_none() {
            return Ok(());
        }
        record.run_id = Some(id.clone());
        record.delivered_at = Some(now()?);
        record.reclaim_candidate = true;
        write(&self.dir, &record)
    }
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid private run ownership")
}

fn name(dir: &Path) -> io::Result<&str> {
    dir.file_name()
        .and_then(|s| s.to_str())
        .filter(|s| s.starts_with("headless-"))
        .ok_or_else(invalid)
}

fn checked_directory(path: &Path) -> io::Result<PathBuf> {
    let metadata = fs::symlink_metadata(path)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return Err(invalid());
        }
    }
    if !metadata.is_dir() {
        return Err(invalid());
    }
    path.canonicalize()
}

fn read(dir: &Path) -> io::Result<Record> {
    let path = dir.join(MARKER);
    let meta = fs::symlink_metadata(&path)?;
    if !meta.is_file() || meta.len() > 4096 {
        return Err(invalid());
    }
    let record: Record = serde_json::from_slice(&fs::read(path)?)?;
    if name(dir)? != record.directory {
        return Err(invalid());
    }
    Ok(record)
}

fn write(dir: &Path, record: &Record) -> io::Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(tmp.as_file_mut(), record)?;
    tmp.as_file().sync_all()?;
    tmp.persist(dir.join(MARKER)).map_err(|e| e.error)?;
    Ok(())
}

#[cfg(test)]
#[path = "../../tests/unit/cli/tests/private_runs.rs"]
mod tests;
