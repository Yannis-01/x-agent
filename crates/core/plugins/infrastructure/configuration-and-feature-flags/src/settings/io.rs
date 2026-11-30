use super::{Disk, FileLayer, Record, SettingsEngine, blocking};
use core_contracts::settings::*;
use core_services::base::settings_events::{ChangeOrigin, ChangeTarget, SettingsChange};
use std::{sync::Arc, time::Duration};

pub(super) const LOCK_TIMEOUT: Duration = Duration::from_secs(5);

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
            if !state.reload.contains(&key.0)
                && state.prepared.get(&key) == Some(&state.catalog_epoch)
            {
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
            if state.prepared.get(&key) == Some(&state.catalog_epoch) {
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
            let mut migration = accepted.as_ref().and_then(|r| r.diagnostic.clone());
            let mut committed = None;
            let disk = if let Some(writable) = file
                .writable
                .filter(|_| file.can_write() && file.target.path().exists())
            {
                match file.target.lock(writable, LOCK_TIMEOUT) {
                    Ok(mut locked) => {
                        let original = locked.document().cloned();
                        let mut disk = Disk::from_document(original.clone())?;
                        if let Some(old) = accepted.as_ref()
                            && old.disk != disk
                        {
                            // A rule change must not silently accept an unreviewed external edit.
                            engine.state().prepared.insert(key, epoch);
                            return Ok(());
                        }
                        if let Some(original) = original {
                            match catalog.migrate(file.source, &original) {
                                Ok(draft) if draft != original => {
                                    let raw = Arc::new(draft.clone());
                                    match locked.commit(draft) {
                                        Ok(result) => {
                                            disk = Disk::Present(raw, result.hash);
                                            if result.changed {
                                                committed = Some(ChangeOrigin::InternalWrite);
                                            }
                                        }
                                        Err(error) => return Err(error),
                                    }
                                }
                                Ok(_) => (),
                                Err(err) => migration = Some(err.to_string()),
                            }
                        }
                        if committed.is_some()
                            && writable == WritableSource::Local
                            && let Some(root) = &file.project_root
                            && super::storage::ensure_gitignore(root).is_err()
                        {
                            migration = Some(
                                "settings were migrated but .gitignore could not be updated".into(),
                            );
                        }
                        engine.publish(
                            &file,
                            Record {
                                disk,
                                diagnostic: migration,
                            },
                            committed,
                        );
                        engine.state().prepared.insert(key, epoch);
                        return Ok(());
                    }
                    Err(SettingsError::SourceSyntax(message)) => accepted
                        .as_ref()
                        .map(|r| r.disk.clone())
                        .unwrap_or(Disk::Invalid(message)),
                    Err(error @ SettingsError::LockTimeout { .. }) => return Err(error),
                    Err(err) => {
                        migration = Some(err.to_string());
                        accepted
                            .as_ref()
                            .map(|r| r.disk.clone())
                            .unwrap_or_else(|| read_disk(&file))
                    }
                }
            } else if let Some(old) = accepted {
                old.disk.clone()
            } else {
                read_disk(&file)
            };
            engine.publish(
                &file,
                Record {
                    disk,
                    diagnostic: migration,
                },
                None,
            );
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
        state.records.insert(path.to_owned(), Arc::new(record));
        state
            .snapshots
            .retain(|_, entry| !entry.records.contains_key(path));
        state.observed.remove(path);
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
