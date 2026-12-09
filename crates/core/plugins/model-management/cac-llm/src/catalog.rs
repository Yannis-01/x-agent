use agent_runtime_contracts::TurnAdmissionScope;
use core_contracts::{Modality, ModelProviderInfo, ModelRef, ModelRouteScope};
use model_access_contracts::{ModelSelectionBackend, ModelSelectionError, services::LlmRuntime};
use std::collections::BTreeMap;

/// A published provider takes precedence over a declaration with the same ID.
/// Let the caller apply its own wire representation to the remaining declarations.
pub fn catalog_candidates<T>(
    catalog: &LlmRuntime,
    scope: Option<&ModelRouteScope>,
    mut declared: BTreeMap<String, T>,
) -> (Vec<ModelProviderInfo>, BTreeMap<String, T>) {
    let providers = scope.map_or_else(|| catalog.providers(), |scope| catalog.providers_for(scope));
    for provider in &providers {
        declared.remove(&provider.id);
    }
    (providers, declared)
}

/// Resolve the effective model for a transcript session with no stored selection.
pub fn initial_transcript_model(
    catalog: &LlmRuntime,
    selector: &dyn ModelSelectionBackend,
    admission: TurnAdmissionScope<'_>,
    scope: Option<&ModelRouteScope>,
) -> Result<ModelRef, ModelSelectionError> {
    let configured = match scope {
        Some(scope) => selector.initial_model_for(admission, scope),
        None => selector.initial_model(admission),
    };
    if !matches!(configured, Err(ModelSelectionError::ModelUnavailable)) {
        return configured;
    }

    let mut providers =
        scope.map_or_else(|| catalog.providers(), |scope| catalog.providers_for(scope));
    providers.sort_unstable_by(|left, right| left.id.cmp(&right.id));
    providers
        .into_iter()
        .find_map(|mut provider| {
            // Prefer the provider's available text default, then its models in ID order.
            provider.models.sort_unstable();
            std::iter::once(&provider.default_model)
                .chain(
                    provider
                        .models
                        .iter()
                        .filter(|id| *id != &provider.default_model),
                )
                .find_map(|id| {
                    let model = ModelRef {
                        provider_id: Some(provider.id.clone()),
                        model_id: id.clone(),
                    };
                    let capabilities = catalog.model_capabilities_for(scope, &model)?;
                    let text = |modalities: Option<Vec<Modality>>| {
                        modalities.is_none_or(|modalities| modalities.contains(&Modality::Text))
                    };
                    (text(capabilities.input_modalities) && text(capabilities.output_modalities))
                        .then_some(model)
                })
        })
        .ok_or(ModelSelectionError::ModelUnavailable)
}
