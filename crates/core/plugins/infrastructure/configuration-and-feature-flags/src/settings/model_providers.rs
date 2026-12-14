use super::{
    Disk, FileLayer, Record, SettingsEngine, blocking,
    io::LOCK_TIMEOUT,
    storage::{FileTarget, LockedFile},
};
use agent_runtime_activity::DetachedWritePermit;
use configuration_and_feature_flags_contracts::{
    services::settings_events::ChangeOrigin,
    settings::{ConfigSource, Document, SettingsError, SettingsValue, WritableSource},
};
use std::{path::Path, sync::Arc};
use tokio::sync::OwnedMutexGuard;

fn select(document: &Document, fields: &[&str]) -> Document {
    fields
        .iter()
        .filter_map(|&key| {
            document
                .get(key)
                .map(|value| (key.to_owned(), value.clone()))
        })
        .collect()
}

// Keep legacy and default model inputs readable without exposing unrelated user settings.
fn model_view(document: &Document) -> Document {
    let mut view = select(document, &["model", "provider", "providers"]);
    if let Some(enterprise) = document.get("enterprise") {
        let value = match enterprise {
            SettingsValue::Object(fields) => {
                SettingsValue::Object(select(fields, &["providers", "modelCapabilities"]))
            }
            invalid => invalid.clone(),
        };
        view.insert("enterprise".into(), value);
    }
    view
}

fn unavailable() -> SettingsError {
    SettingsError::Unavailable("accepted user settings are unavailable".into())
}

/// Pin the authorized file identity across the two project reads of one mutation.
pub struct ProjectModelSettings(FileTarget);

impl ProjectModelSettings {
    pub fn resolve(root: &Path) -> Result<Self, SettingsError> {
        FileTarget::resolve(root, Path::new(".cac/settings.local.json")).map(Self)
    }
}

fn snapshot(disk: &Disk) -> Result<Option<Document>, SettingsError> {
    match disk {
        Disk::Present(document, _) => Ok(Some(model_view(document))),
        Disk::Missing => Ok(None),
        Disk::Invalid(_) => Err(unavailable()),
    }
}

impl SettingsEngine {
    pub(crate) fn user_model_settings(&self) -> Result<Option<Document>, SettingsError> {
        if !self.inner.startup.allows(ConfigSource::User) {
            return Ok(None);
        }
        let state = self.state();
        let user = state.global_user.as_ref().ok_or_else(unavailable)?;
        let record = state
            .records
            .get(user.target.path())
            .ok_or_else(unavailable)?;
        snapshot(&record.disk)
    }

    pub(crate) fn project_model_settings(
        &self,
        project: &ProjectModelSettings,
    ) -> Result<Option<Document>, SettingsError> {
        // ProjectModelSettings resolves the project's .cac/settings.local.json.
        if !self.inner.startup.allows(ConfigSource::Local) {
            return Ok(None);
        }
        // Discovery may precede workspace loading. Once a baseline exists,
        // keep using it while a new project edit is pending or was rejected.
        let target = &project.0;
        if let Some(record) = self.state().records.get(target.path()) {
            return snapshot(&record.disk);
        }
        Ok(target.read()?.as_ref().map(model_view))
    }

    pub(crate) async fn lock_model_providers(
        &self,
        permit: DetachedWritePermit,
    ) -> Result<ModelProviderWrite, SettingsError> {
        if !self.inner.startup.allows(ConfigSource::User) {
            return Err(SettingsError::SourceDisabled {
                source: ConfigSource::User,
            });
        }
        let layer = self.state().global_user.clone().ok_or_else(unavailable)?;
        let gate = self.gate(layer.target.path()).lock_owned().await;
        let engine = self.clone();
        blocking(move || {
            let file = layer.target.lock(WritableSource::User, LOCK_TIMEOUT)?;
            engine
                .state()
                .check_settings_baseline(&layer, *file.hash())?;
            Ok(ModelProviderWrite {
                document: file.document().map(model_view),
                engine,
                layer,
                file,
                _gate: gate,
                _permit: permit,
            })
        })
        .await
    }
}

/// Keeps the physical file, the accepted layer and the plugin generation pinned
/// until the caller has published (or reconciled) its model routes.
pub struct ModelProviderWrite {
    engine: SettingsEngine,
    layer: FileLayer,
    file: LockedFile,
    document: Option<Document>,
    _gate: OwnedMutexGuard<()>,
    _permit: DetachedWritePermit,
}

impl ModelProviderWrite {
    /// After a successful commit this is the confirmed version, even if an
    /// external editor replaces the file during route publication.
    pub fn document(&self) -> Option<&Document> {
        self.document.as_ref()
    }

    /// Only enterprise.providers is writable. Preserve all other physical fields.
    pub fn commit(&mut self, draft: Document) -> Result<(), SettingsError> {
        let invalid = || SettingsError::InvalidTarget("expected a provider-only update".into());
        let providers = draft
            .get("enterprise")
            .and_then(SettingsValue::as_object)
            .and_then(|enterprise| enterprise.get("providers"))
            .filter(|value| value.as_object().is_some())
            .ok_or_else(invalid)?;
        let mut full = self.file.document().cloned().unwrap_or_default();
        full.entry("enterprise".to_owned())
            .or_insert_with(|| SettingsValue::Object(Document::new()))
            .as_object_mut()
            .ok_or_else(invalid)?
            .insert("providers".into(), providers.clone());
        if model_view(&full) != draft {
            return Err(invalid());
        }
        let saved = self.file.commit(full)?;
        if saved.changed {
            let confirmed = self.file.document().expect("a saved document is present");
            let disk = Disk::Present(Arc::new(confirmed.clone()), saved.hash);
            self.engine.publish(
                &self.layer,
                Record::layer_baseline(disk),
                Some(ChangeOrigin::InternalWrite),
            );
            self.engine.state().global_committed();
        }
        self.document = Some(draft);
        Ok(())
    }
}
