use super::{
    Disk, FileLayer, Record, SettingsEngine, blocking, catalog::FieldCatalog, external::same_disk,
    storage::LockedFile,
};
use configuration_and_feature_flags_contracts::services::settings_events::{
    ChangeOrigin, ChangeTarget, SettingsChange,
};
use configuration_and_feature_flags_contracts::settings::*;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

pub(super) const LOCK_TIMEOUT: Duration = Duration::from_secs(5);
const MIGRATION_RETRY_DELAY: Duration = Duration::from_secs(1);

impl Record {
    pub(super) fn layer_baseline(disk: Disk, previous: Option<&Record>) -> Self {
        Self {
            disk,
            diagnostic: previous
                .filter(|r| r.migration_retry.is_none())
                .and_then(|r| r.diagnostic.clone()),
            migration_retry: None,
        }
    }

    fn awaiting_external_review(&self) -> Self {
        let mut record = self.clone();
        if record.migration_retry.is_some() {
            record.migration_retry = Some(Instant::now() + MIGRATION_RETRY_DELAY);
        }
        record
    }

    fn defer_migration(&mut self, message: String) {
        self.diagnostic = Some(message);
        self.migration_retry = Some(Instant::now() + MIGRATION_RETRY_DELAY);
    }

    fn migration_draft(
        &mut self,
        catalog: &FieldCatalog,
        source: ConfigSource,
    ) -> Option<Document> {
        let Disk::Present(original, _) = &self.disk else {
            return None;
        };
        match catalog.migrate(source, original) {
            Ok(draft) => (&draft != original.as_ref()).then_some(draft),
            Err(error) => {
                self.diagnostic = Some(error.to_string());
                None
            }
        }
    }
}

fn load_layer(
    file: &FileLayer,
    catalog: &FieldCatalog,
    previous: Option<&Record>,
) -> Result<(Record, Option<LockedFile>), SettingsError> {
    // Rebuilding the catalog may reinterpret an accepted layer. An external edit
    // must pass review before it can replace that baseline.
    let disk = previous
        .map(|r| r.disk.clone())
        .unwrap_or_else(|| read_disk(file));
    let mut record = Record::layer_baseline(disk, previous);
    let Some(source) = file.writable else {
        return Ok((record, None));
    };
    let Some(mut draft) = record.migration_draft(catalog, file.source) else {
        return Ok((record, None));
    };
    if !file.can_write() {
        record.defer_migration("settings migration deferred because the file is read-only".into());
        return Ok((record, None));
    }
    let timeout = if previous.is_some_and(|r| r.migration_retry.is_some()) {
        Duration::ZERO
    } else {
        LOCK_TIMEOUT
    };
    let mut lock = match file.target.lock(source, timeout) {
        Ok(lock) => lock,
        Err(SettingsError::SourceSyntax(message)) => {
            let record = previous
                .map(Record::awaiting_external_review)
                .unwrap_or_else(|| Record::layer_baseline(Disk::Invalid(message), None));
            return Ok((record, None));
        }
        Err(error) => {
            record.defer_migration(error.to_string());
            return Ok((record, None));
        }
    };
    // Another process may have saved the file after our read-only preview. On the
    // first load replan its migration; an already accepted layer needs hook review.
    if Some(*lock.hash()) != record.disk.writable_hash() {
        if let Some(old) = previous {
            return Ok((old.awaiting_external_review(), None));
        }
        record = Record::layer_baseline(Disk::from_document(lock.document().cloned())?, None);
        let Some(updated) = record.migration_draft(catalog, file.source) else {
            return Ok((record, None));
        };
        draft = updated;
    }
    let result = match lock.commit(draft) {
        Ok(result) => result,
        Err(error) => {
            record.defer_migration(error.to_string());
            return Ok((record, None));
        }
    };
    record.disk = Disk::Present(
        Arc::new(lock.document().expect("committed draft").clone()),
        result.hash,
    );
    Ok((record, result.changed.then_some(lock)))
}

impl FileLayer {
    pub(super) fn can_write(&self) -> bool {
        self.writable.is_some()
            && self
                .target
                .path()
                .ancestors()
                .find_map(|p| {
                    std::fs::metadata(p)
                        .ok()
                        .map(|m| !m.permissions().readonly() || (cfg!(windows) && m.is_dir()))
                })
                .unwrap_or(false)
    }
}

