//! 从固定版本清单生成可以解释、重放和校验的装配计划。

use crate::{PluginManifest, ServiceRequirement, version_range::parse_range};
use semver::Version;
use std::collections::{BTreeMap, BTreeSet};
use thiserror::Error;

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct PluginIdentity {
    pub plugin_id: String,
    pub version: String,
}

impl PluginIdentity {
    pub fn new(plugin_id: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            plugin_id: plugin_id.into(),
            version: version.into(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LoadRequest {
    pub(crate) candidates: Vec<PluginIdentity>,
}

impl LoadRequest {
    /// 由 Profile 选择候选版本，解析器不隐式替换可信内建实现或挑选包版本。
    pub fn new(candidates: impl IntoIterator<Item = PluginIdentity>) -> Self {
        let mut candidates: Vec<_> = candidates.into_iter().collect();
        candidates.sort();
        Self { candidates }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LoadPlan {
    pub(crate) request: LoadRequest,
    pub(crate) entries: Vec<PluginLoad>,
}

impl LoadPlan {
    /// 候选项的启动顺序。提供方先于消费方，独立项按插件标识排序。
    pub fn entries(&self) -> &[PluginLoad] {
        &self.entries
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PluginLoad {
    pub plugin: PluginIdentity,
    pub bindings: Vec<ServiceBinding>,
    pub unavailable_optional_services: Vec<ServiceGap>,
}

impl PluginLoad {
    /// 缺失可选依赖时仍可启动，由调用方据此发布 Degraded 健康状态。
    pub fn is_degraded(&self) -> bool {
        !self.unavailable_optional_services.is_empty()
    }
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum ServiceSource {
    Builtin,
    Plugin(PluginIdentity),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ServiceBinding {
    pub name: String,
    pub version: String,
    pub source: ServiceSource,
}

/// 保留请求范围和已装配中的版本，便于状态面板说明可选能力的恢复条件。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ServiceGap {
    pub name: String,
    pub version_range: String,
    pub available_versions: Vec<String>,
}

#[derive(Debug, Error, Eq, PartialEq)]
pub enum DependencyError {
    #[error("plugin version is unavailable for planning: {0:?}")]
    CandidateUnavailable(PluginIdentity),
    #[error("more than one selection for plugin {0}")]
    DuplicateSelection(String),
    #[error("plugin {plugin:?} conflicts with {other:?}")]
    Conflict {
        plugin: PluginIdentity,
        other: PluginIdentity,
    },
    #[error(
        "{plugin:?} requires {name} {version_range}, available versions: {available_versions:?}"
    )]
    MissingRequired {
        plugin: Box<PluginIdentity>,
        name: String,
        version_range: String,
        available_versions: Vec<String>,
    },
    #[error("service {name} has multiple compatible providers for {plugin:?}: {providers:?}")]
    AmbiguousService {
        plugin: PluginIdentity,
        name: String,
        providers: Vec<ServiceSource>,
    },
    #[error("dependency cycle blocks plugins {blocked:?}")]
    Cycle { blocked: Vec<PluginIdentity> },
    #[error("routed plugin must be included in replacement because its bindings changed: {0:?}")]
    RebindRequired(PluginIdentity),
    #[error("builtin service declaration is invalid: {name} {version}")]
    InvalidBuiltin { name: String, version: String },
    #[error("builtin service is already registered at a different version: {0}")]
    DuplicateBuiltin(String),
}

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
