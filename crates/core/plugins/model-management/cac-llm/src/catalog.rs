use agent_runtime_contracts::{TurnAdmissionScope, TurnProviderBinding};
use core_contracts::{
    KernelModelProvider, Modality, ModelAdapter, ModelProviderInfo, ModelRef, ModelRouteScope,
    TextProviderIdentity,
};
use model_access_contracts::{
    ModelSelectionBackend, ModelSelectionError,
    services::{LlmRuntime, ModelProviderService},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    sync::Arc,
};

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

impl ModelCatalogSnapshot {
    /// Attach the declarations from the same publication as the active routes.
    pub fn into_read(
        self,
        declared: BTreeMap<String, model_selection_contracts::DeclaredProviderRead>,
    ) -> model_selection_contracts::CatalogRead {
        use model_selection_contracts::{CatalogProviderRead, CatalogRead};
        CatalogRead {
            providers: self
                .providers
                .into_iter()
                .map(|provider| CatalogProviderRead {
                    custom: matches!(provider.source, CatalogProviderSource::Custom),
                    id: provider.id,
                    name: provider.name,
                    model_ids: provider.model_ids,
                    unavailable_reason: provider.unavailable_reason,
                })
                .collect(),
            defaults: self.defaults,
            declared,
        }
    }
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

    first_available_text_model(catalog, scope).ok_or(ModelSelectionError::ModelUnavailable)
}

/// Chooses a registered route that can accept and return text.
pub fn first_available_text_model(
    catalog: &LlmRuntime,
    scope: Option<&ModelRouteScope>,
) -> Option<ModelRef> {
    let mut providers =
        scope.map_or_else(|| catalog.providers(), |scope| catalog.providers_for(scope));
    providers.sort_unstable_by(|left, right| left.id.cmp(&right.id));
    providers.into_iter().find_map(|mut provider| {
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
}

pub fn resolve_provider(
    catalog: &LlmRuntime,
    scope: Option<&ModelRouteScope>,
    model: &ModelRef,
) -> Option<ModelProviderService> {
    match scope {
        Some(scope) => catalog.resolve_for(scope, model),
        None => catalog.resolve(model),
    }
}

pub fn matches_provider_binding(
    provider: &impl KernelModelProvider,
    pin: &TurnProviderBinding,
) -> bool {
    provider
        .approval_provider_identity()
        .is_some_and(|identity| {
            identity.plugin_id == pin.plugin_id
                && identity.plugin_version == pin.plugin_version
                && hex::encode(identity.config_digest) == pin.config_digest
        })
}

/// Resolves the persisted provider binding, including identity-only legacy records.
pub fn resolve_bound_provider(
    catalog: &LlmRuntime,
    scope: Option<&ModelRouteScope>,
    pin: &TurnProviderBinding,
) -> Option<ModelProviderService> {
    if let Some(model) = &pin.model {
        let provider = resolve_provider(catalog, scope, model)?;
        return matches_provider_binding(&provider, pin).then_some(provider);
    }
    let mut config_digest = [0; 32];
    hex::decode_to_slice(&pin.config_digest, &mut config_digest).ok()?;
    let identity = TextProviderIdentity {
        plugin_id: pin.plugin_id.clone().into(),
        plugin_version: pin.plugin_version.clone().into(),
        config_digest,
    };
    match scope {
        Some(scope) => catalog.resolve_unique_approval_identity_for(scope, &identity),
        None => catalog.resolve_unique_approval_identity(&identity),
    }
}

/// Creates the catalog for an explicitly selected single-provider deployment.
pub fn fixed_provider_catalog(
    model: ModelRef,
    adapter: Arc<dyn ModelAdapter>,
) -> io::Result<LlmRuntime> {
    let id = model
        .provider_id
        .clone()
        .ok_or_else(|| io::Error::other("fixed model has no provider ID"))?;
    let info = ModelProviderInfo {
        id: id.clone(),
        name: id,
        models: vec![model.model_id.clone()],
        default_model: model.model_id.clone(),
    };
    Ok(crate::model_catalog(model.clone(), vec![info], [(model, adapter)].into()).into())
}
