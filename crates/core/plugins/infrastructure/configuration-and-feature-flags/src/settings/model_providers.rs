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
            SettingsValue::Object(fields) => SettingsValue::Object(select(
                fields,
                &["providers", "modelCapabilities", "activeProvider"],
            )),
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
pub struct ProjectModelSettings {
    local: FileTarget,
    root: std::path::PathBuf,
}

impl ProjectModelSettings {
    pub fn resolve(root: &Path) -> Result<Self, SettingsError> {
        FileTarget::resolve(root, Path::new(".cac/settings.local.json")).map(|file| Self {
            local: file,
            root: root.to_owned(),
        })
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
    pub(crate) fn model_flags(&self) -> Document {
        self.inner
            .startup
            .flag_document
            .as_ref()
            .map(model_view)
            .unwrap_or_default()
    }

    // Only selectors are allowed from shared settings. Provider definitions and
    // credentials stay confined to the trusted user, local and flag layers.
    pub(crate) fn model_selectors(
        &self,
        project: Option<&ProjectModelSettings>,
    ) -> Result<Document, SettingsError> {
        use super::{Input, Workspace};
        use configuration_and_feature_flags_contracts::settings::WorkspaceBinding;
        let target = if let Some(project) = project {
            if !self.inner.startup.allows(ConfigSource::Project) {
                return Ok(Document::new());
            }
            let workspace = Workspace::resolve(
                self,
                WorkspaceBinding {
                    root: project.root.clone(),
                    directory: project.root.clone(),
                    enabled_sources: Some(vec![ConfigSource::Project]),
                    flag_document: None,
                },
            )?;
            match workspace.input(ConfigSource::Project) {
                Input::Files { settings, .. } => Some(settings.target.clone()),
                _ => None,
            }
        } else if self.inner.startup.allows(ConfigSource::Additional) {
            self.inner
                .paths
                .additional_dir
                .as_ref()
                .map(|dir| FileTarget::resolve(dir, Path::new("settings.json")))
                .transpose()?
        } else {
            None
        };
        let Some(target) = target else {
            return Ok(Document::new());
        };
        let selectors = |document: &Document| select(document, &["model", "provider"]);
        if let Some(record) = self.state().records.get(target.path()) {
            return Ok(match &record.disk {
                Disk::Present(document, _) => selectors(document),
                Disk::Missing | Disk::Invalid(_) => Document::new(),
            });
        }
        // Match an invalid layer already known to the engine. A malformed
        // optional shared file must not disable otherwise valid model routes.
        match target.read() {
            Ok(Some(document)) => Ok(selectors(&document)),
            Ok(None) | Err(SettingsError::SourceSyntax(_)) => Ok(Document::new()),
            Err(error) => Err(error),
        }
    }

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
        let target = &project.local;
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
