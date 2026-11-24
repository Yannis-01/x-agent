use std::collections::HashSet;

use super::{
    Arc, BoundDependency, Declaration, DependencyNotifications, DependencyTarget, DependencyWatch,
    HashMap, Service, ServiceKey, ServiceLookupError, ServiceOccurrence, ServicePublishError,
    ServiceValue, index::DependencyIndex,
};

#[derive(Clone)]
pub(crate) struct Publication {
    pub(crate) key: ServiceKey,
    pub(crate) occurrence: ServiceOccurrence,
    declaration: Declaration,
    value: ServiceValue,
}

#[derive(Default)]
pub(crate) struct ServiceStore {
    declarations: HashMap<&'static str, Declaration>,
    visible: HashMap<ServiceKey, Publication>,
    next_occurrence: ServiceOccurrence,
    dependencies: DependencyIndex,
}

impl ServiceStore {
    pub(crate) fn candidate<S: Service>(&mut self, key: ServiceKey, value: Arc<S>) -> Publication {
        self.next_occurrence = self
            .next_occurrence
            .checked_add(1)
            .expect("service publication identity exhausted");
        Publication {
            key,
            occurrence: self.next_occurrence,
            declaration: Declaration::of::<S>(),
            value,
        }
    }

    pub(crate) fn validate_batch(
        &self,
        candidates: &[Publication],
    ) -> Result<(), ServicePublishError> {
        let mut names = HashMap::new();
        let mut positions = HashSet::new();
        for candidate in candidates {
            let declaration = candidate.declaration;
            if declaration.name.trim().is_empty() {
                return Err(ServicePublishError::InvalidName);
            }
            if candidate.key.name != declaration.name {
                return Err(ServicePublishError::WrongPosition {
                    name: declaration.name,
                    position: candidate.key.name,
                });
            }
            let first = self
                .declarations
                .get(declaration.name)
                .copied()
                .unwrap_or_else(|| *names.entry(declaration.name).or_insert(declaration));
            if declaration.kind != first.kind {
                return Err(ServicePublishError::TypeConflict {
                    name: declaration.name,
                    expected: declaration.rust_type,
                    actual: first.rust_type,
                });
            }
            if !positions.insert(candidate.key) || self.visible.contains_key(&candidate.key) {
                return Err(ServicePublishError::Duplicate {
                    name: declaration.name,
                });
            }
        }
        Ok(())
    }

    /// 调用者在同一个目录锁区间完成整批预检与提交。
    pub(crate) fn publish_batch(&mut self, candidates: &[Publication]) {
        debug_assert!(self.validate_batch(candidates).is_ok());
        for candidate in candidates {
            self.declarations
                .entry(candidate.declaration.name)
                .or_insert(candidate.declaration);
            self.visible.insert(candidate.key, candidate.clone());
        }
    }

    /// 按发布代次撤回，返回的值由调用者在锁外销毁。
    pub(crate) fn withdraw(
        &mut self,
        key: ServiceKey,
        occurrence: ServiceOccurrence,
    ) -> Option<Publication> {
        let is_current = self
            .visible
            .get(&key)
            .is_some_and(|publication| publication.occurrence == occurrence);
        if is_current {
            self.visible.remove(&key)
        } else {
            None
        }
    }

    pub(crate) fn lookup<S: Service>(&self, key: ServiceKey) -> Result<Arc<S>, ServiceLookupError> {
        let expected = Declaration::of::<S>();
        if expected.name.trim().is_empty() {
            return Err(ServiceLookupError::InvalidName);
        }
        if let Some(actual) = self.declarations.get(key.name)
            && actual.kind != expected.kind
        {
            return Err(ServiceLookupError::TypeConflict {
                name: key.name,
                expected: expected.rust_type,
                actual: actual.rust_type,
            });
        }
        let publication = self
            .visible
            .get(&key)
            .ok_or(ServiceLookupError::Missing { name: key.name })?;
        publication
            .value
            .clone()
            .downcast()
            .map_err(|_| ServiceLookupError::TypeConflict {
                name: key.name,
                expected: expected.rust_type,
                actual: publication.declaration.rust_type,
            })
    }

    pub(crate) fn resolve(&self, dependencies: &[BoundDependency]) -> Vec<DependencyTarget> {
        dependencies
            .iter()
            .map(|dependency| {
                let occurrence = self
                    .visible
                    .get(&dependency.key)
                    .filter(|publication| publication.declaration == dependency.declaration)
                    .map(|publication| publication.occurrence);
                DependencyTarget {
                    dependency: dependency.clone(),
                    occurrence,
                }
            })
            .collect()
    }

    pub(crate) fn subscribe(&mut self, dependencies: &[BoundDependency]) -> DependencyWatch {
        self.dependencies.subscribe(dependencies)
    }

    pub(crate) fn unsubscribe(&mut self, watch: &DependencyWatch) {
        self.dependencies.unsubscribe(watch);
    }

    pub(crate) fn notifications(
        &mut self,
        keys: impl IntoIterator<Item = ServiceKey>,
    ) -> DependencyNotifications {
        self.dependencies.notifications(keys)
    }
}
