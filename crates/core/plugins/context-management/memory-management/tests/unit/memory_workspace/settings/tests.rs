//! Unit tests for workspace memory settings source merging and source gates.
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use configuration_and_feature_flags_contracts::services::{
    BoundWorkspace, SettingsBackend, SettingsFuture, SettingsProvider,
};
use configuration_and_feature_flags_contracts::settings::{
    ConfigLayer, ConfigRead, ConfigSource, Document, EffectiveHash, LayerStatus, Registration,
    SettingsError, SettingsValue, WorkspaceBinding, WorkspaceConfigView, WorkspaceHandle,
    WriteFields, WriteResult,
};

use super::{from_workspace, read_include_external, read_workspace};

struct FakeBackend {
    view: WorkspaceConfigView,
    binding: Mutex<Option<WorkspaceBinding>>,
}

impl SettingsBackend for FakeBackend {
    fn register_fields(&self, _: Registration) -> Result<(), SettingsError> {
        Ok(())
    }

    fn bind_workspace(&self, binding: WorkspaceBinding) -> SettingsFuture<'_, BoundWorkspace> {
        self.binding.lock().unwrap().replace(binding);
        Box::pin(async {
            Ok(BoundWorkspace::new(
                WorkspaceHandle::new("memory-settings-test"),
                |_| {},
            ))
        })
    }

    fn read_config<'a>(
        &'a self,
        _: &'a WorkspaceHandle,
        source: Option<ConfigSource>,
    ) -> SettingsFuture<'a, ConfigRead> {
        let view = self.view.clone();
        Box::pin(async move {
            match source {
                None => Ok(ConfigRead::Workspace(view)),
                Some(source) => {
                    let layer = view
                        .layers
                        .iter()
                        .find(|layer| layer.source == source)
                        .cloned()
                        .unwrap_or(ConfigLayer {
                            source,
                            status: LayerStatus::Missing,
                            values: None,
                            hash: None,
                        });
                    Ok(ConfigRead::Layer(
                        configuration_and_feature_flags_contracts::settings::LayerConfigView {
                            layer,
                            effective_hash: view.effective_hash,
                            diagnostics: Vec::new(),
                        },
                    ))
                }
            }
        })
    }

    fn write_fields<'a>(
        &'a self,
        _: &'a WorkspaceHandle,
        _: WriteFields,
    ) -> SettingsFuture<'a, WriteResult> {
        Box::pin(async { Err(SettingsError::Unavailable("read-only test backend".into())) })
    }

    fn write_fields_as<'a>(
        &'a self,
        _: &'a str,
        _: &'a WorkspaceHandle,
        _: WriteFields,
    ) -> SettingsFuture<'a, WriteResult> {
        Box::pin(async { Err(SettingsError::Unavailable("read-only test backend".into())) })
    }
}

fn layer(source: ConfigSource, status: LayerStatus) -> ConfigLayer {
    ConfigLayer {
        source,
        status,
        values: None,
        hash: None,
    }
}

fn effective_document() -> Document {
    let mut permissions = BTreeMap::new();
    permissions.insert(
        "additionalDirectories".into(),
        SettingsValue::Array(vec![SettingsValue::String("/tmp/add-dir".into())]),
    );
    let mut document = BTreeMap::new();
    document.insert("autoMemoryEnabled".into(), SettingsValue::Bool(false));
    document.insert(
        "autoMemoryDirectory".into(),
        SettingsValue::String("~/memory".into()),
    );
    document.insert("permissions".into(), SettingsValue::Object(permissions));
    document
}

fn view() -> WorkspaceConfigView {
    WorkspaceConfigView {
        effective: effective_document(),
        effective_hash: EffectiveHash::from_bytes([0; 32]),
        layers: vec![
            layer(ConfigSource::User, LayerStatus::Included),
            layer(ConfigSource::Additional, LayerStatus::Disabled),
            layer(ConfigSource::Project, LayerStatus::Included),
            layer(ConfigSource::Local, LayerStatus::Disabled),
        ],
        diagnostics: Vec::new(),
    }
}

#[test]
fn from_workspace_merges_effective_values_and_maps_four_source_gates() {
    let (settings, directories) = from_workspace(&view());
    assert!(!settings.auto_memory_enabled);
    assert_eq!(settings.auto_memory_directory.as_deref(), Some("~/memory"));
    assert!(settings.user_settings_enabled);
    assert!(!settings.additional_settings_enabled);
    assert!(settings.project_settings_enabled);
    assert!(!settings.local_settings_enabled);
    assert_eq!(directories, vec![PathBuf::from("/tmp/add-dir")]);
}

#[test]
fn from_workspace_treats_missing_layers_as_enabled_defaults() {
    let mut value = view();
    value.layers.clear();
    let (settings, _) = from_workspace(&value);
    assert!(settings.user_settings_enabled);
    assert!(settings.additional_settings_enabled);
    assert!(settings.project_settings_enabled);
    assert!(settings.local_settings_enabled);
}

#[tokio::test]
async fn read_workspace_uses_provider_bind_and_merged_read_config() {
    let backend = Arc::new(FakeBackend {
        view: view(),
        binding: Mutex::new(None),
    });
    let provider = SettingsProvider::new(backend.clone());
    let root = Path::new("/workspace");
    let directory = Path::new("/workspace/project");
    let (settings, directories) = read_workspace(&provider, root, directory).await;
    assert!(!settings.auto_memory_enabled);
    assert!(!settings.additional_settings_enabled);
    assert_eq!(directories, vec![PathBuf::from("/tmp/add-dir")]);
    let binding = backend.binding.lock().unwrap().clone().unwrap();
    assert_eq!(binding.root, root);
    assert_eq!(binding.directory, directory);
    assert!(binding.enabled_sources.is_none());
}

struct FailingBackend;

impl SettingsBackend for FailingBackend {
    fn register_fields(&self, _: Registration) -> Result<(), SettingsError> {
        Ok(())
    }

    fn bind_workspace(&self, _: WorkspaceBinding) -> SettingsFuture<'_, BoundWorkspace> {
        Box::pin(async { Err(SettingsError::Unavailable("read failed".into())) })
    }

    fn read_config<'a>(
        &'a self,
        _: &'a WorkspaceHandle,
        _: Option<ConfigSource>,
    ) -> SettingsFuture<'a, ConfigRead> {
        Box::pin(async { Err(SettingsError::Unavailable("read failed".into())) })
    }

    fn write_fields<'a>(
        &'a self,
        _: &'a WorkspaceHandle,
        _: WriteFields,
    ) -> SettingsFuture<'a, WriteResult> {
        Box::pin(async { Err(SettingsError::Unavailable("read-only test backend".into())) })
    }

    fn write_fields_as<'a>(
        &'a self,
        _: &'a str,
        _: &'a WorkspaceHandle,
        _: WriteFields,
    ) -> SettingsFuture<'a, WriteResult> {
        Box::pin(async { Err(SettingsError::Unavailable("read-only test backend".into())) })
    }
}

#[tokio::test]
async fn include_external_approval_read_failure_is_fail_closed() {
    let backend = Arc::new(FailingBackend);
    let provider = SettingsProvider::new(backend);
    let directory = tempfile::tempdir().unwrap();
    assert_eq!(
        read_include_external(&provider, directory.path()).await,
        None
    );
}
