//! Settings is installed before the environment service in the full host.
//! Minimal embedders may provide just the legacy environment adapter.
use crate::{
    Config, ConfigError, PLUGIN_ID,
    config::{Source, Target, settings},
    env_access,
};
use configuration_and_feature_flags_contracts::{
    services::{ConfigSchemaRegistry, SettingsProvider},
    settings::{ConfigLayer, ConfigSource, LayerStatus},
};
use cordis_plugin_sdk::{InjectSpec, PluginRunContext};

pub(super) fn inject(config: &Config) -> InjectSpec {
    match &config.source {
        Source::Hosted => InjectSpec::none()
            .optional::<ConfigSchemaRegistry>()
            .optional::<SettingsProvider>(),
        Source::Explicit(_) => InjectSpec::none(),
    }
}

fn legacy() -> Result<Vec<Target>, ConfigError> {
    match Config::from_env()? {
        Some(Config {
            source: Source::Explicit(target),
            ..
        }) => Ok(vec![*target]),
        None => Ok(Vec::new()),
        _ => Err(ConfigError),
    }
}

fn select(
    layer: ConfigLayer,
    fallback: impl FnOnce() -> Result<Vec<Target>, ConfigError>,
) -> Result<Vec<Target>, ConfigError> {
    if layer.source != ConfigSource::User {
        return Err(ConfigError);
    }
    let doc = match layer.status {
        LayerStatus::Missing => return fallback(),
        LayerStatus::Included => layer.values.ok_or(ConfigError)?,
        _ => return Err(ConfigError),
    };
    match doc.get(settings::KEY) {
        Some(block) => settings::resolve(block, env_access::credential),
        None => fallback(),
    }
}

pub(super) async fn load(
    ctx: &PluginRunContext,
    config: &Config,
) -> Result<Vec<Target>, ConfigError> {
    if let Source::Explicit(target) = &config.source {
        return Ok(vec![(**target).clone()]);
    }
    let registry = ctx.service_snapshot::<ConfigSchemaRegistry>();
    let provider = ctx.service_snapshot::<SettingsProvider>();
    match (registry, provider) {
        (Ok(registry), Ok(provider)) => {
            registry
                .register_fields(settings::registration())
                .map_err(|_| ConfigError)?;
            let layer = provider
                .for_owner(PLUGIN_ID)
                .read_user()
                .await
                .map_err(|_| ConfigError)?;
            select(layer, legacy)
        }
        (Err(_), Err(_)) => {
            // Without either service there is nothing to register. Only an
            // explicitly enabled legacy exporter can be activated here.
            let targets = legacy()?;
            if targets.is_empty() {
                return Err(ConfigError);
            }
            Ok(targets)
        }
        _ => Err(ConfigError),
    }
}

#[cfg(test)]
#[path = "../../tests/unit/plugin/settings.rs"]
mod tests;
