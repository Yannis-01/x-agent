//! A single owner orders appends and only advances a baseline after a complete write.
use super::projection::{Partial, Snapshot};
use chrono::{DateTime, SecondsFormat, Utc};
use flate2::{Compression, write::GzEncoder};
use same_file::Handle;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, RwLock,
        mpsc::{SyncSender, sync_channel},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

#[cfg(test)]
#[path = "../../tests/unit/request_log/writer.rs"]
mod tests;

const ROTATE: u64 = 5 << 20;
const MAX_BYTES: u64 = 100 << 20;
const ACTIVE: &str = "requests.jsonl.gz";
const MAX_FILES: usize = 128;
const CACHE_BYTES: usize = 32 << 20;

#[derive(Clone)]
pub(crate) struct Identity {
    pub session: String,
    pub request: String,
    pub source: String,
    pub agent: Option<String>,
}

pub(crate) enum Payload {
    Request(Arc<Snapshot>),
    Error(u16, Option<Vec<u8>>),
    Abort(&'static str, Partial),
}
pub(crate) struct Entry {
    dir: PathBuf,
    id: Identity,
    attempt: u32,
    payload: Payload,
    time: DateTime<Utc>,
    at: Instant,
}
impl Entry {
    pub fn new(dir: PathBuf, id: Identity, attempt: u32, payload: Payload) -> Self {
        Self {
            dir,
            id,
            attempt,
            payload,
            time: Utc::now(),
            at: Instant::now(),
        }
    }
}

type SessionLookup = Box<dyn Fn(&str) -> Option<PathBuf> + Send + Sync + 'static>;

enum QueueState {
    Pending(SessionLookup),
    Running {
        sender: SyncSender<Entry>,
        thread: Option<JoinHandle<()>>,
    },
    Closed,
}

fn spawn_worker(
    lookup: impl Fn(&str) -> Option<PathBuf> + Send + 'static,
) -> io::Result<(SyncSender<Entry>, JoinHandle<()>)> {
    let (tx, rx) = sync_channel::<Entry>(32);
    let thread = thread::Builder::new()
        .name("llm-request".into())
        .spawn(move || {
            let mut writer = Writer::default();
            for entry in rx {
                if prepare_session(&entry, &lookup) {
                    writer.record(entry);
                }
            }
        })?;
    Ok((tx, thread))
}

/// Only shutdown takes a blocking lock. The consumer never holds this lock.
#[derive(Clone)]
pub(crate) struct Queue(Arc<RwLock<QueueState>>);
impl Queue {
    fn new(sender: SyncSender<Entry>) -> Self {
        Self(Arc::new(RwLock::new(QueueState::Running {
            sender,
            thread: None,
        })))
    }
    pub fn lazy(lookup: impl Fn(&str) -> Option<PathBuf> + Send + Sync + 'static) -> Self {
        Self(Arc::new(RwLock::new(QueueState::Pending(Box::new(lookup)))))
    }
    #[allow(dead_code)]
    pub fn start(
        lookup: impl Fn(&str) -> Option<PathBuf> + Send + 'static,
    ) -> io::Result<(Self, JoinHandle<()>)> {
        let (tx, thread) = spawn_worker(lookup)?;
        Ok((Self::new(tx), thread))
    }
    pub fn submit(&self, entry: Entry) -> bool {
        match self.0.try_read() {
            Ok(guard) => match &*guard {
                QueueState::Running { sender, .. } => return sender.try_send(entry).is_ok(),
                QueueState::Closed => return false,
                QueueState::Pending(_) => {}
            },
            Err(_) => return false,
        }
        let Ok(mut guard) = self.0.try_write() else {
            return false;
        };
        match std::mem::replace(&mut *guard, QueueState::Closed) {
            QueueState::Pending(lookup) => match spawn_worker(lookup) {
                Ok((sender, thread)) => {
                    let sent = sender.try_send(entry).is_ok();
                    *guard = QueueState::Running {
                        sender,
                        thread: Some(thread),
                    };
                    sent
                }
                Err(error) => {
                    agent_telemetry::event!(Warn, "model request recorder could not start");
                    tracing::warn!(
                        error.type = ?error.kind(),
                        "model request recorder could not start"
                    );
                    false
                }
            },
            state @ QueueState::Running { .. } => {
                let sent = if let QueueState::Running { sender, .. } = &state {
                    sender.try_send(entry).is_ok()
                } else {
                    false
                };
                *guard = state;
                sent
            }
            QueueState::Closed => false,
        }
    }
    pub fn close(&self) -> Option<JoinHandle<()>> {
        let Ok(mut state) = self.0.write() else {
            return None;
        };
        match std::mem::replace(&mut *state, QueueState::Closed) {
            QueueState::Running { thread, .. } => thread,
            QueueState::Pending(_) | QueueState::Closed => None,
        }
    }
}

#[derive(Default)]
struct Writer {
    files: HashMap<PathBuf, FileState>,
    write_failures: u64,
}
type Key = (Option<String>, String);
#[derive(Default)]
struct FileState {
    recent: VecDeque<Instant>,
    length: u64,
    file: Option<Handle>,
    baselines: HashMap<Key, (Value, usize)>,
}
impl FileState {
    fn admit(&mut self, now: Instant) -> bool {
        while self
            .recent
            .front()
            .is_some_and(|t| now.saturating_duration_since(*t) >= Duration::from_secs(1))
        {
            self.recent.pop_front();
        }
        if self.recent.len() >= 10 {
            return false;
        }
        self.recent.push_back(now);
        true
    }
}

impl Writer {
    /// Sample repeated I/O failures without exposing paths or model content.
    fn record(&mut self, entry: Entry) {
        if let Err(error) = self.write(entry) {
            self.write_failures = self.write_failures.saturating_add(1);
            if self.write_failures.is_power_of_two() {
                agent_telemetry::event!(Warn, "model request recording failed");
                tracing::warn!(
                    error.type = ?error.kind(),
                    write_failures = self.write_failures,
                    "model request recording failed"
                );
            }
        }
    }

