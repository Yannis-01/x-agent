//! File-backed task lists: one directory per session, one JSON record per
//! task, a lock file and a high-water mark of allocated ids.
//!
//! Layout of one session directory:
//!
//! ```text
//! <root>/<session>/
//!   1.json, 2.json, ...   task records
//!   .highwatermark        highest id ever allocated in this session
//!   .lock                 exclusive lock for writers
//! ```
//!
//! Every write holds `.lock`, so concurrent creators cannot allocate the same
//! id. Readers do not lock: a record only ever appears through an atomic
//! rename, so a reader sees either the previous or the next complete record.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};

use task_list_contracts::{
    AddEdgeOutcome, OwnerChange, TaskDraft, TaskList, TaskListError, TaskRecord, TaskStatus,
    TaskUpdate,
};

const LOCK_FILE: &str = ".lock";
const HIGH_WATER_MARK_FILE: &str = ".highwatermark";
/// Lock acquisition retries and backoff window from the task list design.
const LOCK_RETRIES: u32 = 30;
const LOCK_MIN_BACKOFF: Duration = Duration::from_millis(5);
const LOCK_MAX_BACKOFF: Duration = Duration::from_millis(100);
use std::time::Duration;

/// Task lists persisted under one root directory, one subdirectory per session.
pub struct FileTaskList {
    root: PathBuf,
}

impl FileTaskList {
    /// Stores the lists under `root`, creating it on first use.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The root directory that holds every session's list.
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn session_directory(&self, session: &str) -> PathBuf {
        self.root.join(sanitize(session))
    }

    /// Runs `critical` with the session's writer lock held.
    ///
    /// The lock is a file lock, so writers in other processes serialize too.
    /// Acquisition waits with bounded retries instead of failing at once.
    fn with_lock<T>(
        &self,
        session: &str,
        critical: impl FnOnce(&Path) -> Result<T, TaskListError>,
    ) -> Result<T, TaskListError> {
        let directory = self.session_directory(session);
        fs::create_dir_all(&directory).map_err(|error| storage(&error))?;
        let _lock = FileLock::acquire(&directory.join(LOCK_FILE))?;
        critical(&directory)
    }

    fn read_record(&self, directory: &Path, id: &str) -> Result<Option<TaskRecord>, TaskListError> {
        if !is_record_id(id) {
            return Ok(None);
        }
        let path = directory.join(format!("{id}.json"));
        let content = match fs::read_to_string(&path) {
            Ok(content) => content,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(storage(&error)),
        };
        match serde_json::from_str::<TaskRecord>(&content) {
            Ok(record) => Ok(Some(record)),
            // A record that fails validation reads as absent, matching the
            // fail-soft read contract. It stays on disk for diagnosis.
            Err(_) => Ok(None),
        }
    }

    fn write_record(directory: &Path, record: &TaskRecord) -> Result<(), TaskListError> {
        write_atomically(
            &directory.join(format!("{}.json", record.id)),
            &serde_json::to_vec_pretty(record)
                .map_err(|error| TaskListError::Storage(error.to_string()))?,
        )
    }

    /// Highest numeric id among the stored records.
    fn highest_stored_id(directory: &Path) -> Result<u64, TaskListError> {
        let mut highest = 0;
        for id in stored_ids(directory)? {
            highest = highest.max(id);
        }
        Ok(highest)
    }

    fn high_water_mark(directory: &Path) -> u64 {
        fs::read_to_string(directory.join(HIGH_WATER_MARK_FILE))
            .ok()
            .and_then(|content| content.trim().parse().ok())
            .unwrap_or(0)
    }

    fn write_high_water_mark(directory: &Path, value: u64) -> Result<(), TaskListError> {
        write_atomically(
            &directory.join(HIGH_WATER_MARK_FILE),
            value.to_string().as_bytes(),
        )
    }
}

impl TaskList for FileTaskList {
    fn create(&self, session: &str, draft: TaskDraft) -> Result<String, TaskListError> {
        self.with_lock(session, |directory| {
            // Both sources are needed: the mark keeps a deleted id from being
            // reused, the stored records keep a lost or stale mark from
            // allocating an id that already exists.
            let id = Self::highest_stored_id(directory)?.max(Self::high_water_mark(directory)) + 1;
            let record = TaskRecord {
                id: id.to_string(),
                subject: draft.subject,
                description: draft.description,
                active_form: draft.active_form,
                owner: draft.owner,
                created_by: draft.created_by,
                status: TaskStatus::Pending,
                blocks: Vec::new(),
                blocked_by: Vec::new(),
                metadata: draft.metadata,
            };
            Self::write_record(directory, &record)?;
            Self::write_high_water_mark(directory, id)?;
            Ok(record.id)
        })
    }

