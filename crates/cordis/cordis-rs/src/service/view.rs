use super::{
    Arc, BoundDependency, Declaration, HashMap, InjectSpec, Service, ServiceKey, ServiceRealm,
    ServiceRealmError, ServiceValue,
};
use std::any::Any;

#[derive(Clone)]
pub(crate) struct ServiceView {
    runtime_id: u64,
    realms: Arc<HashMap<Declaration, ServiceRealm>>,
    intercepts: Arc<HashMap<Declaration, Vec<InterceptEntry>>>,
}

#[derive(Clone)]
pub(super) struct InterceptEntry {
    value: ServiceValue,
    rust_type: &'static str,
}

impl InterceptEntry {
    pub(super) fn new<T: Any + Send + Sync>(config: T) -> Self {
        Self {
            value: Arc::new(config),
            rust_type: std::any::type_name::<T>(),
        }
    }
}

impl std::fmt::Debug for InterceptEntry {
    fn fmt(&self, output: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        output
            .debug_struct("InterceptEntry")
            .field("rust_type", &self.rust_type)
            .finish_non_exhaustive()
    }
}
impl PartialEq for InterceptEntry {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.value, &other.value)
    }
}
impl Eq for InterceptEntry {}

impl ServiceView {
    pub(crate) fn root(runtime_id: u64) -> Self {
        Self {
            runtime_id,
            realms: Arc::default(),
            intercepts: Arc::default(),
        }
    }

    pub(crate) fn key<S: Service>(&self) -> ServiceKey {
        self.position(Declaration::of::<S>())
    }

    pub(crate) fn new_realm<S: Service>(&self, identity: u64) -> ServiceRealm {
        ServiceRealm {
            runtime_id: self.runtime_id,
            identity,
            declaration: Declaration::of::<S>(),
        }
    }

    pub(crate) fn with_realm<S: Service>(
        &self,
        realm: ServiceRealm,
    ) -> Result<Self, ServiceRealmError> {
        if realm.runtime_id != self.runtime_id {
            return Err(ServiceRealmError::ForeignRuntime);
        }
        let declaration = Declaration::of::<S>();
        if realm.declaration != declaration {
            return Err(ServiceRealmError::WrongService {
                expected: declaration.rust_type,
                actual: realm.declaration.rust_type,
            });
        }
        let mut view = self.clone();
        Arc::make_mut(&mut view.realms).insert(declaration, realm);
        Ok(view)
    }

    pub(crate) fn with_intercept<S: Service>(&self, config: impl Any + Send + Sync) -> Self {
        let mut view = self.clone();
        Arc::make_mut(&mut view.intercepts)
            .entry(Declaration::of::<S>())
            .or_default()
            .push(InterceptEntry::new(config));
        view
    }

    pub(crate) fn with_dependency_config(&self, dependencies: &[BoundDependency]) -> Self {
        let mut view = self.clone();
        for dependency in dependencies {
            if !dependency.intercepts.is_empty() {
                Arc::make_mut(&mut view.intercepts)
                    .entry(dependency.declaration)
                    .or_default()
                    .extend(dependency.intercepts.iter().cloned());
            }
        }
        view
    }

    pub(crate) fn intercepts<S: Service, T: Any + Send + Sync>(&self) -> Vec<Arc<T>> {
        self.intercepts
            .get(&Declaration::of::<S>())
            .into_iter()
            .flatten()
            .filter_map(|entry| entry.value.clone().downcast().ok())
            .collect()
    }

    pub(crate) fn checked_intercepts<S: Service, T: Any + Send + Sync>(
        &self,
    ) -> Result<Vec<Arc<T>>, super::InterceptError> {
        self.intercepts
            .get(&Declaration::of::<S>())
            .into_iter()
            .flatten()
            .map(|entry| {
                entry
                    .value
                    .clone()
                    .downcast()
                    .map_err(|_| super::InterceptError {
                        service: S::NAME,
                        expected: std::any::type_name::<T>(),
                        actual: entry.rust_type,
                    })
            })
            .collect()
    }

    pub(crate) fn bind(&self, spec: &InjectSpec) -> Vec<BoundDependency> {
        spec.requests
            .iter()
            .map(|dependency| BoundDependency {
                key: dependency.realm.map_or_else(
                    || self.position(dependency.declaration),
                    |realm| ServiceKey {
                        name: dependency.declaration.name,
                        realm: (realm.runtime_id, realm.identity),
                    },
                ),
                required: dependency.required,
                declaration: dependency.declaration,
                intercepts: dependency.intercepts.clone(),
            })
            .collect()
    }

    pub(crate) fn position(&self, declaration: Declaration) -> ServiceKey {
        ServiceKey {
            name: declaration.name,
            // 未显式派生位置的 Service 均使用 Runtime 的默认 Realm。
            realm: self
                .realms
                .get(&declaration)
                .map_or((0, 0), |realm| (realm.runtime_id, realm.identity)),
        }
    }
}