    fn write(&mut self, entry: Entry) -> io::Result<()> {
        let Entry {
            dir,
            id,
            attempt,
            payload,
            time,
            at,
        } = entry;
        if self.files.len() >= MAX_FILES
            && !self.files.contains_key(&dir)
            && let Some(oldest) = self
                .files
                .iter()
                .min_by_key(|(_, s)| s.recent.back())
                .map(|(p, _)| p.clone())
        {
            self.files.remove(&oldest);
        }
        let state = self.files.entry(dir.clone()).or_default();
        if !state.admit(at) {
            return Ok(());
        }
        let path = dir.join(ACTIVE);
        let size = match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_file() => meta.len(),
            Ok(_) => return Err(io::Error::other("invalid recording file")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => 0,
            Err(e) => return Err(e),
        };
        let rotating = size >= ROTATE;
        // Keep an open identity, not just a byte count. A replacement can
        // have exactly the same length. Unknown identities force a full row.
        let current = Handle::from_path(&path).ok();
        if rotating || size != state.length || current.is_none() || current != state.file {
            state.baselines.clear();
        }
        let mut row = json!({
            "timestamp": time.to_rfc3339_opts(SecondsFormat::Millis, true),
            "requestId": id.request,
            "sessionId": id.session,
            "querySource": id.source,
            "attemptNumber": attempt,
        });
        if let Some(agent) = &id.agent {
            row["agentId"] = json!(agent);
        }
        let key = (id.agent, id.source);
        let mut next = None;
        match payload {
            Payload::Request(snapshot) => {
                let params = snapshot.params();
                let full_len = serde_json::to_vec(&params)?.len();
                let patch = state
                    .baselines
                    .get(&key)
                    .map(|(old, _)| delta(old, &params));
                if let Some(patch) = patch
                    && serde_json::to_vec(&patch)?.len() < full_len
                {
                    row["type"] = json!("diff");
                    row["delta"] = patch;
                    next = Some((params, full_len));
                } else {
                    row["type"] = json!("full");
                    row["params"] = params;
                    next = Some((Value::Null, full_len));
                }
            }
            Payload::Error(status, body) => {
                let body = body
                    .map(|b| {
                        serde_json::from_slice(&b)
                            .unwrap_or_else(|_| json!(String::from_utf8_lossy(&b)))
                    })
                    .unwrap_or(Value::Null);
                let message = body
                    .pointer("/error/message")
                    .or_else(|| body.get("message"))
                    .and_then(Value::as_str)
                    .or_else(|| body.as_str())
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("HTTP {status}"));
                row["type"] = json!("error");
                row["httpStatus"] = json!(status);
                row["message"] = json!(message);
                row["errorBody"] = body;
            }
            Payload::Abort(reason, partial) => {
                row["type"] = json!("abort");
                row["reason"] = json!(reason);
                partial.fill(&mut row);
            }
        }
        let mut line = serde_json::to_vec(&row)?;
        line.push(b'\n');
        let before = if rotating { 0 } else { size };
        if !accept_size(if size >= MAX_BYTES { 0 } else { size }, line.len()) {
            return Ok(());
        }
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(&line)?;
        let member = encoder.finish()?;
        if !member_fits(before, member.len()) {
            return Ok(());
        }
        prepare_directory(&dir)?;
        if rotating {
            drop(current);
            state.file = None;
            rotate(&dir)?;
        }
        let mut options = OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&path)?;
        let target = Handle::from_file(file.try_clone()?).ok();
        if file.metadata()?.len() != before
            || (row["type"] == "diff" && (target.is_none() || target != state.file))
        {
            state.baselines.clear();
            return Err(io::Error::other("recording changed during append"));
        }
        if let Err(e) = file.write_all(&member) {
            let _ = file.set_len(before);
            return Err(e);
        }
        state.length = before.saturating_add(member.len() as u64);
        state.file = target;
        if let Some((mut params, len)) = next {
            if params.is_null() {
                params = row["params"].take();
            }
            state.baselines.insert(key, (params, len));
            self.trim_cache();
        }
        Ok(())
    }

    fn trim_cache(&mut self) {
        let mut used = self
            .files
            .values()
            .flat_map(|f| f.baselines.values())
            .fold(0usize, |sum, (_, bytes)| sum.saturating_add(*bytes));
        while used > CACHE_BYTES {
            let Some(file) = self
                .files
                .values_mut()
                .filter(|f| !f.baselines.is_empty())
                .min_by_key(|f| f.recent.back().copied())
            else {
                break;
            };
            for (_, (_, len)) in file.baselines.drain() {
                used = used.saturating_sub(len);
            }
        }
    }
}

