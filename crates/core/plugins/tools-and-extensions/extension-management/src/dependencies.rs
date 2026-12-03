//! 从固定版本清单生成可以解释、重放和校验的装配计划。

use crate::{PluginManifest, ServiceRequirement, version_range::parse_range};
use semver::Version;
use std::collections::{BTreeMap, BTreeSet};

pub use plugin_framework_contracts::plugin_management::{
    DependencyError, LoadPlan, LoadRequest, PluginIdentity, PluginLoad, ServiceBinding, ServiceGap,
    ServiceSource,
};

type ProviderIndex<'a> = BTreeMap<&'a str, Vec<(Version, ServiceSource)>>;

pub(crate) fn resolve(
    manifests: &BTreeMap<PluginIdentity, &PluginManifest>,
    builtins: &BTreeMap<String, Version>,
) -> Result<Vec<PluginLoad>, DependencyError> {
    let by_plugin_id: BTreeMap<_, _> = manifests
        .keys()
        .map(|plugin| (plugin.plugin_id.as_str(), plugin))
        .collect();
    let mut providers = ProviderIndex::new();
    for (name, version) in builtins {
        providers.insert(name, vec![(version.clone(), ServiceSource::Builtin)]);
    }
    for (plugin, manifest) in manifests {
        for conflict in &manifest.conflicts {
            if let Some(other) = by_plugin_id.get(conflict.as_str()) {
                return Err(DependencyError::Conflict {
                    plugin: plugin.clone(),
                    other: (*other).clone(),
                });
            }
        }
        for capability in &manifest.capabilities {
            // Manifest v1 的 Service 版本是整数，表示主版本。
            providers.entry(&capability.name).or_default().push((
                Version::new(u64::from(capability.service_version), 0, 0),
                ServiceSource::Plugin(plugin.clone()),
            ));
        }
    }

    let mut loads = BTreeMap::new();
    for (plugin, manifest) in manifests {
        let mut load = PluginLoad {
            plugin: plugin.clone(),
            bindings: Vec::new(),
            unavailable_optional_services: Vec::new(),
        };
        for (required, requests) in [
            (true, &manifest.required_services),
            (false, &manifest.optional_services),
        ] {
            for request in requests {
                match bind_service(plugin, request, &providers)? {
                    Ok(binding) => load.bindings.push(binding),
                    Err(gap) if required => {
                        return Err(DependencyError::MissingRequired {
                            plugin: Box::new(plugin.clone()),
                            name: gap.name,
                            version_range: gap.version_range,
                            available_versions: gap.available_versions,
                        });
                    }
                    Err(gap) => load.unavailable_optional_services.push(gap),
                }
            }
        }
        load.bindings
            .sort_by(|left, right| left.name.cmp(&right.name));
        load.unavailable_optional_services
            .sort_by(|left, right| left.name.cmp(&right.name));
        loads.insert(plugin.clone(), load);
    }
    sort_loads(loads)
}

fn bind_service(
    plugin: &PluginIdentity,
    request: &ServiceRequirement,
    providers: &ProviderIndex<'_>,
) -> Result<Result<ServiceBinding, ServiceGap>, DependencyError> {
    let range = parse_range(&request.version_range).expect("registered manifests are validated");
    let offered = providers
        .get(request.name.as_str())
        .map_or(&[][..], Vec::as_slice);
    let compatible: Vec<_> = offered
        .iter()
        .filter(|(version, _)| range.matches(version))
        .collect();
    match compatible.as_slice() {
        [(version, source)] => Ok(Ok(ServiceBinding {
            name: request.name.clone(),
            version: version.to_string(),
            source: source.clone(),
        })),
        [] => {
            let available_versions: BTreeSet<_> =
                offered.iter().map(|(version, _)| version).collect();
            Ok(Err(ServiceGap {
                name: request.name.clone(),
                version_range: request.version_range.clone(),
                available_versions: available_versions
                    .into_iter()
                    .map(ToString::to_string)
                    .collect(),
            }))
        }
        _ => Err(DependencyError::AmbiguousService {
            plugin: plugin.clone(),
            name: request.name.clone(),
            providers: compatible
                .into_iter()
                .map(|(_, source)| source.clone())
                .collect(),
        }),
    }
}

fn sort_loads(
    mut loads: BTreeMap<PluginIdentity, PluginLoad>,
) -> Result<Vec<PluginLoad>, DependencyError> {
    let mut outstanding = BTreeMap::new();
    let mut consumers: BTreeMap<_, Vec<_>> = BTreeMap::new();
    let mut ready = BTreeSet::new();
    for (plugin, load) in &loads {
        // 同一提供方可能暴露多个 Service，只统计一条拓扑边。
        let dependencies: BTreeSet<_> = load
            .bindings
            .iter()
            .filter_map(|binding| match &binding.source {
                ServiceSource::Builtin => None,
                ServiceSource::Plugin(provider) => Some(provider),
            })
            .collect();
        outstanding.insert(plugin.clone(), dependencies.len());
        if dependencies.is_empty() {
            ready.insert(plugin.clone());
        }
        for dependency in dependencies {
            consumers
                .entry(dependency.clone())
                .or_default()
                .push(plugin.clone());
        }
    }

    let mut ordered = Vec::with_capacity(loads.len());
    while let Some(plugin) = ready.pop_first() {
        ordered.push(loads.remove(&plugin).expect("ready node exists"));
        for consumer in consumers.remove(&plugin).unwrap_or_default() {
            let remaining = outstanding.get_mut(&consumer).expect("known consumer");
            *remaining -= 1;
            if *remaining == 0 {
                ready.insert(consumer);
            }
        }
    }
    if loads.is_empty() {
        Ok(ordered)
    } else {
        Err(DependencyError::Cycle {
            blocked: loads.into_keys().collect(),
        })
    }
}
