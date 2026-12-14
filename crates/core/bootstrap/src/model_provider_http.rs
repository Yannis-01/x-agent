//! Shared Settings-backed provider management state.
//!
//! The HTTP boundary now lives in the `model_custom` plugin. This module keeps
//! the host-owned state that the catalog snapshot and model selection still
//! read, and adapts the host's workspace and Settings access for the plugin.

use crate::{ServerState, service::settings_model_credentials};
use codeagent_plugin_cac_llm::{HttpsCodecRegistry, HttpsModelGateway};
use codeagent_plugin_configuration_and_feature_flags::{
    ModelProviderSettings,
    settings::{ModelProviderWrite, ProjectModelSettings, document::parse_file},
};
use codeagent_plugin_model_custom::{
    HttpConfig, LockedProviderSettings, ModelWorkspaceError, ModelWorkspaceHost,
    ProviderManagement as ManagedProviders, ProviderManagementPolicy, SettingsModelConnections,
};
use configuration_and_feature_flags_contracts::settings::{Document, SettingsError};
use cordis_rs::ServiceRef;
use core_contracts::ModelRouteScope;
use std::{io, path::Path as FilePath, sync::Arc};
use zeroize::Zeroizing;

#[cfg(test)]
#[path = "../tests/unit/model_provider_http.rs"]
mod tests;

pub(crate) struct ProviderManagement {
    settings: ServiceRef<ModelProviderSettings>,
    providers: Arc<ManagedProviders>,
}

impl ProviderManagement {
    pub(crate) fn new(
        settings: ServiceRef<ModelProviderSettings>,
        startup_bytes: Option<&[u8]>,
    ) -> io::Result<Self> {
        let document = startup_bytes
            .map(parse_file)
            .transpose()
            .map_err(|_| io::Error::other("could not read the initial provider settings"))?
            .unwrap_or_default();
        let providers = ManagedProviders::new(
            document,
            ProviderManagementPolicy {
                valid_base_url: HttpsModelGateway::is_supported_base_url,
                has_environment_credential: |name| {
                    std::env::var(name)
                        .ok()
                        .map(Zeroizing::new)
                        .is_some_and(|value| !value.trim().is_empty())
                },
                profile_available: |profile| HttpsCodecRegistry::builtins().contains(profile),
                protect_credential: settings_model_credentials::encrypt,
            },
        )?;
        Ok(Self {
            settings,
            providers: Arc::new(providers),
        })
    }

    #[cfg(test)]
    pub(crate) fn publish_project(
        &self,
        scope: &ModelRouteScope,
        bytes: Option<&[u8]>,
        publish_routes: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
        let document = bytes
            .map(parse_file)
            .transpose()
            .map_err(|_| io::Error::other("could not read workspace provider settings"))?;
        self.providers
            .publish_project(scope, document.as_ref(), publish_routes)
    }

    pub(crate) fn published_settings(&self) -> Arc<ManagedProviders> {
        self.providers.clone()
    }

    /// Host-owned Settings and workspace access for the plugin HTTP boundary.
    pub(crate) fn http_config(
        &self,
        workspace: Arc<dyn ModelWorkspaceHost>,
        connections: SettingsModelConnections,
    ) -> HttpConfig {
        let settings = self.settings.clone();
        let lock_settings = settings.clone();
        HttpConfig {
            management: Some(self.providers.clone()),
            connections,
            workspace,
            lock_settings: Arc::new(move || {
                let settings = lock_settings.clone();
                Box::pin(async move {
                    let write = settings
                        .call_async(|service, _| async move { service.lock_user().await })
                        .await
                        .map_err(|_| settings_unavailable())?
                        .map_err(|_| settings_unavailable())?;
                    Ok(Box::new(LockedSettings(write)) as Box<dyn LockedProviderSettings + Send>)
                })
            }),
            project_settings: Arc::new(move |root| {
                let file = ProjectModelSettings::resolve(FilePath::new(root))
                    .map_err(|_| settings_unavailable())?;
                settings
                    .call(|service, _| service.project_snapshot(&file))
                    .map_err(|_| settings_unavailable())?
            }),
        }
    }

    pub(crate) fn project_document(
        &self,
        file: Option<&ProjectModelSettings>,
    ) -> Result<Option<Document>, SettingsError> {
        let Some(file) = file else { return Ok(None) };
        self.settings
            .call(|service, _| service.project_snapshot(file))
            .map_err(|_| settings_unavailable())
            .and_then(|result| result)
    }

    pub(crate) fn model_display_name(
        &self,
        model: &core_contracts::ModelRef,
    ) -> io::Result<Option<String>> {
        self.model_display_name_for(None, model)
    }

    pub(crate) fn model_display_name_for(
        &self,
        scope: Option<&ModelRouteScope>,
        model: &core_contracts::ModelRef,
    ) -> io::Result<Option<String>> {
        self.providers.model_display_name(scope, model)
    }

    pub(crate) fn model_display_names(
        &self,
        scope: &ModelRouteScope,
    ) -> io::Result<std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>>
    {
        self.providers.model_display_names(scope)
    }
}

fn settings_unavailable() -> SettingsError {
    SettingsError::Unavailable("model provider settings are unavailable".into())
}

struct LockedSettings(ModelProviderWrite);

impl LockedProviderSettings for LockedSettings {
    fn document(&self) -> Option<&Document> {
        self.0.document()
    }

    fn commit(&mut self, draft: Document) -> Result<(), SettingsError> {
        self.0.commit(draft)
    }

    fn read_committed(&self) -> Result<Option<Document>, SettingsError> {
        Ok(self.0.document().cloned())
    }
}

/// Adapts the host's storage-backed model scope resolution for the plugin.
pub(crate) struct ModelWorkspaceAccess(pub(crate) ServerState);

impl ModelWorkspaceHost for ModelWorkspaceAccess {
    fn authorize_catalog_scope(
        &self,
        owner: Option<&str>,
        workspace: Option<&str>,
        directory: Option<&str>,
    ) -> Result<Option<ModelRouteScope>, ModelWorkspaceError> {
        crate::model_scope::authorize_model_catalog_scope(&self.0, owner, workspace, directory)
            .map_err(ModelWorkspaceError::from)
    }

    fn resolve_workspace(
        &self,
        owner: Option<&str>,
        workspace: Option<&str>,
        directory: Option<&str>,
    ) -> Result<Option<(ModelRouteScope, String)>, ModelWorkspaceError> {
        crate::model_scope::resolve_model_workspace(&self.0, owner, workspace, directory)
            .map_err(ModelWorkspaceError::from)
    }
}

impl From<crate::model_scope::ModelScopeError> for ModelWorkspaceError {
    fn from(error: crate::model_scope::ModelScopeError) -> Self {
        match error {
            crate::model_scope::ModelScopeError::InvalidSelector => Self::InvalidSelector,
            crate::model_scope::ModelScopeError::WorkspaceNotFound => Self::WorkspaceNotFound,
            crate::model_scope::ModelScopeError::Unavailable => Self::Unavailable,
        }
    }
}
