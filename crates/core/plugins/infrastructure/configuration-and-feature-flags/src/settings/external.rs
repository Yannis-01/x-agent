use super::io::read_disk;
use super::{Disk, FileLayer, Record, SettingsEngine, blocking};
use configuration_and_feature_flags_contracts::services::settings_events::{
    ChangeOrigin, ChangeTarget, SettingsChange,
};
use configuration_and_feature_flags_contracts::settings::{SettingsError, StorageFamily};
use std::{
    future::Future,
    pin::Pin,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::task::JoinSet;

pub type ChangeFuture<'a> = Pin<Box<dyn Future<Output = Result<i32, String>> + Send + 'a>>;
pub trait ChangeHook: Send + Sync {
    fn review(&self, change: SettingsChange) -> ChangeFuture<'_>;
}

pub(super) struct Observation {
    candidate: Disk,
    first_seen: Instant,
    rejected: bool,
}

pub(super) fn same_disk(a: &Disk, b: &Disk) -> bool {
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
        let (global, layers) = tokio::join!(self.poll_global(), async {
            let mut reviews = JoinSet::new();
            self.schedule_reviews(true, &mut reviews).await?;
            let mut result = Ok(());
            while let Some(next) = reviews.join_next().await {
                let next = next
                    .map_err(|e| SettingsError::Unavailable(e.to_string()))
                    .and_then(|r| r);
                if result.is_ok() {
                    result = next;
                }
            }
            result
        });
        layers.and(global)
    }

    pub(crate) async fn schedule_reviews(
        &self,
        force: bool,
        reviews: &mut JoinSet<Result<(), SettingsError>>,
    ) -> Result<(), SettingsError> {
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
            let gate = self.review_gate(path);
            let engine = self.clone();
            if force {
                reviews.spawn(async move {
                    let _review = gate.lock_owned().await;
                    engine.inspect(file, stable).await
                });
            } else if let Ok(permit) = gate.try_lock_owned() {
                reviews.spawn(async move {
                    let _review = permit;
                    engine.inspect(file, stable).await
                });
            } else {
                // A native notification may already have been drained. Retain it
                // for the next tick while this path alone is waiting for its hook.
                self.retry_review(path, stable);
            }
        }
        Ok(())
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
            if !state.records.contains_key(&path) {
                return Ok(());
            }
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
        let hook = if file.family == StorageFamily::CacJson {
            None
        } else {
            self.inner
                .hook
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone()
        };
        let change = SettingsChange {
            target: match file.family {
                StorageFamily::Settings => ChangeTarget::SettingsLayer(file.source),
                StorageFamily::CacJson => ChangeTarget::GlobalStore,
            },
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
        let mut state = self.state();
        if !same_disk(&current, &disk) || !state.references(&path) {
            return Ok(());
        }
        let Some(observation) = state.observed.get_mut(&path) else {
            return Ok(());
        };
        if !same_disk(&observation.candidate, &disk) {
            return Ok(());
        }
        if blocked {
            observation.rejected = true;
            return Ok(());
        }
        state.publish_layer(
            &file,
            Record { disk, diagnostic },
            Some(ChangeOrigin::ExternalChange),
        );
        Ok(())
    }
}

#[cfg(test)]
#[path = "../../tests/unit/settings/external.rs"]
mod tests;
