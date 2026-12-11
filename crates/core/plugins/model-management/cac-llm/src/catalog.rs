use agent_runtime_contracts::TurnAdmissionScope;
use core_contracts::{Modality, ModelRef, ModelRouteScope};
use model_access_contracts::{ModelSelectionBackend, ModelSelectionError, services::LlmRuntime};
use std::collections::{BTreeMap, BTreeSet};

/// 补全模型的接入标识。只传模型 ID 时，按接入 ID 顺序选择当前作用域内首个可用路由。
pub fn resolve_model_reference(
    catalog: &LlmRuntime,
    scope: Option<&ModelRouteScope>,
    model: ModelRef,
) -> Option<ModelRef> {
    let available = |model: &ModelRef| {
        scope
            .map_or_else(
                || catalog.resolve(model),
                |scope| catalog.resolve_for(scope, model),
            )
            .is_some()
    };
    if model.provider_id.is_some() {
        return available(&model).then_some(model);
    }
    let mut providers =
        scope.map_or_else(|| catalog.providers(), |scope| catalog.providers_for(scope));
    providers.sort_unstable_by(|left, right| left.id.cmp(&right.id));
    providers
        .into_iter()
        .filter(|provider| provider.models.contains(&model.model_id))
        .find_map(|provider| {
            let resolved = ModelRef {
                provider_id: Some(provider.id),
                model_id: model.model_id.clone(),
            };
            available(&resolved).then_some(resolved)
        })
}

#[derive(Clone, Copy)]
pub enum CatalogProviderSource {
    Codeagent,
    Custom,
}

pub struct CatalogProvider {
    pub id: String,
    pub name: String,
    pub source: CatalogProviderSource,
    pub model_ids: Vec<String>,
    pub unavailable_reason: Option<&'static str>,
}

pub struct ModelCatalogSnapshot {
    pub providers: Vec<CatalogProvider>,
    pub defaults: BTreeMap<String, String>,
}

/// Combine the scoped registry with the custom plugin's published IDs and declarations.
pub fn assemble_model_catalog(
    catalog: &LlmRuntime,
    scope: Option<&ModelRouteScope>,
    custom_ids: BTreeSet<String>,
    mut declared: BTreeMap<String, (Vec<String>, &'static str)>,
) -> ModelCatalogSnapshot {
    let active = scope.map_or_else(|| catalog.providers(), |scope| catalog.providers_for(scope));
    let mut defaults = BTreeMap::new();
    let mut providers = Vec::with_capacity(active.len() + declared.len());
    for provider in active {
        declared.remove(&provider.id);
        let source = if custom_ids.contains(&provider.id) {
            CatalogProviderSource::Custom
        } else {
            CatalogProviderSource::Codeagent
        };
        defaults.insert(provider.id.clone(), provider.default_model);
        providers.push(CatalogProvider {
            id: provider.id,
            name: provider.name,
            source,
            model_ids: provider.models,
            unavailable_reason: None,
        });
    }
    providers.extend(
        declared
            .into_iter()
            .filter_map(|(id, (model_ids, reason))| {
                (!model_ids.is_empty()).then(|| CatalogProvider {
                    name: id.clone(),
                    id,
                    source: CatalogProviderSource::Custom,
                    model_ids,
                    unavailable_reason: Some(reason),
                })
            }),
    );
    ModelCatalogSnapshot {
        providers,
        defaults,
    }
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
