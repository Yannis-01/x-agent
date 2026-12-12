//! Configuration schema registration and settings loading for `session-worktree`.

use configuration_and_feature_flags_contracts::services::{ConfigSchemaRegistry, SettingsProvider};
use configuration_and_feature_flags_contracts::settings::{
    ConfigRead, ConfigSource, FieldSpec, LayerStatus, Registration, SettingsError,
    WorkspaceBinding, WorkspaceConfigView,
};
use std::path::Path;

pub const WORKTREE_PLUGIN_NAME: &str = "session-worktree";
pub const WORKTREE_SETTINGS_KEY: &str = "worktree";
pub const WORKTREE_META_KEY: &str = "worktree";
pub const DEFAULT_CLEANUP_PERIOD_DAYS: u64 = 30;

const LAYERS: [ConfigSource; 5] = [
    ConfigSource::User,
    ConfigSource::Additional,
    ConfigSource::Project,
    ConfigSource::Local,
    ConfigSource::Flag,
];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorktreeSettings {
    pub base_branch: Option<String>,
    pub sparse_paths: Vec<String>,
    pub symlink_directories: Vec<String>,
}

/// Registers only `worktree.*` keys. `cleanupPeriodDays` is registered solely by
/// `session-archive` and is read passively here to avoid duplicate-owner collisions.
pub fn register_fields(registry: &ConfigSchemaRegistry) -> Result<(), SettingsError> {
    registry.register_fields(Registration::new(
        WORKTREE_PLUGIN_NAME,
        [FieldSpec::object(WORKTREE_SETTINGS_KEY).properties([
            FieldSpec::string("baseBranch"),
            FieldSpec::array("sparsePaths"),
            FieldSpec::array("symlinkDirectories"),
        ])],
    ))
}

pub fn decode_from_view(view: &WorkspaceConfigView) -> WorktreeSettings {
    let mut settings = WorktreeSettings::default();
    for source in LAYERS {
        let Some(layer) = view.layers.iter().find(|layer| layer.source == source) else {
            continue;
        };
        if !matches!(layer.status, LayerStatus::Included) {
            continue;
        }
        let Some(value) = layer
            .values
            .as_ref()
            .and_then(|vals| vals.get(WORKTREE_SETTINGS_KEY))
        else {
            continue;
        };
        let Ok(serde_json::Value::Object(obj)) = serde_json::to_value(value) else {
            continue;
        };
        if let Some(branch) = obj.get("baseBranch").and_then(serde_json::Value::as_str) {
            let trimmed = branch.trim();
            if !trimmed.is_empty() {
                settings.base_branch = Some(trimmed.to_owned());
            }
        }
        if let Some(arr) = obj.get("sparsePaths").and_then(serde_json::Value::as_array) {
            settings.sparse_paths = arr
                .iter()
                .filter_map(|v| {
                    v.as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                })
                .collect();
        }
        if let Some(arr) = obj
            .get("symlinkDirectories")
            .and_then(serde_json::Value::as_array)
        {
            settings.symlink_directories = arr
                .iter()
                .filter_map(|v| {
                    v.as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                })
                .collect();
        }
    }
    settings
}

pub async fn load_worktree_settings(
    provider: Option<&SettingsProvider>,
    workspace_dir: &Path,
) -> WorktreeSettings {
    let Some(provider) = provider else {
        return WorktreeSettings::default();
    };
    let binding = WorkspaceBinding {
        root: workspace_dir.to_path_buf(),
        directory: workspace_dir.to_path_buf(),
        enabled_sources: None,
        flag_document: None,
    };
    let Ok(bound) = provider.bind_workspace(binding).await else {
        return WorktreeSettings::default();
    };
    match provider.read_config(&bound, None).await {
        Ok(ConfigRead::Workspace(view)) => decode_from_view(&view),
        _ => WorktreeSettings::default(),
    }
}

pub async fn read_cleanup_period_days(
    provider: Option<&SettingsProvider>,
    workspace_dir: &Path,
) -> u64 {
    let Some(provider) = provider else {
        return DEFAULT_CLEANUP_PERIOD_DAYS;
    };
    let binding = WorkspaceBinding {
        root: workspace_dir.to_path_buf(),
        directory: workspace_dir.to_path_buf(),
        enabled_sources: None,
        flag_document: None,
    };
    let Ok(bound) = provider.bind_workspace(binding).await else {
        return DEFAULT_CLEANUP_PERIOD_DAYS;
    };
    let Ok(ConfigRead::Workspace(view)) = provider.read_config(&bound, None).await else {
        return DEFAULT_CLEANUP_PERIOD_DAYS;
    };
    let mut days = DEFAULT_CLEANUP_PERIOD_DAYS;
    for source in LAYERS {
        let Some(layer) = view.layers.iter().find(|layer| layer.source == source) else {
            continue;
        };
        if !matches!(layer.status, LayerStatus::Included) {
            continue;
        }
        if let Some(n) = layer
            .values
            .as_ref()
            .and_then(|vals| vals.get("cleanupPeriodDays"))
            .and_then(|val| serde_json::to_value(val).ok())
            .and_then(|val| val.as_u64())
            .filter(|n| *n > 0)
        {
            days = n;
        }
    }
    days
}
