use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use super::{
    Arc, BoundDependency, Declaration, DependencyNotifications, DependencyTarget, DependencyWatch,
    HashMap, PublicationReaders, Service, ServiceBindings, ServiceKey, ServiceLookupError,
    ServiceOccurrence, ServicePublishError, ServiceValue, index::DependencyIndex,
};

#[derive(Clone)]
pub(crate) struct Publication {
    pub(crate) key: ServiceKey,
    pub(crate) occurrence: ServiceOccurrence,
    declaration: Declaration,
    value: Arc<Mutex<ServiceCell>>,
    check: Option<Arc<super::AvailabilityCheck>>,
    consumer_check: Option<Arc<super::ConsumerCheck>>,
    available: Arc<AtomicBool>,
    availability_revision: Arc<AtomicU64>,
    pub(crate) owner: Option<crate::FiberId>,
    pub(crate) readers: Arc<PublicationReaders>,
}

struct ServiceCell {
    revision: u64,
    check_revision: u64,
    value: Option<ServiceValue>,
}

impl Publication {
    pub(crate) fn change(&self, visible: bool) -> crate::ServiceChange {
        let value = if visible {
            self.value.lock().expect("service value").value.clone()
        } else {
            None
        };
        crate::ServiceChange {
            name: self.key.name,
            realm: (self.key.realm != (0, 0)).then_some(super::ServiceRealm {
                runtime_id: self.key.realm.0,
                identity: self.key.realm.1,
                declaration: self.declaration,
            }),
            provider: self.owner,
            visible,
            available: visible && value.is_some() && self.available(),
            declaration: self.declaration,
            key: self.key,
            value,
        }
    }
    pub(crate) fn with_consumer_check(mut self, check: Option<Arc<super::ConsumerCheck>>) -> Self {
        self.consumer_check = check;
        self
    }

    fn check_revision(&self) -> Option<(u64, u64)> {
        self.consumer_check.as_ref()?;
        let cell = self.value.lock().expect("service value");
        Some((cell.revision, cell.check_revision))
    }

    pub(crate) fn check_consumer(&self, context: &crate::Context) -> (bool, (u64, u64)) {
        let (value, revision) = {
            let cell = self.value.lock().expect("service value");
            (cell.value.clone(), (cell.revision, cell.check_revision))
        };
        let Ok(pin) = self.pin() else {
            return (false, revision);
        };
        let result = pin.invoke(|| {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.consumer_check.as_ref().expect("consumer check")(value, context)
            }))
        });
        let accepted = match result {
            Ok(accepted) => accepted,
            Err(panic) => {
                crate::panic_boundary::discard(panic);
                context.inner.observations.log(
                    crate::LogLevel::Error,
                    "cordis.service",
                    format!("consumer availability check for {} panicked", self.key.name),
                );
                false
            }
        };
        (accepted, revision)
    }

    pub(crate) fn for_owner(mut self, owner: crate::FiberId) -> Self {
        self.owner = Some(owner);
        self
    }

    pub(crate) fn with_check(mut self, check: Option<Arc<super::AvailabilityCheck>>) -> Self {
        self.check = check;
        self
    }

    pub(crate) fn available(&self) -> bool {
        self.available.load(Ordering::Acquire)
    }

    pub(crate) fn unavailable_snapshot(&self) -> (u64, bool) {
        (self.value.lock().expect("service value").revision, false)
    }
    pub(crate) fn pin(&self) -> Result<Arc<super::bindings::LeaseGuard>, ServiceLookupError> {
        let guard = self.readers.pin()?;
        if !self.available() {
            return Err(ServiceLookupError::Missing {
                name: self.key.name,
            });
        }
        Ok(guard)
    }

    pub(crate) fn replace<S: Service>(&self, value: Option<Arc<S>>) -> Option<ServiceValue> {
        let mut cell = self.value.lock().expect("service value");
        cell.revision = cell
            .revision
            .checked_add(1)
            .expect("service revision exhausted");
        std::mem::replace(&mut cell.value, value.map(|value| value as ServiceValue))
    }

    /// User predicates run without catalog, generation or cell locks.
    pub(crate) fn evaluate(&self) -> Result<(u64, bool), super::ServiceUpdateError> {
        let (revision, value) = {
            let cell = self.value.lock().expect("service value");
            (cell.revision, cell.value.clone())
        };
        let available = match &self.check {
            Some(check) => std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| check(value)))
                .map_err(|panic| {
                    crate::panic_boundary::discard(panic);
                    super::ServiceUpdateError::CheckPanicked
                })?,
            None => true,
        };
        Ok((revision, available))
    }

    pub(crate) fn commit_availability(
        &self,
        revision: u64,
        available: bool,
    ) -> Result<(), super::ServiceUpdateError> {
        let mut cell = self.value.lock().expect("service value");
        if cell.revision != revision {
            return Err(super::ServiceUpdateError::StaleChange);
        }
        if self.consumer_check.is_some() {
            cell.check_revision = cell
                .check_revision
                .checked_add(1)
                .expect("check revision exhausted");
        }
        if self.available.swap(available, Ordering::AcqRel) != available {
            self.availability_revision
                .try_update(Ordering::AcqRel, Ordering::Acquire, |revision| {
                    revision.checked_add(1)
                })
                .expect("availability revision exhausted");
        }
        Ok(())
    }

    pub(crate) fn value<S: Service>(&self) -> Result<Arc<S>, ServiceLookupError> {
        let value = self
            .value
            .lock()
            .expect("service value")
            .value
            .clone()
            .ok_or(ServiceLookupError::Missing { name: S::NAME })?;
        value
            .downcast()
            .map_err(|_| ServiceLookupError::TypeConflict {
                name: S::NAME,
                expected: std::any::type_name::<S>(),
                actual: self.declaration.rust_type,
            })
    }
}

