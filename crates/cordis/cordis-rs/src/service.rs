//! 类型化服务的声明、精确 Realm 解析和发布目录。

use std::{
    any::{Any, TypeId, type_name},
    collections::HashMap,
    sync::Arc,
};

mod index;
mod store;
mod view;

pub(crate) use index::{DependencyNotifications, DependencyWatch};
pub(crate) use store::{Publication, ServiceStore};
pub(crate) use view::ServiceView;

/// 同一运行时内的服务名称只能对应一种 Rust 类型。
pub trait Service: Send + Sync + 'static {
    const NAME: &'static str;
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct Declaration {
    name: &'static str,
    kind: TypeId,
    rust_type: &'static str,
}

impl Declaration {
    fn of<S: Service>() -> Self {
        Self {
            name: S::NAME,
            kind: TypeId::of::<S>(),
            rust_type: type_name::<S>(),
        }
    }
}

type ServiceValue = Arc<dyn Any + Send + Sync>;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ServiceRealm {
    runtime_id: u64,
    identity: u64,
    declaration: Declaration,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct ServiceKey {
    pub(crate) name: &'static str,
    realm: u64,
}

pub(crate) type ServiceOccurrence = u64;

#[derive(Debug, thiserror::Error)]
pub enum ServiceLookupError {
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

#[derive(Clone, Eq, PartialEq, Debug)]
struct Dependency {
    declaration: Declaration,
    required: bool,
}

impl InjectSpec {
    pub fn none() -> Self {
        Self::default()
    }

    pub fn require<S: Service>(self) -> Self {
        self.add::<S>(true)
    }

    pub fn optional<S: Service>(self) -> Self {
        self.add::<S>(false)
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

    fn add<S: Service>(mut self, required: bool) -> Self {
        let declaration = Declaration::of::<S>();
        if let Some(existing) = self
            .requests
            .iter_mut()
            .find(|dependency| dependency.declaration == declaration)
        {
            existing.required |= required;
        } else {
            self.requests.push(Dependency {
                declaration,
                required,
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
}

#[derive(Clone, Eq, PartialEq, Debug)]
pub(crate) struct DependencyTarget {
    pub(crate) dependency: BoundDependency,
    pub(crate) occurrence: Option<ServiceOccurrence>,
}

impl DependencyTarget {
    pub(crate) fn missing_name(&self) -> Option<&'static str> {
        (self.dependency.required && self.occurrence.is_none()).then_some(self.dependency.key.name)
    }
}

#[cfg(test)]
#[path = "../tests/unit/service/tests.rs"]
mod tests;
