use super::catalog::{FieldCatalog, merge_layer};
use configuration_and_feature_flags_contracts::settings::{
    ConfigSource, Document, SettingsError, WorkspaceBinding,
};

/// Immutable inputs for a single Settings mount. The document may contain private fields.
#[derive(Clone, Default)]
pub struct StartupSettings {
    /// Per-workspace fallback, projected by the registered field owners at read time.
    pub flag_document: Option<Document>,
    /// Upper bound on file sources. An empty list disables all file layers.
    pub enabled_sources: Option<Vec<ConfigSource>>,
}

impl StartupSettings {
    pub fn is_active(&self) -> bool {
        self.flag_document.is_some() || self.enabled_sources.is_some()
    }

    pub(super) fn normalize(&mut self) -> Result<(), SettingsError> {
        if let Some(sources) = &mut self.enabled_sources {
            normalize_sources(sources)?;
        }
        Ok(())
    }

    pub(super) fn allows(&self, source: ConfigSource) -> bool {
        self.enabled_sources
            .as_ref()
            .is_none_or(|list| list.contains(&source))
    }

    pub(super) fn apply_sources(
        &self,
        binding: &mut WorkspaceBinding,
    ) -> Result<(), SettingsError> {
        if let Some(sources) = &mut binding.enabled_sources {
            normalize_sources(sources)?;
            sources.retain(|source| self.allows(*source));
        } else {
            binding.enabled_sources.clone_from(&self.enabled_sources);
        }
        Ok(())
    }

    /// The desktop view has no workspace. Apply the same public projection and
    /// all-or-nothing Flag validation as a workspace snapshot, using its catalog generation.
    pub(super) fn desktop_view(&self, catalog: &FieldCatalog, mut user: Document) -> Document {
        if let Some(flag) = &self.flag_document {
            let projected = catalog.project(ConfigSource::Flag, flag);
            if !projected.invalid {
                merge_layer(&mut user, &projected.accepted);
            }
        }
        user
    }
}

// Canonical order also makes equivalent source filters share a workspace handle.
fn normalize_sources(sources: &mut Vec<ConfigSource>) -> Result<(), SettingsError> {
    if sources
        .iter()
        .any(|source| matches!(source, ConfigSource::Plugin | ConfigSource::Flag))
    {
        return Err(SettingsError::InvalidRequest(
            "only file layers can be selected at startup".into(),
        ));
    }
    *sources = ConfigSource::ALL
        .into_iter()
        .filter(|source| sources.contains(source))
        .collect();
    Ok(())
}
