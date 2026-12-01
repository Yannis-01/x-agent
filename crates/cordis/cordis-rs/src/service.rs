//! 类型化服务的声明、精确 Realm 解析和发布目录。

use std::{
    any::{Any, TypeId, type_name},
    collections::HashMap,
    sync::Arc,
};

mod bindings;
mod call;
pub(crate) mod control;
pub use control::{
    InternalGet, InternalSet, ServiceControlError, ServiceGet, ServiceNext, ServiceRead, ServiceSet,
};
mod directory;
mod index;
mod lease;
mod store;
mod trace;
mod view;
pub use call::{
    ExtendedServiceRef, InterceptError, InterceptedService, InvocableService, ServiceCallError,
    ServiceExtension, ServiceRef,
};
pub use trace::{TraceContext, Traceable, get_traceable};

pub(crate) use bindings::{PublicationReaders, ServiceBindings};
pub use directory::{ServiceInfo, ServiceKind};
pub(crate) use index::{DependencyNotifications, DependencyWatch};
pub use lease::ServiceLease;
pub(crate) use store::{Publication, ServiceStore};
pub(crate) use view::ServiceView;

/// 同一运行时内的服务名称只能对应一种 Rust 类型。
pub trait Service: Send + Sync + 'static {
    const NAME: &'static str;
    /// Directory classification; accessors override this without evaluating them.
    const KIND: ServiceKind = ServiceKind::Service;
}

/// Which publications an unrestricted directory inspection can observe.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ServiceVisibility {
    /// Only publications whose provider has committed its current startup.
    Published,
    /// Also inspect staged publications; this does not satisfy dependencies.
    IncludingStaged,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct Declaration {
    name: &'static str,
    kind: TypeId,
    rust_type: &'static str,
    category: ServiceKind,
}

impl Declaration {
    fn of<S: Service>() -> Self {
        Self {
            name: S::NAME,
            kind: TypeId::of::<S>(),
            rust_type: type_name::<S>(),
            category: S::KIND,
        }
    }
}

pub(crate) type ServiceValue = Arc<dyn Any + Send + Sync>;
pub(crate) type AvailabilityCheck = dyn Fn(Option<ServiceValue>) -> bool + Send + Sync;
pub(crate) type ConsumerCheck = dyn Fn(Option<ServiceValue>, &crate::Context) -> bool + Send + Sync;