    fn get(&self, session: &str, id: &str) -> Result<Option<TaskRecord>, TaskListError> {
        self.read_record(&self.session_directory(session), id)
    }

    fn list(&self, session: &str) -> Result<Vec<TaskRecord>, TaskListError> {
        let directory = self.session_directory(session);
        let mut records = Vec::new();
        for id in stored_ids(&directory)? {
            if let Some(record) = self.read_record(&directory, &id.to_string())? {
                records.push(record);
            }
        }
        records.sort_by(|left, right| id_key(&left.id).cmp(&id_key(&right.id)));
        Ok(records)
    }

    fn update(
        &self,
        session: &str,
        id: &str,
        update: TaskUpdate,
    ) -> Result<Option<TaskRecord>, TaskListError> {
        self.with_lock(session, |directory| {
            let Some(mut record) = self.read_record(directory, id)? else {
                return Ok(None);
            };
            if let Some(subject) = update.subject {
                record.subject = subject;
            }
            if let Some(description) = update.description {
                record.description = description;
            }
            if let Some(active_form) = update.active_form {
                record.active_form = Some(active_form);
            }
            match update.owner {
                Some(OwnerChange::Set(owner)) => record.owner = Some(owner),
                Some(OwnerChange::Clear) => record.owner = None,
                None => {}
            }
            if let Some(status) = update.status {
                record.status = status;
            }
            if let Some(metadata) = update.metadata {
                for (key, value) in metadata {
                    if value.is_null() {
                        record.metadata.remove(&key);
                    } else {
                        record.metadata.insert(key, value);
                    }
                }
            }
            Self::write_record(directory, &record)?;
            Ok(Some(record))
        })
    }

    fn delete(&self, session: &str, id: &str) -> Result<bool, TaskListError> {
        self.with_lock(session, |directory| {
            let Some(_) = self.read_record(directory, id)? else {
                return Ok(false);
            };
            let numeric = id.parse::<u64>().unwrap_or(0);
            if numeric > Self::high_water_mark(directory) {
                Self::write_high_water_mark(directory, numeric)?;
            }
            match fs::remove_file(directory.join(format!("{id}.json"))) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
                Err(error) => return Err(storage(&error)),
            }
            // Dropping a task also drops the edges that pointed at it.
            for mut other in self.list_locked(directory)? {
                let blocks = other
                    .blocks
                    .iter()
                    .filter(|other| other.as_str() != id)
                    .cloned()
                    .collect::<Vec<_>>();
                let blocked_by = other
                    .blocked_by
                    .iter()
                    .filter(|other| other.as_str() != id)
                    .cloned()
                    .collect::<Vec<_>>();
                if blocks != other.blocks || blocked_by != other.blocked_by {
                    other.blocks = blocks;
                    other.blocked_by = blocked_by;
                    Self::write_record(directory, &other)?;
                }
            }
            Ok(true)
        })
    }

    fn add_edge(
        &self,
        session: &str,
        blocker: &str,
        blocked: &str,
    ) -> Result<AddEdgeOutcome, TaskListError> {
        self.with_lock(session, |directory| {
            let Some(mut blocker_record) = self.read_record(directory, blocker)? else {
                return Ok(AddEdgeOutcome::TaskNotFound);
            };
            let Some(mut blocked_record) = self.read_record(directory, blocked)? else {
                return Ok(AddEdgeOutcome::TaskNotFound);
            };
            if blocker == blocked {
                return Ok(AddEdgeOutcome::SelfDependency);
            }
            if blocker_record.blocks.iter().any(|id| id == blocked)
                && blocked_record.blocked_by.iter().any(|id| id == blocker)
            {
                return Ok(AddEdgeOutcome::AlreadyPresent);
            }
            if creates_cycle(&self.list_locked(directory)?, blocker, blocked) {
                return Ok(AddEdgeOutcome::CycleDetected);
            }
            if !blocker_record.blocks.iter().any(|id| id == blocked) {
                blocker_record.blocks.push(blocked.to_owned());
            }
            if !blocked_record.blocked_by.iter().any(|id| id == blocker) {
                blocked_record.blocked_by.push(blocker.to_owned());
            }
            Self::write_record(directory, &blocker_record)?;
            Self::write_record(directory, &blocked_record)?;
            Ok(AddEdgeOutcome::Added)
        })
    }
}

impl FileTaskList {
    /// Lists records while the caller already holds the session lock.
    fn list_locked(&self, directory: &Path) -> Result<Vec<TaskRecord>, TaskListError> {
        let mut records = Vec::new();
        for id in stored_ids(directory)? {
            if let Some(record) = self.read_record(directory, &id.to_string())? {
                records.push(record);
            }
        }
        records.sort_by(|left, right| id_key(&left.id).cmp(&id_key(&right.id)));
        Ok(records)
    }
}

