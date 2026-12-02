//! Directory notifications identify candidates. Only stable candidates are read. A lost
//! event, unsupported filesystem or replaced directory is reconciled from disk.
use super::{Inner, SettingsEngine};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, sync_channel},
    },
    time::{Duration, Instant},
};

const STABLE: Duration = Duration::from_secs(1);
const DELETE_GRACE: Duration = Duration::from_millis(1800);
const RECONCILE: Duration = Duration::from_secs(30);

struct Native {
    backend: RecommendedWatcher,
    events: Receiver<(Instant, Event)>,
    overflow: Arc<AtomicBool>,
    directories: BTreeSet<PathBuf>,
}

impl Native {
    fn start() -> notify::Result<Self> {
        let (tx, rx) = sync_channel(1024);
        let overflow = Arc::new(AtomicBool::new(false));
        let lost = Arc::clone(&overflow);
        let backend = notify::recommended_watcher(move |result: notify::Result<Event>| {
            let event = match result {
                Ok(e) if e.need_rescan() => {
                    lost.store(true, Ordering::Release);
                    return;
                }
                Ok(e) if matches!(e.kind, EventKind::Access(_)) => return,
                Ok(e) => e,
                Err(_) => {
                    lost.store(true, Ordering::Release);
                    return;
                }
            };
            if tx.try_send((Instant::now(), event)).is_err() {
                lost.store(true, Ordering::Release);
            }
        })?;
        Ok(Self {
            backend,
            events: rx,
            overflow,
            directories: BTreeSet::new(),
        })
    }

    fn reconcile(&mut self, wanted: &BTreeSet<PathBuf>) {
        self.directories.retain(|dir| {
            if wanted.contains(dir) {
                return true;
            }
            let _ = self.backend.unwatch(dir);
            false
        });
        for dir in wanted {
            if !self.directories.contains(dir)
                && self.backend.watch(dir, RecursiveMode::NonRecursive).is_ok()
            {
                self.directories.insert(dir.clone());
            }
        }
    }
}

#[derive(Default)]
pub(super) struct DirectoryWatch {
    leases: usize,
    files: BTreeSet<PathBuf>,
    native: Option<Native>,
    pending: BTreeMap<PathBuf, Instant>,
    retry: BTreeMap<PathBuf, bool>,
    last_poll: Option<Instant>,
    last_reconcile: Option<Instant>,
}

pub(super) struct Batch {
    /// true when a native event's stability window has already elapsed.
    pub files: BTreeMap<PathBuf, bool>,
    pub deferred: BTreeSet<PathBuf>,
}

fn due(last: Option<Instant>, period: Duration, now: Instant) -> bool {
    last.is_none_or(|t| now.saturating_duration_since(t) >= period)
}

impl DirectoryWatch {
    fn configure(&mut self, files: BTreeSet<PathBuf>) {
        self.pending.retain(|p, _| files.contains(p));
        self.retry.retain(|p, _| files.contains(p));
        self.files = files;
        self.subscribe();
    }

    fn subscribe(&mut self) {
        if self.leases == 0 || self.files.is_empty() {
            self.native = None;
            return;
        }
        if self.native.is_none() {
            self.native = Native::start().ok();
        }
        let Some(native) = &mut self.native else {
            return;
        };
        // The parent watch catches replacement of the directory itself. When a .cac
        // directory is absent, watch its nearest existing ancestor until it is created.
        let mut wanted = BTreeSet::new();
        for path in &self.files {
            if let Some(dir) = path
                .parent()
                .and_then(|p| p.ancestors().find(|a| a.is_dir()))
            {
                wanted.insert(dir.to_owned());
                if path.parent() == Some(dir)
                    && let Some(parent) = dir.parent()
                {
                    wanted.insert(parent.to_owned());
                }
            }
        }
        native.reconcile(&wanted);
    }

    fn event(&mut self, observed: Instant, path: &Path) {
        for file in self
            .files
            .range(path.to_owned()..)
            .take_while(|file| file.starts_with(path))
        {
            let delay = if file.exists() { STABLE } else { DELETE_GRACE };
            // The callback queues events in arrival order. Recreation starts a new
            // normal stability window even if a prior deletion grace period was longer.
            self.pending.insert(file.clone(), observed + delay);
        }
    }

