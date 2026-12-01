//! Serialized mutations; no framework lock is held while plugin code runs.
use super::*;
mod groups;

struct Discard<T>(Option<T>);
impl<T> Discard<T> {
    fn take(&mut self) -> T {
        self.0.take().expect("owned candidate")
    }
}
impl<T> Drop for Discard<T> {
    fn drop(&mut self) {
        let value = self.0.take();
        let _ = panic_boundary::run(|| drop(value));
    }
}

struct Record {
    access: Access,
    start: Start,
    pending: Option<(u64, PluginPayload)>,
    revisions: Arc<AtomicU64>,
    scope_dirty: bool,
}
impl Record {
    fn changed(&mut self) {
        self.access.revision = next_revision(&self.revisions);
    }
    async fn settle(&mut self) -> Result<(), LiveLoaderError> {
        if self.access.needs_refresh {
            let fiber = self
                .access
                .fiber
                .as_ref()
                .expect("uncertain native operation retains its fiber");
            let settled = fiber.settle().await?;
            if let Some((base, payload)) = &self.pending
                && settled.config_revision > *base
            {
                self.access.payload = payload.clone();
            }
            let pending = self.pending.take();
            let _ = panic_boundary::run(|| drop(pending));
            self.access.needs_refresh = false;
        }
        Ok(())
    }
    async fn stop(&mut self) -> Result<Option<DisposeReport>, LiveLoaderError> {
        self.settle().await?;
        let report = match &self.access.fiber {
            Some(fiber) => match fiber.dispose().await {
                Ok(report) => Some(report),
                Err(error) => {
                    self.access.needs_refresh = true;
                    self.changed();
                    return Err(LiveLoaderError::OutcomeUnknown(error));
                }
            },
            None => None,
        };
        self.access.fiber = None;
        self.changed();
        Ok(report)
    }
}
pub(super) struct Worker {
    parent: PluginRunContext,
    entries: BTreeMap<Arc<str>, Record>,
    shared: Arc<Shared>,
    tree: tree::Tree,
}
impl Worker {
    pub(super) fn new(parent: PluginRunContext, shared: Arc<Shared>) -> Self {
        Self {
            tree: tree::Tree::new(parent.context().clone(), shared.revisions.clone()),
            parent,
            entries: BTreeMap::new(),
            shared,
        }
    }
    fn publish(&self) {
        let entries = self
            .entries
            .iter()
            .map(|(key, record)| (key.clone(), Arc::new(record.access.clone())))
            .collect();
        let next = Catalog {
            entries,
            groups: self.group_snapshots(),
            group_contexts: self.group_contexts(),
            roots: self.tree.roots.clone(),
        };
        let old = std::mem::replace(&mut *self.shared.catalog.write().unwrap(), next);
        // Drop each last snapshot separately. Unwinding one destructor through
        // a collection that contains another panicking destructor would abort.
        for (_, access) in old.entries {
            let _ = panic_boundary::run(|| drop(access));
        }
    }
    fn publish_entry(&self, key: &str) {
        let next = self
            .entries
            .get(key)
            .map(|record| Arc::new(record.access.clone()));
        let (old, contexts) = {
            let mut catalog = self.shared.catalog.write().unwrap();
            catalog.groups = self.group_snapshots();
            catalog.roots = self.tree.roots.clone();
            let contexts = std::mem::replace(&mut catalog.group_contexts, self.group_contexts());
            let old = match next {
                Some(access) => catalog.entries.insert(access.key.clone(), access),
                None => catalog.entries.remove(key),
            };
            (old, contexts)
        };
        let _ = panic_boundary::run(|| drop(old));
        drop(contexts);
    }
    fn record(&mut self, key: &str, revision: u64) -> Result<&mut Record, LiveLoaderError> {
        let record = self
            .entries
            .get_mut(key)
            .ok_or_else(|| LiveLoaderError::Missing(key.into()))?;
        check_revision(record.access.revision, revision)?;
        Ok(record)
    }
    async fn insert(
        &mut self,
        metadata: Option<Arc<EntryMetadata>>,
        location: LiveLocation,
        key: Arc<str>,
        payload: PluginPayload,
        start: Start,
        enabled: bool,
    ) -> Result<LiveEntrySnapshot, LiveLoaderError> {
        let mut payload = Discard(Some(payload));
        if key.trim().is_empty() {
            return Err(LiveLoaderError::InvalidKey);
        }
        if self.entries.contains_key(&key) || self.tree.groups.contains_key(&key) {
            return Err(LiveLoaderError::Duplicate(key));
        }
        if metadata.as_ref().is_some_and(|metadata| {
            metadata.options.id() != key.as_ref()
                || !matches!(metadata.options, super::super::ConfigNode::Plugin { .. })
        }) {
            return Err(LiveLoaderError::InvalidEntryMetadata);
        }
        let entry = LoaderEntry::new(&self.shared, key.clone(), &self.parent, metadata);
        let blocked_by_group = !self.tree.enabled(location.parent.as_deref())?;
        let parent = self
            .parent
            .with_context(entry.context(self.tree.context(location.parent.as_deref())?));
        let fiber = if enabled && !blocked_by_group {
            Some(start(payload.0.as_ref().unwrap().clone(), parent).await?)
        } else {
            None
        };
        let access = Access {
            entry,
            key: key.clone(),
            revision: next_revision(&self.shared.revisions),
            payload: payload.take(),
            enabled,
            parent: location.parent.clone(),
            blocked_by_group,
            fiber,
            needs_refresh: false,
        };
        let snapshot = access.snapshot();
        self.tree
            .insert_node(LiveNode::Entry(key.clone()), &location);
        self.entries.insert(
            key,
            Record {
                access,
                start,
                pending: None,
                revisions: self.shared.revisions.clone(),
                scope_dirty: false,
            },
        );
        Ok(snapshot)
    }
    async fn enable(
        &mut self,
        key: &str,
        revision: u64,
    ) -> Result<LiveEntrySnapshot, LiveLoaderError> {
        let record = self.record(key, revision)?;
        if !record.access.enabled {
            record.access.enabled = true;
            record.changed();
        }
        let result = self.reconcile(&[key.into()], false).await.pop().unwrap();
        match result.error {
            Some(error) => Err(error),
            None => Ok(result.entry),
        }
    }
    async fn restart(
        &mut self,
        key: &str,
        revision: u64,
    ) -> Result<LiveEntrySnapshot, LiveLoaderError> {
        let location = self
            .entries
            .get(key)
            .ok_or_else(|| LiveLoaderError::Missing(key.into()))?
            .access
            .parent
            .clone();
        let parent = self
            .parent
            .with_context(self.tree.context(location.as_deref())?.clone());
        let record = self.record(key, revision)?;
        let parent = parent.with_context(record.access.entry.context(parent.context()));
        record.settle().await?;
        if record.scope_dirty {
            let mut result = self.reconcile(&[Arc::from(key)], true).await;
            let result = result.pop().unwrap();
            return match result.error {
                Some(error) => Err(error),
                None => Ok(result.entry),
            };
        }
        if !record.access.enabled || record.access.blocked_by_group {
            return Ok(record.access.snapshot());
        }
        match &record.access.fiber {
            Some(fiber) if fiber.state().state != FiberState::Disposed => {
                if let Err(error) = fiber.restart().await {
                    record.access.needs_refresh = true;
                    record.changed();
                    return Err(LiveLoaderError::OutcomeUnknown(error));
                }
            }
            Some(_) => {
                record.access.fiber =
                    Some((record.start)(record.access.payload.clone(), parent).await?);
            }
            None => return Ok(record.access.snapshot()),
        }
        record.changed();
        Ok(record.access.snapshot())
    }
    async fn update(
        &mut self,
        key: &str,
        revision: u64,
        payload: PluginPayload,
        change: Option<Change>,
        native_revision: Option<u64>,
    ) -> Result<LiveUpdateOutcome, LiveLoaderError> {
        let mut payload = Discard(Some(payload));
        let record = match self.record(key, revision) {
            Ok(record) => record,
            Err(error) => {
                let _ = panic_boundary::run(|| drop(change));
                return Err(error);
            }
        };
        if let Err(error) = record.settle().await {
            let _ = panic_boundary::run(|| drop(change));
            return Err(error);
        }
        let update = match (change, record.access.fiber.clone()) {
            (Some(change), Some(fiber)) => match change(fiber).await {
                Ok(outcome) => {
                    if matches!(outcome, UpdateOutcome::Committed(_)) {
                        record.access.payload = payload.take();
                        record.changed();
                    }
                    Some(outcome)
                }
                Err(error) => {
                    match &error {
                        UpdateError::AfterCommit { .. } => {
                            record.access.payload = payload.take();
                            record.changed();
                        }
                        UpdateError::OutcomeUnknown(_) => {
                            record.pending = Some((
                                native_revision.expect("running update revision"),
                                payload.take(),
                            ));
                            record.access.needs_refresh = true;
                            record.changed();
                        }
                        UpdateError::NotCommitted(_) => {}
                    }
                    return Err(error.into());
                }
            },
            (None, None) => {
                record.access.payload = payload.take();
                record.changed();
                None
            }
            _ => return Err(LiveLoaderError::Uncertain),
        };
        Ok(LiveUpdateOutcome {
            entry: record.access.snapshot(),
            update,
        })
    }
    async fn close(&mut self) -> Vec<Result<DisposeReport, LifecycleError>> {
        self.shared.closing.store(true, Ordering::Release);
        for record in self.entries.values() {
            if let Some(fiber) = &record.access.fiber {
                fiber.request_dispose();
            }
        }
        let mut reports = Vec::new();
        while let Some((_, record)) = self.entries.pop_first() {
            if let Some(fiber) = &record.access.fiber {
                reports.push(fiber.dispose().await);
            }
            let _ = panic_boundary::run(|| drop(record));
        }
        self.tree.clear();
        reports
    }
    pub(super) async fn run(mut self, mut receive: mpsc::UnboundedReceiver<Command>) {
        let node = self.shared.node();
        crate::execution::in_node(node, async {
            while let Some(command) = receive.recv().await {
                if self.parent.is_closing() && !matches!(command, Command::Close { .. }) {
                    reject(command);
                    continue;
                }
                match command {
                    Command::Insert {
                        metadata,
                        location,
                        key,
                        payload,
                        start,
                        enabled,
                        reply,
                    } => {
                        let result = self
                            .insert(metadata, location, key.clone(), payload, start, enabled)
                            .await;
                        self.publish_entry(&key);
                        deliver(reply, result);
                    }
                    Command::Enable {
                        key,
                        revision,
                        reply,
                    } => {
                        let result = self.enable(&key, revision).await;
                        self.publish_entry(&key);
                        deliver(reply, result);
                    }
                    Command::Restart {
                        key,
                        revision,
                        reply,
                    } => {
                        let result = self.restart(&key, revision).await;
                        self.publish_entry(&key);
                        deliver(reply, result);
                    }
                    Command::Disable {
                        key,
                        revision,
                        reply,
                    } => {
                        let result = async {
                            let record = self.record(&key, revision)?;
                            let cleanup = record.stop().await?;
                            record.access.enabled = false;
                            Ok(LiveStopOutcome {
                                entry: record.access.snapshot(),
                                cleanup,
                            })
                        }
                        .await;
                        self.publish_entry(&key);
                        deliver(reply, result);
                    }
                    Command::Remove {
                        key,
                        revision,
                        reply,
                    } => {
                        let result = async {
                            let cleanup = self.record(&key, revision)?.stop().await?;
                            let parent = self.entries[&key].access.parent.clone();
                            self.tree.unlink(&key, parent.as_deref());
                            let removed = self.entries.remove(&key);
                            let _ = panic_boundary::run(|| drop(removed));
                            Ok(cleanup)
                        }
                        .await;
                        self.publish_entry(&key);
                        deliver(reply, result);
                    }
                    Command::Refresh { key, reply } => {
                        let result = async {
                            let record = self
                                .entries
                                .get_mut(&key)
                                .ok_or_else(|| LiveLoaderError::Missing(key.clone()))?;
                            record.settle().await?;
                            if record.scope_dirty {
                                let result = self
                                    .reconcile(std::slice::from_ref(&key), true)
                                    .await
                                    .pop()
                                    .unwrap();
                                return match result.error {
                                    Some(error) => Err(error),
                                    None => Ok(result.entry),
                                };
                            }
                            Ok(record.access.snapshot())
                        }
                        .await;
                        self.publish_entry(&key);
                        deliver(reply, result);
                    }
                    Command::Settle { reply } => {
                        let result = async {
                            for record in self.entries.values_mut() {
                                record.settle().await?;
                                if let Some(fiber) = &record.access.fiber {
                                    fiber.settle().await?;
                                }
                            }
                            Ok(self
                                .entries
                                .values()
                                .map(|record| record.access.snapshot())
                                .collect())
                        }
                        .await;
                        self.publish();
                        deliver(reply, result);
                    }
                    Command::CreateGroup {
                        key,
                        location,
                        spec,
                        reply,
                    } => {
                        let result = if self.entries.contains_key(&key) {
                            Err(LiveLoaderError::Duplicate(key))
                        } else {
                            self.tree.create(key, location, spec)
                        };
                        self.publish();
                        deliver(reply, result);
                    }
                    Command::Group {
                        key,
                        revision,
                        action,
                        reply,
                    } => {
                        let result = self.change_group(&key, revision, action).await;
                        self.publish();
                        deliver(reply, result);
                    }
                    Command::MoveEntry {
                        key,
                        revision,
                        location,
                        reply,
                    } => {
                        let result = self.move_entry(&key, revision, location).await;
                        self.publish();
                        deliver(reply, result);
                    }
                    Command::Update {
                        key,
                        revision,
                        payload,
                        change,
                        native_revision,
                        reply,
                    } => {
                        let result = self
                            .update(&key, revision, payload, change, native_revision)
                            .await;
                        self.publish_entry(&key);
                        deliver(reply, result);
                    }
                    Command::Close { reply } => {
                        let reports = self.close().await;
                        self.publish();
                        self.shared.terminated.store(true, Ordering::Release);
                        deliver(reply, Ok(reports));
                        break;
                    }
                }
            }
            receive.close();
            while let Ok(command) = receive.try_recv() {
                reject(command);
            }
        })
        .await;
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.shared.closing.store(true, Ordering::Release);
        self.shared.terminated.store(true, Ordering::Release);
        for record in self.entries.values() {
            if let Some(fiber) = &record.access.fiber {
                fiber.request_dispose();
            }
        }
        while let Some((_, record)) = self.entries.pop_first() {
            let _ = panic_boundary::run(|| drop(record));
        }
        self.tree.clear();
        self.publish();
    }
}
