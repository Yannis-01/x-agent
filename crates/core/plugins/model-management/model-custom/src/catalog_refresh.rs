//! Settings-backed discovery for an authorized model scope.
use crate::{
    CustomModels, ProjectModelSnapshots, ProviderManagement, RefreshMode, SettingsModelConnections,
};
use configuration_and_feature_flags_contracts::settings::{Document, SettingsError};
use cordis_plugin_sdk::ServiceRef;
use core_contracts::ModelRouteScope;
use model_access_contracts::services::LlmRuntime;
use std::{io, path::Path, sync::Arc};

/// Preserve syntax errors for the last-good project snapshot fallback.
pub fn model_settings_document(
    snapshot: Result<Option<Document>, SettingsError>,
) -> io::Result<Option<Document>> {
    snapshot.map_err(|error| match error {
        // Retain the error category without exposing any configuration contents.
        SettingsError::SourceSyntax(_) => io::Error::new(
            io::ErrorKind::InvalidData,
            SettingsError::SourceSyntax("invalid model settings".into()),
        ),
        _ => io::Error::new(io::ErrorKind::InvalidData, "could not read model settings"),
    })
}

impl CustomModels {
    /// Use one project loader for initial selection and all subsequent refreshes.
    pub fn bind_settings_projects(
        &self,
        runtime: Arc<LlmRuntime>,
        management: Arc<ProviderManagement>,
        connections: SettingsModelConnections,
        read: impl Fn(&Path) -> Result<Option<Document>, SettingsError> + Send + Sync + 'static,
    ) -> io::Result<()> {
        self.bind_project_snapshots(Arc::new(ProjectModelSnapshots::new(
            self.catalog_database(),
            connections.connect,
            connections.decrypt,
            connections.profile_available,
        )));
        self.bind_project_settings_loader(move |models, scope, root| {
            models.load_project_settings(&runtime, &management, scope, root, |path| {
                model_settings_document(read(path))
            })
        })
    }
}

impl SettingsModelConnections {
    /// Reconcile settings under the publication locks before network discovery.
    pub async fn refresh_catalog(
        self,
        models: ServiceRef<CustomModels>,
        runtime: Arc<LlmRuntime>,
        scope: Option<ModelRouteScope>,
        project: Option<(ModelRouteScope, String)>,
        mode: RefreshMode,
        read_user: impl FnOnce() -> io::Result<Option<Document>> + Send + 'static,
    ) -> io::Result<()> {
        if scope
            .as_ref()
            .is_some_and(|scope| scope.workspace_id.is_some())
            && project.is_none()
            && mode != RefreshMode::Cold
        {
            return Err(io::Error::other("catalog workspace no longer available"));
        }
        let source = models.clone();
        tokio::task::spawn_blocking(move || {
            source
                .call(|m, _| {
                    if let Some(management) = m.provider_settings() {
                        management.reload_user(read_user, self, m, &runtime)?;
                    }
                    if let Some((scope, root)) = project {
                        m.reload_project_settings(&scope, &root)?;
                    }
                    Ok::<_, io::Error>(())
                })
                .map_err(io::Error::other)?
        })
        .await
        .map_err(io::Error::other)??;
        models
            .call_async(move |m, _| async move {
                m.refresh_catalog_with_mode(scope.as_ref(), mode).await
            })
            .await
            .map_err(io::Error::other)?
    }
}
