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
    pub candidates: Vec<PluginIdentity>,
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
    pub request: LoadRequest,
    pub entries: Vec<PluginLoad>,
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
