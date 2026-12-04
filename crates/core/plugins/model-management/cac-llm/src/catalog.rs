use core_contracts::{ModelProviderInfo, ModelRouteScope};
use model_access_contracts::services::LlmRuntime;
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
