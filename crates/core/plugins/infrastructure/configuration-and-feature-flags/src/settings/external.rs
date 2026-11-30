use super::io::read_disk;
use super::{Disk, FileLayer, Record, SettingsEngine, blocking};
use core_contracts::settings::SettingsError;
use core_services::base::settings_events::{ChangeOrigin, ChangeTarget, SettingsChange};
use std::{
    future::Future,
    pin::Pin,
    sync::Arc,
    time::{Duration, Instant},
};

pub type ChangeFuture<'a> = Pin<Box<dyn Future<Output = Result<i32, String>> + Send + 'a>>;
pub trait ChangeHook: Send + Sync {
    fn review(&self, change: SettingsChange) -> ChangeFuture<'_>;
}

pub(super) struct Observation {
    candidate: Disk,
    first_seen: Instant,
    rejected: bool,
}

fn same_disk(a: &Disk, b: &Disk) -> bool {
    match (a, b) {
        (Disk::Present(_, a), Disk::Present(_, b)) => a == b,
        _ => a == b,
    }
}

impl SettingsEngine {
    pub fn set_change_hook(&self, hook: Option<Arc<dyn ChangeHook>>) {
        *self.inner.hook.lock().unwrap_or_else(|p| p.into_inner()) = hook;
    }
    pub(crate) fn remove_change_hook(&self, hook: &Arc<dyn ChangeHook>) {
        let mut current = self.inner.hook.lock().unwrap_or_else(|p| p.into_inner());
        if current.as_ref().is_some_and(|old| Arc::ptr_eq(old, hook)) {
            *current = None;
        }
    }
    /// Force a disk verification; content still passes the normal hook before publication.
    pub async fn refresh_external(&self) -> Result<(), SettingsError> {
        self.scan(true).await
    }

    pub(crate) async fn scan(&self, force: bool) -> Result<(), SettingsError> {
        let _scan = self.inner.scan_gate.lock().await;
        let mut first_error = None;
        let engine = self.clone();
        let batch = blocking(move || Ok(engine.watch_batch(force))).await?;
        for file in self.workspace_files() {
            let path = file.target.path();
            // Stable native events bypass the observation timer. Poll fallback and
            // missed-event recovery use the same content debounce as an explicit disk probe.
            let stable = match batch.files.get(path) {
                Some(stable) => *stable,
                None if batch.deferred.contains(path) => continue,
                None if self.state().observed.get(path).is_some_and(|o| !o.rejected) => false,
                None => continue,
            };
            if let Err(e) = self.inspect(file, stable).await {
                first_error.get_or_insert(e);
            }
        }
        if batch.poll_global
            && let Err(e) = self.poll_global().await
        {
            first_error.get_or_insert(e);
        }
        first_error.map_or(Ok(()), Err)
    }

    async fn inspect(&self, file: FileLayer, force: bool) -> Result<(), SettingsError> {
        let path = file.target.path().to_owned();
        if !self.state().records.contains_key(&path) {
            return Ok(());
        }
        let gate = self.gate(&path);
        let permit = gate.lock().await;
        let reader = file.clone();
        let disk = blocking(move || Ok(read_disk(&reader))).await?;
        {
            let mut state = self.state();
            if state
                .records
                .get(&path)
                .is_some_and(|r| same_disk(&r.disk, &disk))
            {
                state.observed.remove(&path);
                return Ok(());
            }
            let now = Instant::now();
            let observed = state
                .observed
                .entry(path.clone())
                .or_insert_with(|| Observation {
                    candidate: disk.clone(),
                    first_seen: now,
                    rejected: false,
                });
            if !same_disk(&disk, &observed.candidate) {
                *observed = Observation {
                    candidate: disk.clone(),
                    first_seen: now,
                    rejected: false,
                };
            }
            let delay = if matches!(disk, Disk::Missing) {
                Duration::from_millis(1800)
            } else {
                Duration::from_secs(1)
            };
            if observed.rejected || (!force && observed.first_seen.elapsed() < delay) {
                return Ok(());
            }
        }
        drop(permit);
        let hook = self
            .inner
            .hook
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let change = SettingsChange {
            target: ChangeTarget::SettingsLayer(file.source),
            path: path.clone(),
            project_root: file.project_root.clone(),
            origin: ChangeOrigin::ExternalChange,
        };
        let (blocked, diagnostic) = match hook {
            None => (false, None),
            Some(h) => match tokio::time::timeout(Duration::from_secs(5), h.review(change)).await {
                Ok(Ok(2)) => (true, None),
                Ok(Ok(0)) => (false, None),
                Ok(Ok(status)) => (
                    false,
                    Some(format!("ConfigChange hook exited with status {status}")),
                ),
                Ok(Err(_)) => (false, Some("ConfigChange hook failed".into())),
                Err(_) => (false, Some("ConfigChange hook timed out".into())),
            },
        };
        let _permit = gate.lock().await;
        let reader = file.clone();
        let current = blocking(move || Ok(read_disk(&reader))).await?;
        let same_candidate = self
            .state()
            .observed
            .get(&path)
            .is_some_and(|o| same_disk(&o.candidate, &disk));
        if !same_disk(&current, &disk) || !same_candidate {
            return Ok(());
        }
        if blocked {
            if let Some(o) = self.state().observed.get_mut(&path) {
                o.rejected = true;
            }
            return Ok(());
        }
        // A newly accepted file may contain historical keys; process them at the next load.
        self.state().prepared.retain(|(p, _), _| p != &path);
        self.publish(
            &file,
            Record { disk, diagnostic },
            Some(ChangeOrigin::ExternalChange),
        );
        Ok(())
    }
}
