//! 管理会话选模与个人默认，不负责接入装配或 Turn 派发。

mod http;
mod plugin;
mod refresh;
pub use refresh::{CatalogRefresh, CatalogTrigger};
mod session_model_selection;
pub use http::{
    CatalogAuthorization, CatalogCaller, CatalogProviderRead, CatalogRead, CatalogReader,
    CatalogScopeError, CatalogScopeFuture, CatalogScopeResolver, DeclaredProviderRead,
    DeclaredUnavailable, DefaultModelUpdater, HTTP_ROUTES, ModelCatalogQuery, ProvidersReadCheck,
    RefreshFuture, RefreshPublisher, TranscriptScopeResolver, is_config_providers_path,
};
pub use plugin::{ModelSelectionPlugin, SelectionConfig, with_launcher_project};
pub use session_model_selection::{TranscriptModelError, TranscriptModelStore};

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::Factory;

/// An explicit override works even when the session selector is unavailable.
/// Resolve the service only for a turn that needs the stored choice.
pub fn choose_for_admission(
    selector: impl FnOnce() -> Option<
        cordis_plugin_sdk::ServiceRef<model_selection_contracts::services::ModelSelector>,
    >,
    session_id: &str,
    scope: agent_runtime_contracts::TurnAdmissionScope<'_>,
    requested: Option<&core_contracts::ModelRef>,
) -> Result<model_access_contracts::SessionModelChoice, model_access_contracts::ModelSelectionError>
{
    use model_access_contracts::ModelSelectionError;
    if requested.is_some() {
        return choose_for_turn(None, session_id, scope, requested);
    }
    selector()
        .ok_or(ModelSelectionError::Unavailable)?
        .call(|service, _| choose_for_turn(Some(service), session_id, scope, None))
        .map_err(|_| ModelSelectionError::Unavailable)?
}

/// An explicit Turn override is independent of the stored session choice.
pub fn choose_for_turn(
    selector: Option<&dyn model_access_contracts::ModelSelectionBackend>,
    session_id: &str,
    scope: agent_runtime_contracts::TurnAdmissionScope<'_>,
    requested: Option<&core_contracts::ModelRef>,
) -> Result<model_access_contracts::SessionModelChoice, model_access_contracts::ModelSelectionError>
{
    use model_access_contracts::{ModelSelectionError, SessionModelChoice};
    match requested {
        Some(model) => Ok(SessionModelChoice {
            model: model.clone(),
            stored: None,
            revision: None,
        }),
        None => selector
            .ok_or(ModelSelectionError::Unavailable)?
            .current(session_id, scope),
    }
}
