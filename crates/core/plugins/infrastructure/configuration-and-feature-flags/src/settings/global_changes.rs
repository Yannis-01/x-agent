//! Capture accepted user records at commit boundaries, never a request body or file path.
//! Both versions use the same catalog so registering a plugin is not itself a change.
use super::{Disk, FieldCatalog, Record, SettingsEngine, State, snapshot};
use configuration_and_feature_flags_contracts::settings::{ConfigSource, Document, SettingsError};
use core_contracts::ModelRef;
use std::sync::Arc;
use tokio::sync::broadcast;

// Pending changes retain both files. Bound the backlog even if journal I/O stalls.
const CHANGE_CAPACITY: usize = 16;

#[derive(Clone)]
struct Pair {
    user: Arc<Record>,
    preferences: Arc<Record>,
}

pub(super) struct Subscription {
    last: Option<Pair>,
    tx: broadcast::Sender<GlobalChange>,
}

#[derive(Clone)]
pub(crate) struct GlobalChange {
    catalog: Arc<FieldCatalog>,
    current: Pair,
    cause: Cause,
}

#[derive(Clone)]
enum Cause {
    Settings(Option<Pair>),
    Model(Option<ModelRef>),
}

pub(crate) enum Projection {
    Settings {
        before: Document,
        after: Document,
    },
    Model {
        settings: Document,
        preference: Option<ModelRef>,
    },
}

impl State {
    fn accepted_user(&self) -> Option<Pair> {
        let path = self.global_user.as_ref()?.target.path();
        let user = self.records.get(path)?;
        let preferences = self.global_record.as_ref()?;
        if matches!(user.disk, Disk::Invalid(_)) || matches!(preferences.disk, Disk::Invalid(_)) {
            return None;
        }
        Some(Pair {
            user: user.clone(),
            preferences: preferences.clone(),
        })
    }

    pub(super) fn global_committed(&mut self) {
        if self.changes.is_none() {
            return;
        }
        let Some(current) = self.accepted_user() else {
            return;
        };
        let Some(sub) = &mut self.changes else { return };
        if sub.last.as_ref().is_some_and(|last| {
            Arc::ptr_eq(&last.user, &current.user)
                && Arc::ptr_eq(&last.preferences, &current.preferences)
        }) {
            return;
        }
        let previous = sub.last.replace(current.clone());
        let _ = sub.tx.send(GlobalChange {
            catalog: self.catalog.clone(),
            current,
            cause: Cause::Settings(previous),
        });
    }
}

impl SettingsEngine {
    pub(crate) fn global_changes(&self) -> broadcast::Receiver<GlobalChange> {
        let (tx, rx) = broadcast::channel(CHANGE_CAPACITY);
        let mut state = self.state();
        state.changes = Some(Subscription {
            last: state.accepted_user(),
            tx,
        });
        rx
    }

    pub(crate) fn notify_model_change(&self, preference: Option<ModelRef>) {
        let state = self.state();
        let Some(sub) = &state.changes else { return };
        // A settings writer may be between the two saves. Use the last complete pair.
        if let Some(current) = sub.last.clone() {
            let _ = sub.tx.send(GlobalChange {
                catalog: state.catalog.clone(),
                current,
                cause: Cause::Model(preference),
            });
        }
    }

    pub(crate) fn project_change(&self, change: GlobalChange) -> Result<Projection, SettingsError> {
        let catalog = &change.catalog;
        let startup = &self.inner.startup;
        let project = |pair: &Pair| -> Result<Document, SettingsError> {
            let layer = if startup.allows(ConfigSource::User) {
                // No write hash is needed for a read-only desktop projection.
                snapshot::build_user_layer(
                    catalog,
                    false,
                    &pair.user,
                    false,
                    &pair.preferences,
                    None,
                )?
                .0
                .values
                .unwrap_or_default()
            } else {
                Document::new()
            };
            Ok(startup.desktop_view(catalog, layer))
        };
        let after = project(&change.current)?;
        match change.cause {
            Cause::Settings(previous) => Ok(Projection::Settings {
                before: previous
                    .as_ref()
                    .map(project)
                    .transpose()?
                    .unwrap_or_default(),
                after,
            }),
            Cause::Model(preference) => Ok(Projection::Model {
                settings: after,
                preference,
            }),
        }
    }
}