/// Numeric ids of the records stored in `directory`, in ascending order.
fn stored_ids(directory: &Path) -> Result<Vec<u64>, TaskListError> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(storage(&error)),
    };
    let mut ids = BTreeSet::new();
    for entry in entries {
        let path = entry.map_err(|error| storage(&error))?.path();
        if path.extension().and_then(|value| value.to_str()) != Some("json") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|value| value.to_str()) else {
            continue;
        };
        if let Ok(id) = stem.parse::<u64>() {
            ids.insert(id);
        }
    }
    Ok(ids.into_iter().collect())
}

/// Whether `blocker -> blocked` would close a cycle: it does when `blocker`
/// already depends, directly or transitively, on `blocked`.
fn creates_cycle(records: &[TaskRecord], blocker: &str, blocked: &str) -> bool {
    let by_id: BTreeMap<&str, &TaskRecord> = records
        .iter()
        .map(|record| (record.id.as_str(), record))
        .collect();
    let mut stack = vec![blocked];
    let mut visited = BTreeSet::new();
    while let Some(current) = stack.pop() {
        if current == blocker {
            return true;
        }
        if !visited.insert(current) {
            continue;
        }
        if let Some(record) = by_id.get(current) {
            stack.extend(record.blocks.iter().map(String::as_str));
        }
    }
    false
}

fn id_key(id: &str) -> (u64, &str) {
    (id.parse::<u64>().unwrap_or(u64::MAX), id)
}

fn is_record_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit())
}

/// Keeps a session id usable as one path component.
fn sanitize(component: &str) -> String {
    let sanitized: String = component
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_') {
                character
            } else {
                '-'
            }
        })
        .collect();
    if sanitized.is_empty() {
        "-".to_owned()
    } else {
        sanitized
    }
}

fn storage(error: &io::Error) -> TaskListError {
    TaskListError::Storage(error.to_string())
}

/// An exclusive advisory lock on one file, released when dropped.
///
/// The file handle is kept for its lock state: dropping it releases the lock.
struct FileLock(#[allow(dead_code)] File);

impl FileLock {
    /// Opens or creates `path` and locks it, retrying within the bounded
    /// budget before giving up.
    fn acquire(path: &Path) -> Result<Self, TaskListError> {
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)
            .map_err(|error| TaskListError::Locked(error.to_string()))?;
        let mut backoff = LOCK_MIN_BACKOFF;
        for attempt in 0..=LOCK_RETRIES {
            match try_lock(&file) {
                Ok(()) => return Ok(Self(file)),
                Err(error) if is_lock_contention(&error) => {
                    if attempt == LOCK_RETRIES {
                        break;
                    }
                    std::thread::sleep(backoff);
                    backoff = (backoff * 2).min(LOCK_MAX_BACKOFF);
                }
                Err(error) => return Err(TaskListError::Locked(error.to_string())),
            }
        }
        Err(TaskListError::Locked("gave up after 30 retries".into()))
    }
}

#[cfg(windows)]
fn try_lock(file: &File) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx,
    };
    use windows_sys::Win32::System::IO::OVERLAPPED;
    let mut overlapped = OVERLAPPED::default();
    // SAFETY: the handle is live for the call and the lock range is a valid
    // one-byte region at offset 0 of a regular file.
    let result = unsafe {
        LockFileEx(
            file.as_raw_handle(),
            LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
            0,
            1,
            0,
            &mut overlapped,
        )
    };
    if result != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(windows)]
fn is_lock_contention(error: &io::Error) -> bool {
    // LockFileEx reports a held lock as ERROR_LOCK_VIOLATION (33).
    error.raw_os_error() == Some(33)
}

#[cfg(not(windows))]
fn try_lock(file: &File) -> io::Result<()> {
    use std::os::unix::io::AsRawFd;
    // SAFETY: the descriptor is live and flock only inspects or sets the lock
    // state of the open file description.
    let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(windows))]
fn is_lock_contention(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::WouldBlock
}

/// Writes `bytes` through a sibling temporary file and renames it over
/// `path`, so readers never observe a partially written record.
fn write_atomically(path: &Path, bytes: &[u8]) -> Result<(), TaskListError> {
    let directory = path
        .parent()
        .ok_or_else(|| TaskListError::Storage("record path has no parent".into()))?;
    fs::create_dir_all(directory).map_err(|error| storage(&error))?;
    let temporary = directory.join(format!(
        ".{}.tmp",
        path.file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("record")
    ));
    {
        let mut file = File::create(&temporary).map_err(|error| storage(&error))?;
        file.write_all(bytes).map_err(|error| storage(&error))?;
        file.sync_all().map_err(|error| storage(&error))?;
    }
    match fs::rename(&temporary, path) {
        Ok(()) => Ok(()),
        Err(error) => {
            let _ = fs::remove_file(&temporary);
            Err(storage(&error))
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/store.rs"]
mod tests;
