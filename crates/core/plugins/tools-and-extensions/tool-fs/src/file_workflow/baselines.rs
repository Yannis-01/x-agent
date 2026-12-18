//! Observations belong to one file suite generation, never to the process.
//! The canonical FS still performs the atomic publication check.
use super::FileControl;
use fs_contracts::{FileSystemService, FsError, FsErrorCode, FsStat, FsTarget, FsVersion};
use std::{
    collections::{BTreeMap, BTreeSet, hash_map::RandomState},
    hash::BuildHasher,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const RETENTION: Duration = Duration::from_secs(3600);
const MAX_FILES: usize = 16_384;
type Key = (String, PathBuf);

#[derive(Clone)]
struct Observed {
    when: Instant,
    version: Option<FsVersion>,
    digest: Option<u64>,
}

#[derive(Default)]
struct History {
    files: BTreeMap<Key, Observed>,
    order: BTreeSet<(Instant, Key)>,
}

impl History {
    fn record(&mut self, key: Key, observation: Observed) {
        let when = observation.when;
        if let Some(old) = self.files.insert(key.clone(), observation) {
            self.order.remove(&(old.when, key.clone()));
        }
        self.order.insert((when, key));
        self.expire(when);
    }

    fn expire(&mut self, now: Instant) {
        while let Some((when, _)) = self.order.first() {
            if self.files.len() <= MAX_FILES && now.saturating_duration_since(*when) < RETENTION {
                break;
            }
            if let Some((_, key)) = self.order.pop_first() {
                self.files.remove(&key);
            }
        }
    }
}

#[derive(Clone)]
pub(crate) struct FileAccess {
    pub(crate) storage: Arc<FileSystemService>,
    hash: RandomState,
    history: Arc<Mutex<History>>,
}

impl From<Arc<FileSystemService>> for FileAccess {
    fn from(storage: Arc<FileSystemService>) -> Self {
        Self {
            storage,
            hash: RandomState::new(),
            history: Default::default(),
        }
    }
}

impl FileAccess {
    fn digest(&self, text: &str) -> u64 {
        if text.contains("\r\n") {
            self.hash.hash_one(text.replace("\r\n", "\n"))
        } else {
            self.hash.hash_one(text)
        }
    }

    fn key(control: &FileControl, target: &FsTarget) -> Option<Key> {
        let session = control.bound_session()?;
        Some((session.to_owned(), target.key().as_path().to_path_buf()))
    }

    /// Whether this session still holds an observation of `target`. A call that
    /// keeps no observations (no bound session) is exempt from the check.
    pub(crate) fn retained(&self, control: &FileControl, target: &FsTarget) -> bool {
        let Some(key) = Self::key(control, target) else {
            return true;
        };
        let mut history = self.history.lock().unwrap_or_else(|e| e.into_inner());
        history.expire(Instant::now());
        history.files.contains_key(&key)
    }

    pub(crate) fn observe(
        &self,
        control: &FileControl,
        target: &FsTarget,
        version: Option<FsVersion>,
        text: Option<&str>,
    ) {
        let Some(key) = Self::key(control, target) else {
            return;
        };
        let digest = text
            .filter(|v| v.len() <= crate::read_utf8::READ_BYTE_LIMIT)
            .map(|text| self.digest(text));
        let mut history = self.history.lock().unwrap_or_else(|e| e.into_inner());
        history.record(
            key,
            Observed {
                when: Instant::now(),
                version,
                digest,
            },
        );
    }

    /// Without a retained observation the original in-call stat guard still applies.
    /// A commit without an attributable version always needs a fresh Read.
    pub(crate) async fn expected(
        &self,
        target: &FsTarget,
        control: &FileControl,
    ) -> Result<Option<FsStat>, FsError> {
        let observed = Self::key(control, target).and_then(|key| {
            let mut history = self.history.lock().unwrap_or_else(|e| e.into_inner());
            history.expire(Instant::now());
            history.files.get(&key).cloned()
        });
        let current = self.storage.stat(target, control.signal()).await?;
        let Some(observed) = observed else {
            return Ok(current);
        };
        let stale = || {
            FsError::new(
                FsErrorCode::StaleVersion,
                "file changed since last observation",
            )
        };
        let version = observed.version.ok_or_else(stale)?;
        if current.as_ref().is_none_or(|stat| stat.version != version) {
            return Err(stale());
        }
        if let Some(digest) = observed.digest {
            let verified = self.storage.read_text(target, control.signal()).await?;
            if verified.version != version || self.digest(&verified.text) != digest {
                return Err(stale());
            }
        }
        Ok(current)
    }
}

#[cfg(test)]
#[path = "../../tests/unit/file_workflow/baselines.rs"]
mod tests;