#[derive(Default)]
pub(crate) struct ServiceStore {
    declarations: HashMap<&'static str, Declaration>,
    visible: HashMap<ServiceKey, Publication>,
    staged: HashMap<ServiceKey, Publication>,
    next_occurrence: ServiceOccurrence,
    dependencies: DependencyIndex,
    #[cfg(feature = "loader")]
    changes: DependencyIndex,
    declarations_by_owner: Arc<Mutex<BTreeMap<crate::FiberId, Vec<BoundDependency>>>>,
}

impl ServiceStore {
    pub(crate) fn inventory(
        &self,
        visibility: super::ServiceVisibility,
        runtime_id: u64,
    ) -> Vec<super::ServiceInfo> {
        let mut rows = Vec::new();
        for (published, entries) in [(true, &self.visible), (false, &self.staged)] {
            if !published && visibility == super::ServiceVisibility::Published {
                continue;
            }
            for entry in entries.values() {
                let change = entry.change(true);
                rows.push(super::ServiceInfo {
                    name: change.name,
                    rust_type: entry.declaration.rust_type,
                    kind: entry.declaration.category,
                    realm: change.realm,
                    provider: change.provider,
                    published,
                    available: change.available,
                    declaration: entry.declaration,
                    key: entry.key,
                    value: change.value,
                    runtime_id,
                });
            }
        }
        rows.sort_by_key(|entry| (entry.name, entry.key.realm, entry.provider));
        rows
    }
    pub(crate) fn capture(
        &self,
        owner: crate::FiberId,
        dependencies: &[BoundDependency],
        expected: &[DependencyTarget],
    ) -> ServiceBindings {
        let selected = dependencies
            .iter()
            .filter_map(|dependency| {
                let target = expected
                    .iter()
                    .find(|target| &target.dependency == dependency)?;
                if !target.accepted {
                    return None;
                }
                self.visible
                    .get(&dependency.key)
                    .filter(|publication| {
                        publication.available()
                            && publication.declaration == dependency.declaration
                            && Some(publication.occurrence) == target.occurrence
                    })
                    .cloned()
            })
            .collect();
        ServiceBindings::new(
            owner,
            dependencies.to_vec(),
            selected,
            self.declarations_by_owner.clone(),
        )
    }
    pub(crate) fn candidate<S: Service>(&mut self, key: ServiceKey, value: Arc<S>) -> Publication {
        self.candidate_optional(key, Some(value))
    }