impl SettingsEngine {
    pub(super) async fn ensure_loaded(&self, file: &FileLayer) -> Result<(), SettingsError> {
        let key = (file.target.path().to_owned(), file.source);
        {
            let state = self.state();
            if !state.reload.contains(&key.0) && state.prepared_layer(&key) {
                return Ok(());
            }
        }
        let permit = self.gate(&key.0).lock_owned().await;
        let (catalog, epoch, accepted) = {
            let mut state = self.state();
            if state.reload.remove(&key.0) {
                state.records.remove(&key.0);
                state.prepared.retain(|(p, _), _| p != &key.0);
                state.observed.remove(&key.0);
            }
            if state.prepared_layer(&key) {
                return Ok(());
            }
            (
                state.catalog.clone(),
                state.catalog_epoch,
                state.records.get(&key.0).cloned(),
            )
        };
        let engine = self.clone();
        let file = file.clone();
        blocking(move || {
            let _permit = permit;
            let (mut record, migration_lock) = load_layer(&file, &catalog, accepted.as_deref())?;
            if migration_lock.is_some()
                && file.writable == Some(WritableSource::Local)
                && let Some(root) = &file.project_root
                && super::storage::ensure_local_gitignored(root, &file.target).is_err()
            {
                record.diagnostic =
                    Some("settings were migrated but .gitignore could not be updated".into());
            }
            let origin = migration_lock.as_ref().map(|_| ChangeOrigin::InternalWrite);
            {
                let mut state = engine.state();
                if state.references(file.target.path()) {
                    state.publish_layer(&file, record, origin);
                    state.prepared.insert(key, epoch);
                }
            }
            drop(migration_lock);
            Ok(())
        })
        .await
    }

    pub(super) fn publish(&self, file: &FileLayer, record: Record, origin: Option<ChangeOrigin>) {
        self.state().publish_layer(file, record, origin);
    }
}

impl super::State {
    pub(super) fn publish_layer(
        &mut self,
        file: &FileLayer,
        record: Record,
        origin: Option<ChangeOrigin>,
    ) {
        let path = file.target.path();
        if self.records.get(path).is_some_and(|old| **old == record) {
            return;
        }
        if self
            .records
            .get(path)
            .is_none_or(|old| !same_disk(&old.disk, &record.disk))
        {
            // A diagnostic or migration retry deadline can change while an editor's
            // candidate is being reviewed. Keep that observation alive.
            self.observed.remove(path);
        }
        self.records.insert(path.to_owned(), Arc::new(record));
        self.snapshots
            .retain(|_, entry| !entry.records.contains_key(path));
        if let Some(origin) = origin {
            let change = SettingsChange {
                target: ChangeTarget::SettingsLayer(file.source),
                path: path.to_owned(),
                project_root: file.project_root.clone(),
                origin,
            };
            self.listeners
                .retain(|listener| listener.send(change.clone()).is_ok());
        }
    }
}

impl SettingsEngine {
    pub(crate) async fn write_scoped(
        &self,
        owner: Option<String>,
        workspace: &WorkspaceHandle,
        change: WriteFields,
    ) -> Result<WriteResult, SettingsError> {
        let file = self.target(workspace, change.source)?;
        self.ensure_loaded(&file).await?;
        self.commit_file(file, owner, change)
            .await
            .map(|(result, _)| result)
    }
    pub(super) async fn commit_file(
        &self,
        file: FileLayer,
        owner: Option<String>,
        change: WriteFields,
    ) -> Result<(WriteResult, Arc<Document>), SettingsError> {
        let permit = self.gate(file.target.path()).lock_owned().await;
        let engine = self.clone();
        blocking(move || {
            let _permit = permit;
            let mut lock = file.target.lock(change.source, LOCK_TIMEOUT)?;
            lock.compare(&change.hash)?;
            let (catalog, accepted) = {
                let state = engine.state();
                (
                    state.catalog.clone(),
                    state.records.get(file.target.path()).cloned(),
                )
            };
            if accepted.as_ref().and_then(|r| r.disk.writable_hash()) != Some(change.hash) {
                return Err(SettingsError::SourceBusy(
                    "external settings change is awaiting review".into(),
                ));
            }
            let empty = Document::new();
            let draft = catalog.apply(
                change.source,
                lock.document().unwrap_or(&empty),
                &change.mutation,
                owner.as_deref(),
            )?;
            let raw = Arc::new(draft.clone());
            let updated = lock.commit(draft)?;
            if updated.changed {
                let deferred = accepted.as_deref().filter(|r| r.migration_retry.is_some());
                engine.publish(
                    &file,
                    Record {
                        disk: Disk::Present(raw.clone(), updated.hash),
                        diagnostic: deferred.and_then(|r| r.diagnostic.clone()),
                        migration_retry: deferred.and_then(|r| r.migration_retry),
                    },
                    Some(ChangeOrigin::InternalWrite),
                );
            }
            drop(lock);
            if change.source == WritableSource::Local
                && file.target.path().is_file()
                && let Some(root) = &file.project_root
            {
                super::storage::ensure_local_gitignored(root, &file.target).map_err(|_| {
                    SettingsError::PostCommit {
                        source: change.source,
                        stage: "gitignore".into(),
                        hash: updated.hash,
                    }
                })?;
            }
            Ok((updated, raw))
        })
        .await
    }

    pub(super) fn workspace_files(&self) -> Vec<FileLayer> {
        let s = self.state();
        let mut files = std::collections::BTreeMap::new();
        for file in s.files() {
            files
                .entry(file.target.path().to_owned())
                .or_insert_with(|| file.clone());
        }
        files.into_values().collect()
    }
}
pub(super) fn read_disk(file: &FileLayer) -> Disk {
    match file.target.read().and_then(Disk::from_document) {
        Ok(disk) => disk,
        Err(err) => Disk::Invalid(err.to_string()),
    }
}