#[derive(Debug, thiserror::Error)]
pub enum ServiceUpdateError {
    #[error(transparent)]
    Control(#[from] control::ServiceControlError),
    #[error(transparent)]
    Closed(#[from] crate::GenerationClosed),
    #[error("service {name} was not provided by this generation")]
    NotProvided { name: &'static str },
    #[error("service availability check panicked")]
    CheckPanicked,
    #[error("service changed while its availability was being checked")]
    StaleChange,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ServiceRealm {
    runtime_id: u64,
    identity: u64,
    declaration: Declaration,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct ServiceKey {
    pub(crate) name: &'static str,
    realm: (u64, u64),
}

pub(crate) type ServiceOccurrence = u64;

#[derive(Debug, thiserror::Error)]
pub enum ServiceLookupError {
    #[error(transparent)]
    Control(#[from] control::ServiceControlError),
    #[error("service {name} was not declared in this generation's inject specification")]
    Undeclared { name: &'static str },
    #[error("the service access context has finished cleanup")]
    InactiveContext,
    #[error("service name is empty")]
    InvalidName,
    #[error("service {name} is unavailable in the selected realm")]
    Missing { name: &'static str },
    #[error("service {name} uses {actual}, requested {expected}")]
    TypeConflict {
        name: &'static str,
        expected: &'static str,
        actual: &'static str,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum ServicePublishError {
    #[error("service publication would introduce a dependency cycle between provider generations")]
    DependencyCycle,
    #[error("service name is empty")]
    InvalidName,
    #[error("service {name} uses {actual}, attempted to register {expected}")]
    TypeConflict {
        name: &'static str,
        expected: &'static str,
        actual: &'static str,
    },
    #[error("service {name} is already published in the selected realm")]
    Duplicate { name: &'static str },
    #[error("service {name} does not match publication position {position}")]
    WrongPosition {
        name: &'static str,
        position: &'static str,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum ServiceRealmError {
    #[error("service realm belongs to a different runtime")]
    ForeignRuntime,
    #[error("service realm belongs to {actual}, requested {expected}")]
    WrongService {
        expected: &'static str,
        actual: &'static str,
    },
}

/// 声明 Fiber 对类型化服务的必需或可选依赖。
#[derive(Clone, Debug, Default)]
pub struct InjectSpec {
    requests: Vec<Dependency>,
}

/// Declaration metadata only; reading or editing this snapshot grants no access.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DependencyInfo {
    pub name: &'static str,
    pub rust_type: &'static str,
    pub required: bool,
    pub realm: Option<ServiceRealm>,
    /// Number of configuration layers declared on this dependency.
    pub intercept_layers: usize,
}

#[derive(Clone, Eq, PartialEq, Debug)]
struct Dependency {
    declaration: Declaration,
    realm: Option<ServiceRealm>,
    required: bool,
    intercepts: Vec<view::InterceptEntry>,
}

impl InjectSpec {
    /// One row per declared service position, in declaration order.
    /// Missing optional services are included; inherited context data is not.
    pub fn entries(&self) -> Vec<DependencyInfo> {
        self.requests
            .iter()
            .map(|request| DependencyInfo {
                name: request.declaration.name,
                rust_type: request.declaration.rust_type,
                required: request.required,
                realm: request.realm,
                intercept_layers: request.intercepts.len(),
            })
            .collect()
    }
    pub fn none() -> Self {
        Self::default()
    }

    pub fn require<S: Service>(self) -> Self {
        self.add::<S>(true)
    }

    pub fn optional<S: Service>(self) -> Self {
        self.add::<S>(false)
    }

    /// Require an exact service position. Multiple positions of the same Rust
    /// service type remain separate dependencies, useful for protocol adapters.
    pub fn require_in<S: Service>(self, realm: ServiceRealm) -> Result<Self, ServiceRealmError> {
        self.add_in::<S>(realm, true)
    }

    pub fn optional_in<S: Service>(self, realm: ServiceRealm) -> Result<Self, ServiceRealmError> {
        self.add_in::<S>(realm, false)
    }

    fn add_in<S: Service>(
        mut self,
        realm: ServiceRealm,
        required: bool,
    ) -> Result<Self, ServiceRealmError> {
        let declaration = Declaration::of::<S>();
        if realm.declaration != declaration {
            return Err(ServiceRealmError::WrongService {
                expected: declaration.rust_type,
                actual: realm.declaration.rust_type,
            });
        }
        if let Some(existing) = self
            .requests
            .iter_mut()
            .find(|entry| entry.declaration == declaration && entry.realm == Some(realm))
        {
            existing.required |= required;
        } else {
            self.requests.push(Dependency {
                declaration,
                realm: Some(realm),
                required,
                intercepts: Vec::new(),
            });
        }
        Ok(self)
    }

    /// Configure this consumer's required service using the service's own type.
    /// Layers follow inherited context settings and precede local/head settings.
    pub fn require_configured<S: InterceptedService>(self, config: S::Intercept) -> Self {
        self.configured::<S>(true, config)
    }

    /// An absent optional service does not prevent the plugin from starting.
    pub fn optional_configured<S: InterceptedService>(self, config: S::Intercept) -> Self {
        self.configured::<S>(false, config)
    }

    fn configured<S: InterceptedService>(self, required: bool, config: S::Intercept) -> Self {
        let mut spec = self.add::<S>(required);
        spec.requests
            .iter_mut()
            .find(|request| {
                request.declaration == Declaration::of::<S>() && request.realm.is_none()
            })
            .expect("dependency was inserted")
            .intercepts
            .push(view::InterceptEntry::new(config));
        spec
    }

    pub(crate) fn valid(&self) -> bool {
        let mut types = HashMap::new();
        self.requests.iter().all(|dependency| {
            let declaration = dependency.declaration;
            !declaration.name.trim().is_empty()
                && *types.entry(declaration.name).or_insert(declaration.kind) == declaration.kind
        })
    }

    pub(crate) fn same_requirements(&self, other: &Self) -> bool {
        self.requests.len() == other.requests.len()
            && self
                .requests
                .iter()
                .all(|request| other.requests.contains(request))
    }

    #[cfg(feature = "loader")]
    pub(crate) fn same_declarations(&self, other: &Self) -> bool {
        self.requests.len() == other.requests.len()
            && self.requests.iter().all(|request| {
                other.requests.iter().any(|candidate| {
                    request.declaration == candidate.declaration
                        && request.realm == candidate.realm
                        && request.required == candidate.required
                })
            })
    }

    fn add<S: Service>(mut self, required: bool) -> Self {
        let declaration = Declaration::of::<S>();
        if let Some(existing) = self
            .requests
            .iter_mut()
            .find(|dependency| dependency.declaration == declaration && dependency.realm.is_none())
        {
            existing.required |= required;
        } else {
            self.requests.push(Dependency {
                declaration,
                realm: None,
                required,
                intercepts: Vec::new(),
            });
        }
        self
    }
}

#[derive(Clone, Eq, PartialEq, Debug)]
pub(crate) struct BoundDependency {
    pub(crate) key: ServiceKey,
    pub(crate) required: bool,
    declaration: Declaration,
    intercepts: Vec<view::InterceptEntry>,
}

#[derive(Clone, Debug)]
pub(crate) struct DependencyTarget {
    pub(crate) dependency: BoundDependency,
    pub(crate) occurrence: Option<ServiceOccurrence>,
    availability_revision: u64,
    pub(crate) accepted: bool,
    // Validation evidence, not a reason to restart an otherwise unchanged binding.
    pub(crate) check_revision: Option<(u64, u64)>,
}

impl PartialEq for DependencyTarget {
    fn eq(&self, other: &Self) -> bool {
        self.dependency == other.dependency
            && self.occurrence == other.occurrence
            && self.availability_revision == other.availability_revision
            && self.accepted == other.accepted
    }
}
impl Eq for DependencyTarget {}

impl DependencyTarget {
    pub(crate) fn missing_name(&self) -> Option<&'static str> {
        (self.dependency.required && !self.accepted).then_some(self.dependency.key.name)
    }
}

#[cfg(test)]
#[path = "../tests/unit/service/tests.rs"]
mod tests;