    pub(crate) fn candidate_optional<S: Service>(
        &mut self,
        key: ServiceKey,
        value: Option<Arc<S>>,
    ) -> Publication {
        self.next_occurrence = self
            .next_occurrence
            .checked_add(1)
            .expect("service publication identity exhausted");
        Publication {
            key,
            occurrence: self.next_occurrence,
            declaration: Declaration::of::<S>(),
            value: Arc::new(Mutex::new(ServiceCell {
                revision: 0,
                check_revision: 0,
                value: value.map(|value| value as ServiceValue),
            })),
            check: None,
            consumer_check: None,
            available: Arc::new(AtomicBool::new(true)),
            availability_revision: Arc::new(AtomicU64::new(0)),
            owner: None,
            readers: Arc::default(),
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
                .or_else(|| {
                    self.staged
                        .values()
                        .find(|entry| entry.declaration.name == declaration.name)
                        .map(|entry| entry.declaration)
                })
                .unwrap_or_else(|| *names.entry(declaration.name).or_insert(declaration));
            if declaration.kind != first.kind {
                return Err(ServicePublishError::TypeConflict {
                    name: declaration.name,
                    expected: declaration.rust_type,
                    actual: first.rust_type,
                });
            }
            if !positions.insert(candidate.key)
                || self.visible.contains_key(&candidate.key)
                || self
                    .staged
                    .get(&candidate.key)
                    .is_some_and(|entry| entry.occurrence != candidate.occurrence)
            {
                return Err(ServicePublishError::Duplicate {
                    name: declaration.name,
                });
            }
        }
        self.validate_dependency_graph(candidates)?;
        Ok(())
    }

    fn validate_dependency_graph(
        &self,
        candidates: &[Publication],
    ) -> Result<(), ServicePublishError> {
        let providers: HashMap<_, _> = self
            .visible
            .values()
            .chain(candidates)
            .filter_map(|publication| {
                publication
                    .owner
                    .map(|owner| (publication.key, (owner, publication.declaration)))
            })
            .collect();
        let declarations = self
            .declarations_by_owner
            .lock()
            .expect("service dependency declarations");
        let graph: BTreeMap<_, Vec<_>> = declarations
            .iter()
            .map(|(owner, dependencies)| {
                (
                    *owner,
                    dependencies
                        .iter()
                        .filter_map(|dependency| {
                            providers
                                .get(&dependency.key)
                                .filter(|(_, declaration)| *declaration == dependency.declaration)
                                .map(|(provider, _)| *provider)
                        })
                        .collect(),
                )
            })
            .collect();
        for root in graph.keys() {
            let mut pending = graph.get(root).cloned().unwrap_or_default();
            let mut visited = BTreeSet::new();
            while let Some(node) = pending.pop() {
                if node == *root {
                    return Err(ServicePublishError::DependencyCycle);
                }
                if visited.insert(node) {
                    pending.extend(graph.get(&node).into_iter().flatten().copied());
                }
            }
        }
        Ok(())
    }

    /// 调用者在同一个目录锁区间完成整批预检与提交。
    pub(crate) fn publish_batch(&mut self, candidates: &[Publication]) {
        debug_assert!(self.validate_batch(candidates).is_ok());
        for candidate in candidates {
            // Promotion preserves the same occurrence and its lease admission.
            if self
                .staged
                .get(&candidate.key)
                .is_some_and(|entry| entry.occurrence == candidate.occurrence)
            {
                self.staged.remove(&candidate.key);
            }
            self.declarations
                .entry(candidate.declaration.name)
                .or_insert(candidate.declaration);
            self.visible.insert(candidate.key, candidate.clone());
        }
    }

    pub(crate) fn stage(&mut self, candidate: &Publication) -> Result<(), ServicePublishError> {
        self.validate_batch(std::slice::from_ref(candidate))?;
        self.staged.insert(candidate.key, candidate.clone());
        Ok(())
    }

