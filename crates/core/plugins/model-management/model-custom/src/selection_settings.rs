//! Persist only the validated selector pair. Settings owns the physical files,
//! admission, review of external edits, and publication of layer changes.
use crate::{CustomModels, PLUGIN_ID};
use configuration_and_feature_flags_contracts::{
    services::{ConfigSchemaRegistry, ScopedSettingsWriter, SettingsProvider, SettingsWriter},
    settings::{
        ConfigSource, Document, FieldSpec, Registration, SettingsMutation, WorkspaceBinding,
        WritableSource,
    },
};
use cordis_plugin_sdk::{PluginRunContext, ServiceRef};
use core_contracts::{ModelRef, ModelRouteScope};
use std::io;

pub(crate) struct SelectionSettings {
    provider: SettingsProvider,
    writer: ScopedSettingsWriter,
}

impl SelectionSettings {
    pub(crate) fn bind(context: &PluginRunContext) -> io::Result<Option<Self>> {
        let (Ok(registry), Ok(provider), Ok(writer)) = (
            context.get::<ConfigSchemaRegistry>(),
            context.get::<SettingsProvider>(),
            context.get::<SettingsWriter>(),
        ) else {
            return Ok(None);
        };
        let fields = ["provider", "model"].map(|key| {
            FieldSpec::string(key)
                .private()
                .writable_in([WritableSource::User, WritableSource::Local])
        });
        registry
            .call(|registry, _| registry.register_fields(Registration::new(PLUGIN_ID, fields)))
            .map_err(io::Error::other)?
            .map_err(io::Error::other)?;
        Ok(Some(Self {
            provider: provider
                .call(|service, _| service.clone())
                .map_err(io::Error::other)?,
            writer: writer
                .call(|service, _| service.for_owner(PLUGIN_ID))
                .map_err(io::Error::other)?,
        }))
    }
}

/// Sync a confirmed session choice. The host resolves the authorized project;
/// a missing project never falls back to the process working directory.
pub async fn sync_selection(
    models: ServiceRef<CustomModels>,
    project: Option<(ModelRouteScope, String)>,
    model: ModelRef,
    sync_user: bool,
) -> (bool, bool) {
    let Some(provider) = model.provider_id else {
        return (false, false);
    };
    let fields = Document::from([
        ("provider".to_owned(), provider.into()),
        ("model".to_owned(), model.model_id.into()),
    ]);
    models
        .call_async(move |models, _| async move {
            let (Some(settings), Some(management)) =
                (&models.selection_settings, models.provider_settings())
            else {
                return (false, false);
            };
            // Publish the selectors only after Settings accepts the write. A failure
            // in one layer must not suppress the other layer or undo the session.
            let mutation = SettingsMutation::Patch(fields.clone());
            let user = sync_user
                && settings
                    .writer
                    .write_user(mutation.clone(), None)
                    .await
                    .is_ok()
                && management.refresh_selection(fields).is_ok();
            let Some((scope, root)) = project else {
                return (user, false);
            };
            let Ok(workspace) = settings
                .provider
                .bind_workspace(WorkspaceBinding {
                    root: root.clone().into(),
                    directory: root.clone().into(),
                    enabled_sources: Some(vec![ConfigSource::Local]),
                    flag_document: None,
                })
                .await
            else {
                return (user, false);
            };
            if settings
                .writer
                .apply_mutation(&workspace, WritableSource::Local, mutation)
                .await
                .is_err()
            {
                return (user, false);
            }
            let refreshed =
                tokio::task::spawn_blocking(move || models.ensure_project_settings(&scope, &root))
                    .await;
            (user, matches!(refreshed, Ok(Ok(()))))
        })
        .await
        .unwrap_or_default()
}