    fn batch(&mut self, force: bool, now: Instant) -> Batch {
        let poll = force || due(self.last_poll, STABLE, now);
        if poll {
            self.last_poll = Some(now);
        }
        let mut rescan = force || due(self.last_reconcile, RECONCILE, now);
        // Never block the native callback on a watcher or engine mutex.
        let mut events = Vec::new();
        if let Some(native) = &self.native {
            events.extend(native.events.try_iter().take(1024));
            if native.overflow.swap(false, Ordering::AcqRel) {
                rescan = true;
                // A watch error can invalidate backend registrations without changing pathname.
                self.native = None;
            }
        }
        // A directory can be removed and recreated between ticks. Reinstall its
        // subscriptions even when the physical path text still looks identical.
        let mut rebuild = false;
        for (observed, event) in events {
            for path in event.paths {
                if let Some(native) = &mut self.native
                    && native.directories.remove(&path)
                {
                    let _ = native.backend.unwatch(&path);
                    rebuild = true;
                }
                self.event(observed, &path);
            }
        }
        if poll || rebuild {
            self.subscribe();
        }
        if rescan {
            self.last_reconcile = Some(now);
        }
        let mut files = BTreeMap::new();
        for file in &self.files {
            let covered = self
                .native
                .as_ref()
                .is_some_and(|n| file.parent().is_some_and(|p| n.directories.contains(p)));
            if force || self.pending.get(file).is_some_and(|d| *d <= now) {
                files.insert(file.clone(), true);
            } else if !self.pending.contains_key(file) {
                if let Some(stable) = self.retry.remove(file) {
                    files.insert(file.clone(), stable);
                } else if rescan || (poll && !covered) {
                    files.insert(file.clone(), false);
                }
            }
        }
        self.pending
            .retain(|p, _| !files.get(p).copied().unwrap_or(false));
        Batch {
            files,
            deferred: self.pending.keys().cloned().collect(),
        }
    }
}

/// A plugin generation holds this token for the lifetime of its background watcher.
pub(crate) struct WatchLease(Weak<Inner>);

impl Drop for WatchLease {
    fn drop(&mut self) {
        if let Some(inner) = self.0.upgrade() {
            let mut watch = inner.watch.lock().unwrap_or_else(|p| p.into_inner());
            watch.leases -= 1;
            if watch.leases == 0 {
                watch.native = None;
                watch.pending.clear();
                watch.retry.clear();
                watch.last_poll = None;
                watch.last_reconcile = None;
            }
        }
    }
}

impl SettingsEngine {
    pub(crate) fn watch_lease(&self) -> WatchLease {
        let mut watch = self.inner.watch.lock().unwrap_or_else(|p| p.into_inner());
        watch.leases += 1;
        watch.subscribe();
        WatchLease(Arc::downgrade(&self.inner))
    }

    pub(super) fn sync_watches(&self) {
        // Never hold the snapshot mutex while starting or removing an OS watch.
        // Serializing the workspace lookup with updates prevents stale handle sets from racing.
        let mut watch = self.inner.watch.lock().unwrap_or_else(|p| p.into_inner());
        let files = self
            .state()
            .files()
            .map(|file| file.target.path().to_owned())
            .collect();
        if watch.files != files {
            watch.configure(files);
        }
    }

    pub(super) fn watch_batch(&self, force: bool) -> Batch {
        let mut watch = self.inner.watch.lock().unwrap_or_else(|p| p.into_inner());
        let now = Instant::now();
        if force || due(watch.last_reconcile, RECONCILE, now) {
            self.state().reclaim_closed_layers();
        }
        watch.batch(force, now)
    }
    pub(super) fn retry_review(&self, path: &Path, stable: bool) {
        let mut watch = self.inner.watch.lock().unwrap_or_else(|p| p.into_inner());
        if watch.files.contains(path) {
            watch
                .retry
                .entry(path.to_owned())
                .and_modify(|s| *s |= stable)
                .or_insert(stable);
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/settings/watch.rs"]
mod tests;