    pub(crate) fn unstage(
        &mut self,
        key: ServiceKey,
        occurrence: ServiceOccurrence,
    ) -> Option<Publication> {
        if self
            .staged
            .get(&key)
            .is_some_and(|entry| entry.occurrence == occurrence)
        {
            let removed = self.staged.remove(&key);
            if let Some(publication) = &removed {
                publication.readers.close();
            }
            removed
        } else {
            None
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
            let removed = self.visible.remove(&key);
            if let Some(publication) = &removed {
                publication.readers.close();
            }
            removed
        } else {
            None
        }
    }

    pub(crate) fn lookup<S: Service>(&self, key: ServiceKey) -> Result<Arc<S>, ServiceLookupError> {
        self.peek(key, true)
    }

    pub(crate) fn peek<S: Service>(
        &self,
        key: ServiceKey,
        strict: bool,
    ) -> Result<Arc<S>, ServiceLookupError> {
        self.publication::<S>(key, strict)?.value::<S>()
    }
    pub(crate) fn publication<S: Service>(
        &self,
        key: ServiceKey,
        strict: bool,
    ) -> Result<Publication, ServiceLookupError> {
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
            .or_else(|| (!strict).then(|| self.staged.get(&key)).flatten())
            .ok_or(ServiceLookupError::Missing { name: key.name })?;
        if publication.declaration.kind != expected.kind {
            return Err(ServiceLookupError::TypeConflict {
                name: key.name,
                expected: expected.rust_type,
                actual: publication.declaration.rust_type,
            });
        }
        Ok(publication.clone())
    }

    pub(crate) fn resolve(&self, dependencies: &[BoundDependency]) -> Vec<DependencyTarget> {
        dependencies
            .iter()
            .map(|dependency| {
                let occurrence = self
                    .visible
                    .get(&dependency.key)
                    .filter(|publication| {
                        publication.available() && publication.declaration == dependency.declaration
                    })
                    .map(|publication| publication.occurrence);
                DependencyTarget {
                    dependency: dependency.clone(),
                    occurrence,
                    accepted: occurrence.is_some(),
                    check_revision: occurrence
                        .and_then(|_| self.visible[&dependency.key].check_revision()),
                    availability_revision: self
                        .visible
                        .get(&dependency.key)
                        .map_or(0, |publication| {
                            publication.availability_revision.load(Ordering::Acquire)
                        }),
                }
            })
            .collect()
    }

    /// Capture callbacks while locked; the caller invokes them after releasing the catalog.
    pub(crate) fn consumer_checks(
        &self,
        targets: &[DependencyTarget],
    ) -> Vec<(usize, Publication)> {
        targets
            .iter()
            .enumerate()
            .filter_map(|(index, target)| {
                target.check_revision?;
                Some((index, self.visible[&target.dependency.key].clone()))
            })
            .collect()
    }

    /// Compare callback evidence without running application code under framework locks.
    pub(crate) fn matches(
        &self,
        dependencies: &[BoundDependency],
        expected: &[DependencyTarget],
    ) -> bool {
        let current = self.resolve(dependencies);
        current.len() == expected.len()
            && current.iter().zip(expected).all(|(now, old)| {
                now.dependency == old.dependency
                    && now.occurrence == old.occurrence
                    && now.availability_revision == old.availability_revision
                    && now.check_revision == old.check_revision
            })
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

    #[cfg(feature = "loader")]
    pub(crate) fn subscribe_changes(
        &mut self,
        dependencies: &[BoundDependency],
    ) -> DependencyWatch {
        self.changes.subscribe(dependencies)
    }

    #[cfg(feature = "loader")]
    pub(crate) fn unsubscribe_changes(&mut self, watch: &DependencyWatch) {
        self.changes.unsubscribe(watch);
    }

    #[cfg(feature = "loader")]
    pub(crate) fn change_notifications(
        &mut self,
        keys: impl IntoIterator<Item = ServiceKey>,
    ) -> DependencyNotifications {
        self.changes.notifications(keys)
    }
}
