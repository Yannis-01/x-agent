//! One coherent configuration-service view, adapted to the frozen five-source Hook contract.
//! File discovery, merging, hashing, invalidation and watching stay in the configuration plugin.
use configuration_and_feature_flags_contracts::{
    services::{BoundWorkspace, ConfigSchemaRegistry, SettingsProvider},
    settings::{
        ConfigRead, ConfigSource, FieldSpec, LayerHash, LayerStatus, Registration, SettingsError,
        WorkspaceBinding,
    },
};
use hook_management_contracts::*;

pub(crate) fn register_fields(registry: &ConfigSchemaRegistry) -> Result<(), HookError> {
    registry
        .register_fields(Registration::new(
            crate::PLUGIN_ID,
            [
                FieldSpec::object("hooks").open(),
                FieldSpec::boolean("disableAllHooks").default_value(false),
                FieldSpec::object("hook")
                    .properties([FieldSpec::boolean("sessionFrozenSnapshot").default_value(false)]),
            ],
        ))
        .map_err(|_| HookError::Unavailable("hook settings schema registration failed".into()))
}
pub(crate) struct SettingsSnapshot {
    pub(crate) entries: Vec<HookRegistration>,
    pub(crate) frozen: bool,
    pub(crate) sources: Vec<(ConfigSource, LayerHash)>,
}

/// Project-level hook settings live under `.cac`; a directory without them gains nothing from a
/// prewarmed workspace binding and its file watches.
pub(crate) fn has_project_settings(cwd: &std::path::Path) -> bool {
    ["settings.json", "settings.local.json"]
        .iter()
        .any(|name| cwd.join(".cac").join(name).is_file())
}
impl SettingsSnapshot {
    pub async fn bind(
        provider: &SettingsProvider,
        binding: WorkspaceBinding,
    ) -> Result<BoundWorkspace, HookError> {
        provider
            .bind_workspace(binding)
            .await
            .map_err(|error| match error {
                SettingsError::InvalidRequest(_) => {
                    HookError::Invalid("invalid settings workspace binding".into())
                }
                _ => HookError::Unavailable("settings workspace unavailable".into()),
            })
    }

    pub async fn read(
        provider: &SettingsProvider,
        workspace: &BoundWorkspace,
        cwd: &std::path::Path,
    ) -> Result<Self, HookError> {
        let ConfigRead::Workspace(view) = provider
            .read_config(workspace, None)
            .await
            .map_err(|_| HookError::Unavailable("settings snapshot unavailable".into()))?
        else {
            return Err(HookError::Invalid(
                "configuration service did not return a workspace view".into(),
            ));
        };
        let mut entries = Vec::new();
        let mut frozen = false;
        let mut sources = Vec::new();
        for (config_source, level) in [
            (ConfigSource::User, HookLevel::User),
            (ConfigSource::Additional, HookLevel::User),
            (ConfigSource::Project, HookLevel::Project),
            (ConfigSource::Local, HookLevel::Project),
            (ConfigSource::Flag, HookLevel::User),
        ] {
            let Some(layer) = view
                .layers
                .iter()
                .find(|layer| layer.source == config_source)
            else {
                return Err(HookError::Invalid(
                    "settings view is missing a declared source".into(),
                ));
            };
            match layer.status {
                LayerStatus::Missing | LayerStatus::Disabled => continue,
                LayerStatus::Invalid => {
                    return Err(HookError::Invalid("invalid hook settings source".into()));
                }
                LayerStatus::Included => (),
            }
            let Some(values) = &layer.values else {
                return Err(HookError::Invalid(
                    "included settings source has no values".into(),
                ));
            };
            if let Some(value) = values.get("hook") {
                let hook = serde_json::to_value(value)
                    .map_err(|_| HookError::Invalid("invalid hook settings".into()))?;
                if hook.is_null() {
                    frozen = false;
                } else if let Some(value) = hook.get("sessionFrozenSnapshot") {
                    frozen = value.as_bool().unwrap_or(false);
                }
            }
            let hash = layer
                .hash
                .ok_or_else(|| HookError::Invalid("included settings source has no hash".into()))?;
            sources.push((config_source, hash));
            // Copy only the Hook-owned fields; do not expose unrelated settings to execution.
            let mut settings = serde_json::Map::new();
            for key in ["hooks", "disableAllHooks"] {
                if let Some(value) = values.get(key) {
                    let value = serde_json::to_value(value).map_err(|_| {
                        HookError::Invalid("hook settings cannot be represented as JSON".into())
                    })?;
                    if key == "hooks" && value.is_null() {
                        continue;
                    }
                    settings.insert(
                        key.into(),
                        if key == "disableAllHooks" && value.is_null() {
                            false.into()
                        } else {
                            value
                        },
                    );
                }
            }
            if settings.is_empty() {
                continue;
            }
            entries.push(HookRegistration {
                origin: HookOrigin {
                    dialect: HookDialect::CodeAgent,
                    id: format!("settings:{config_source:?}:{}", workspace.as_str()),
                    level,
                    kind: HookSourceKind::Settings,
                    cwd: cwd.to_owned(),
                    session_id: None,
                    content_hash: hash.to_string(),
                    security: false,
                },
                settings: settings.into(),
            });
        }
        Ok(Self {
            entries,
            frozen,
            sources,
        })
    }
}
