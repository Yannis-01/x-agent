//! A remote document belongs to one Settings plugin generation. It never enters
//! the field catalog, file layers, or the desktop settings projection.
use configuration_and_feature_flags_contracts::{
    RemoteSettingsBackend, RemoteSettingsChange, RemoteSettingsChanged, RemoteSettingsDocument,
    RemoteSettingsProvider, RemoteSettingsSnapshot, RemoteSettingsWriter, SettingsError,
};
use cordis_plugin_sdk::{EventRouting, GenerationCancellation, PluginRunContext};
use std::sync::{Arc, RwLock};
use tokio::sync::mpsc;

// Bound the backlog if a plugin is slow. Never publish a revision without a
// place for its notification, or wait for a listener while holding the lock.
const NOTICE_CAPACITY: usize = 64;

pub(super) fn mount(ctx: &PluginRunContext) -> std::io::Result<()> {
    // Keep one extra slot for clear(): a slow listener must not prevent a
    // publisher from removing the previous account's data. Consecutive clears
    // are idempotent and therefore need no additional slots.
    let (notices, mut pending) = mpsc::channel(NOTICE_CAPACITY + 1);
    let store = Arc::new(RemoteStore {
        current: RwLock::default(),
        active: ctx.cancellation(),
        notices,
    });
    let events = ctx.clone();
    ctx.spawn_task(async move {
        while let Some(change) = pending.recv().await {
            if events
                .notify_serial::<RemoteSettingsChanged>(EventRouting::GlobalOnly, change)
                .await
                .is_err()
            {
                agent_telemetry::event!(Warn, "A remote settings change listener failed");
                tracing::warn!("A remote settings change listener failed");
            }
        }
    })
    .map_err(std::io::Error::other)?;
    ctx.provide(Arc::new(RemoteSettingsProvider::new(store.clone())))
        .map_err(std::io::Error::other)?;
    ctx.provide(Arc::new(RemoteSettingsWriter::new(store)))
        .map_err(std::io::Error::other)?;
    Ok(())
}

struct RemoteStore {
    current: RwLock<Arc<RemoteSettingsSnapshot>>,
    active: GenerationCancellation,
    notices: mpsc::Sender<RemoteSettingsChange>,
}

impl RemoteStore {
    fn check_active(&self) -> Result<(), SettingsError> {
        if self.active.is_cancelled() {
            return Err(SettingsError::Unavailable(
                "settings plugin has retired".into(),
            ));
        }
        Ok(())
    }
}

impl RemoteSettingsBackend for RemoteStore {
    fn snapshot(&self) -> Result<Arc<RemoteSettingsSnapshot>, SettingsError> {
        let current = self.current.read().unwrap_or_else(|e| e.into_inner());
        self.check_active()?;
        Ok(Arc::clone(&current))
    }

    fn replace(&self, data: RemoteSettingsDocument) -> Result<u64, SettingsError> {
        // Serialize the snapshot swap and enqueue together so concurrent writers
        // cannot reorder notifications. Readers retain their immutable snapshot.
        let mut current = self.current.write().unwrap_or_else(|e| e.into_inner());
        self.check_active()?;
        if current.data == data {
            return Ok(current.revision);
        }
        let revision = current.revision.checked_add(1).ok_or_else(|| {
            SettingsError::Unavailable("remote settings revision exhausted".into())
        })?;
        // Only the writer holding this lock can reduce the available capacity.
        if !data.is_empty() && self.notices.capacity() <= 1 {
            return Err(SettingsError::SourceBusy(
                "remote settings notifications are pending".into(),
            ));
        }
        let permit = self.notices.try_reserve().map_err(|_| {
            SettingsError::Unavailable("remote settings notifications stopped".into())
        })?;
        let mut changed_keys: Vec<_> = data
            .iter()
            .filter(|(key, value)| current.data.get(*key) != Some(*value))
            .map(|(key, _)| key.clone())
            .collect();
        let mut removed_keys: Vec<_> = current
            .data
            .keys()
            .filter(|k| !data.contains_key(*k))
            .cloned()
            .collect();
        changed_keys.sort_unstable();
        removed_keys.sort_unstable();
        self.check_active()?;
        *current = Arc::new(RemoteSettingsSnapshot { revision, data });
        permit.send(RemoteSettingsChange {
            revision,
            changed_keys,
            removed_keys,
        });
        Ok(revision)
    }
}
