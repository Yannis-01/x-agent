use super::{
    Disk, FileLayer, Record, SettingsEngine, blocking, catalog::FieldCatalog, external::same_disk,
    storage::LockedFile,
};
use core_contracts::settings::*;
use core_services::base::settings_events::{ChangeOrigin, ChangeTarget, SettingsChange};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

pub(super) const LOCK_TIMEOUT: Duration = Duration::from_secs(5);
const MIGRATION_RETRY_DELAY: Duration = Duration::from_secs(1);

impl Record {
    fn layer_baseline(disk: Disk, previous: Option<&Record>) -> Self {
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
}

fn migrate_locked(
    catalog: &FieldCatalog,
    source: ConfigSource,
    lock: &mut LockedFile,
    previous: Option<&Record>,
) -> Result<(Record, Option<ChangeOrigin>), SettingsError> {
    let disk = Disk::from_document(lock.document().cloned())?;
    if let Some(old) = previous
        && !same_disk(&old.disk, &disk)
    {
        // A migration retry must not accept a concurrent editor's change before hook review.
        return Ok((old.awaiting_external_review(), None));
    }
    let mut record = Record::layer_baseline(disk, previous);
    let Some(original) = lock.document() else {
        return Ok((record, None));
    };
    let draft = match catalog.migrate(source, original) {
        Ok(draft) if &draft != original => draft,
        Ok(_) => return Ok((record, None)),
        Err(error) => {
            record.diagnostic = Some(error.to_string());
            return Ok((record, None));
        }
    };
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
    Ok((
        record,
        result.changed.then_some(ChangeOrigin::InternalWrite),
    ))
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
            let previous = accepted.as_deref();
            let baseline = || {
                Record::layer_baseline(
                    previous
                        .map(|r| r.disk.clone())
                        .unwrap_or_else(|| read_disk(&file)),
                    previous,
                )
            };
            // Retrying a deferred migration must not make an already readable layer wait
            // for another writer. The first load still waits for an in-progress commit.
            let timeout = if previous.is_some_and(|r| r.migration_retry.is_some()) {
                Duration::ZERO
            } else {
                LOCK_TIMEOUT
            };
            let mut lock = file
                .writable
                .filter(|_| file.can_write() && file.target.path().exists())
                .map(|writable| file.target.lock(writable, timeout));
            let (mut record, origin) = match &mut lock {
                Some(Ok(locked)) => migrate_locked(&catalog, file.source, locked, previous)?,
                Some(Err(SettingsError::SourceSyntax(message))) => {
                    let record = previous
                        .map(Record::awaiting_external_review)
                        .unwrap_or_else(|| {
                            Record::layer_baseline(Disk::Invalid(message.clone()), None)
                        });
                    (record, None)
                }
                Some(Err(error)) => {
                    let mut record = baseline();
                    record.defer_migration(error.to_string());
                    (record, None)
                }
                None => {
                    let mut record = baseline();
                    if file.writable.is_some()
                        && let Disk::Present(raw, _) = &record.disk
                        && catalog
                            .migrate(file.source, raw)
                            .is_ok_and(|draft| &draft != raw.as_ref())
                    {
                        record.defer_migration(
                            "settings migration deferred because the file is read-only".into(),
                        );
                    }
                    (record, None)
                }
            };
            if origin.is_some()
                && file.writable == Some(WritableSource::Local)
                && let Some(root) = &file.project_root
                && super::storage::ensure_gitignore(root).is_err()
            {
                record.diagnostic =
                    Some("settings were migrated but .gitignore could not be updated".into());
            }
            engine.publish(&file, record, origin);
            engine.state().prepared.insert(key, epoch);
            Ok(())
        })
        .await
    }

    pub(super) fn publish(&self, file: &FileLayer, record: Record, origin: Option<ChangeOrigin>) {
        let path = file.target.path();
        let mut state = self.state();
        if state.records.get(path).is_some_and(|old| **old == record) {
            return;
        }
        if state
            .records
            .get(path)
            .is_none_or(|old| !same_disk(&old.disk, &record.disk))
        {
            // A diagnostic or migration retry deadline can change while an editor's
            // candidate is being reviewed. Keep that observation alive.
            state.observed.remove(path);
        }
        state.records.insert(path.to_owned(), Arc::new(record));
        state
            .snapshots
            .retain(|_, entry| !entry.records.contains_key(path));
        if let Some(origin) = origin {
            let change = SettingsChange {
                target: ChangeTarget::SettingsLayer(file.source),
                path: path.to_owned(),
                project_root: file.project_root.clone(),
                origin,
            };
            state
                .listeners
                .retain(|listener| listener.send(change.clone()).is_ok());
        }
    }

    pub(super) async fn write_scoped(
        &self,
        owner: Option<String>,
        workspace: &WorkspaceHandle,
        change: WriteFields,
    ) -> Result<WriteResult, SettingsError> {
        let file = self.target(workspace, change.source)?;
        self.ensure_loaded(&file).await?;
        self.commit_file(file, owner, change).await
    }
    pub(super) async fn commit_file(
        &self,
        file: FileLayer,
        owner: Option<String>,
        change: WriteFields,
    ) -> Result<WriteResult, SettingsError> {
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
                    state
                        .records
                        .get(file.target.path())
                        .and_then(|r| r.disk.writable_hash()),
                )
            };
            if accepted.as_ref() != Some(&change.hash) {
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
                engine.publish(
                    &file,
                    Record {
                        disk: Disk::Present(raw, updated.hash),
                        diagnostic: None,
                        migration_retry: None,
                    },
                    Some(ChangeOrigin::InternalWrite),
                );
            }
            drop(lock);
            if change.source == WritableSource::Local
                && file.target.path().is_file()
                && let Some(root) = &file.project_root
            {
                super::storage::ensure_gitignore(root).map_err(|_| SettingsError::PostCommit {
                    source: change.source,
                    stage: "gitignore".into(),
                    hash: updated.hash,
                })?;
            }
            Ok(updated)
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
