//! Configuration contract adapter for workspace memory settings.

use std::path::{Path, PathBuf};

use configuration_and_feature_flags_contracts::services::{ConfigSchemaRegistry, SettingsProvider};
use configuration_and_feature_flags_contracts::settings::{
    ConfigLayer, ConfigRead, ConfigSource, Document, FieldSpec, LayerStatus, Registration,
    SettingsValue, WorkspaceBinding, WorkspaceConfigView,
};
use tracing::warn;

use crate::memory_workspace::MemorySettings;

const REGISTRANT: &str = "memory_workspace";

/// Field registration for `autoMemoryEnabled` and `autoMemoryDirectory`.
pub fn field_registration() -> Registration {
    Registration::new(
        REGISTRANT,
        [
            FieldSpec::boolean("autoMemoryEnabled"),
            FieldSpec::string("autoMemoryDirectory"),
        ],
    )
}

/// Register fields when the configuration module is present.
pub fn register_fields(registry: &ConfigSchemaRegistry) {
    if let Err(error) = registry.register_fields(field_registration()) {
        agent_telemetry::event!(Warn, "memory_workspace_settings_registration_failed");
        warn!(error = %error, "memory_workspace_settings_registration_failed");
    }
}

fn parse_document(document: &Document, settings: &mut MemorySettings) -> Vec<PathBuf> {
    if let Some(value) = document
        .get("autoMemoryEnabled")
        .and_then(SettingsValue::as_bool)
    {
        settings.auto_memory_enabled = value;
    }
    if let Some(value) = document
        .get("autoMemoryDirectory")
        .and_then(SettingsValue::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        settings.auto_memory_directory = Some(value.to_owned());
    }
    let mut directories = Vec::new();
    if let Some(permissions) = document
        .get("permissions")
        .and_then(SettingsValue::as_object)
        && let Some(array) = permissions
            .get("additionalDirectories")
            .and_then(SettingsValue::as_array)
    {
        for item in array {
            if let Some(path) = item
                .as_str()
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                directories.push(PathBuf::from(path));
            }
        }
    }
    directories
}

fn from_layer(layer: &ConfigLayer) -> (MemorySettings, Vec<PathBuf>) {
    let mut settings = MemorySettings::default();
    let directories = layer
        .values
        .as_ref()
        .map(|document| parse_document(document, &mut settings))
        .unwrap_or_default();
    (settings, directories)
}

fn from_workspace(view: &WorkspaceConfigView) -> (MemorySettings, Vec<PathBuf>) {
    let mut settings = MemorySettings::default();
    let directories = parse_document(&view.effective, &mut settings);
    let enabled = |source: ConfigSource| {
        view.layers
            .iter()
            .find(|layer| layer.source == source)
            .is_none_or(|layer| layer.status != LayerStatus::Disabled)
    };
    settings.user_settings_enabled = enabled(ConfigSource::User);
    settings.additional_settings_enabled = enabled(ConfigSource::Additional);
    settings.project_settings_enabled = enabled(ConfigSource::Project);
    settings.local_settings_enabled = enabled(ConfigSource::Local);
    (settings, directories)
}

/// Read user-level settings from the configuration service.
pub async fn read_user(provider: &SettingsProvider) -> (MemorySettings, Vec<PathBuf>) {
    match provider.read_user().await {
        Ok(layer) => from_layer(&layer),
        Err(_) => (MemorySettings::default(), Vec::new()),
    }
}

/// Read merged effective settings and source gates for a workspace directory.
///
/// Uses `SettingsProvider::bind_workspace` and `read_config(..., None)` so
/// enabled sources (User/Additional/Project/Local) and their merged effective
/// fields are resolved by the configuration plugin. Corrupt/unavailable
/// configuration falls back to the user layer without disabling layers.
pub async fn read_workspace(
    provider: &SettingsProvider,
    root: &Path,
    directory: &Path,
) -> (MemorySettings, Vec<PathBuf>) {
    let binding = WorkspaceBinding {
        root: root.to_path_buf(),
        directory: directory.to_path_buf(),
        enabled_sources: None,
        flag_document: None,
    };
    let Ok(workspace) = provider.bind_workspace(binding).await else {
        return read_user(provider).await;
    };
    match provider.read_config(&workspace, None).await {
        Ok(ConfigRead::Workspace(view)) => from_workspace(&view),
        Ok(ConfigRead::Layer(view)) => from_layer(&view.layer),
        Err(_) => read_user(provider).await,
    }
}

#[cfg(test)]
#[path = "../../tests/unit/memory_workspace/settings/tests.rs"]
mod tests;