fn accept_size(size: u64, bytes: usize) -> bool {
    size < MAX_BYTES && (size < (50 << 20) || bytes <= 65536)
}

fn member_fits(size: u64, compressed: usize) -> bool {
    size.saturating_add(compressed as u64) <= MAX_BYTES
}

// SessionService computes a path lazily. Only a still-registered session may
// initialize it. A close, delete or cwd migration invalidates queued paths.
fn prepare_session(entry: &Entry, lookup: &impl Fn(&str) -> Option<PathBuf>) -> bool {
    let Some(session) = entry.dir.parent() else {
        return false;
    };
    let current = || lookup(&entry.id.session).as_deref() == Some(session);
    if !current() {
        return false;
    }
    if !session.exists() {
        let Some(project) = session.parent() else {
            return false;
        };
        if fs::create_dir_all(project).is_err() || !current() || prepare_directory(session).is_err()
        {
            return false;
        }
        if !current() {
            // A concurrent delete may have finished while creating this empty directory.
            let _ = fs::remove_dir(session);
            return false;
        }
    }
    fs::symlink_metadata(session).is_ok_and(|meta| meta.is_dir())
}

fn prepare_directory(dir: &Path) -> io::Result<()> {
    let builder = fs::DirBuilder::new();
    #[cfg(unix)]
    let builder = {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = builder;
        builder.mode(0o700);
        builder
    };
    if let Err(error) = builder.create(dir)
        && error.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(error);
    }
    if !fs::symlink_metadata(dir)?.is_dir() {
        return Err(io::Error::other("invalid recording directory"));
    }
    Ok(())
}

fn rotate(dir: &Path) -> io::Result<()> {
    for n in (1..=3).rev() {
        let from = if n == 1 {
            dir.join(ACTIVE)
        } else {
            dir.join(format!("requests.{}.jsonl.gz", n - 1))
        };
        let to = dir.join(format!("requests.{n}.jsonl.gz"));
        match fs::rename(from, to) {
            Err(e) if n != 1 && e.kind() == io::ErrorKind::NotFound => continue,
            result => result?,
        }
    }
    Ok(())
}

/// RFC 6902 for the fixed top-level keys. Preserve unchanged message prefixes.
fn delta(old: &Value, new: &Value) -> Value {
    let mut ops = Vec::new();
    for (key, value) in new.as_object().into_iter().flatten() {
        let previous = old.get(key);
        if previous == Some(value) {
            continue;
        }
        let path = format!("/{key}");
        if let (Some(previous), Some(current)) =
            (previous.and_then(Value::as_array), value.as_array())
            && current.starts_with(previous)
        {
            for item in current.iter().skip(previous.len()) {
                ops.push(json!({"op":"add","path":format!("{path}/-"),"value":item}));
            }
        } else {
            ops.push(
                json!({"op":if previous.is_some(){"replace"}else{"add"},"path":path,"value":value}),
            );
        }
    }
    for key in old.as_object().into_iter().flat_map(|o| o.keys()) {
        if new.get(key).is_none() {
            ops.push(json!({"op":"remove","path":format!("/{key}")}));
        }
    }
    Value::Array(ops)
}
