use super::{Disk, FileLayer, Record, SettingsEngine, blocking, canonical, external::same_disk};
use configuration_and_feature_flags_contracts::services::settings_events::{
    ChangeOrigin, ChangeTarget, SettingsChange,
};
use configuration_and_feature_flags_contracts::settings::*;
use std::{sync::Arc, time::Duration};

pub(super) const LOCK_TIMEOUT: Duration = Duration::from_secs(5);

/// Only the global settings adapter can supply unregistered user fields.
/// Keep its preflight catalog through both writes, including alias resolution.
pub(super) enum WriteScope {
    Registered(Option<String>),
    Global {
        catalog: Arc<super::FieldCatalog>,
        extensions: Document,
    },
}

impl Record {
    pub(super) fn layer_baseline(disk: Disk) -> Self {
        Self {
            disk,
            diagnostic: None,
        }
    }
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
        let path = file.target.path().to_owned();
        {
            let mut state = self.state();
            if state.reload.remove(&path) {
                state.records.remove(&path);
                state.observed.remove(&path);
            }
            if state.prepared_layer(&path) {
                return Ok(());
            }
        }
        let permit = self.gate(&path).lock_owned().await;
        let engine = self.clone();
        let file = file.clone();
        blocking(move || {
            let _permit = permit;
            {
                let mut state = engine.state();
                if state.reload.remove(file.target.path()) {
                    state.records.remove(file.target.path());
                    state.observed.remove(file.target.path());
                }
                if state.prepared_layer(file.target.path()) {
                    return Ok(());
                }
            }
            let record = Record::layer_baseline(read_disk(&file));
            let mut state = engine.state();
            if state.references(file.target.path()) {
                state.publish_layer(&file, record, None);
            }
            Ok(())
        })
        .await
    }

    pub(super) fn publish(&self, file: &FileLayer, record: Record, origin: Option<ChangeOrigin>) {
        self.state().publish_layer(file, record, origin);
    }
}

impl super::State {
    // Call under the layer gate after locking the physical file. A blind write may
    // merge another internal write, but must never admit an unreviewed disk edit.
    pub(super) fn check_settings_baseline(
        &self,
        file: &FileLayer,
        hash: LayerHash,
    ) -> Result<(), SettingsError> {
        let accepted = self.records.get(file.target.path());
        if accepted.and_then(|record| record.disk.writable_hash()) != Some(hash) {
            return Err(SettingsError::SourceBusy(
                "external settings change is awaiting review".into(),
            ));
        }
        Ok(())
    }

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
            self.observed.remove(path);
        }
        self.records.insert(path.to_owned(), Arc::new(record));
        self.snapshots
            .retain(|_, entry| !entry.records.contains_key(path));
        if let Some(origin) = origin {
            let target = match file.family {
                StorageFamily::Settings => ChangeTarget::SettingsLayer(file.source),
                StorageFamily::CacJson => ChangeTarget::GlobalStore,
            };
            let change = SettingsChange {
                target,
                path: path.to_owned(),
                project_root: file.project_root.clone(),
                origin,
            };
            self.listeners
                .retain(|listener| listener.send(change.clone()).is_ok());
            if origin == ChangeOrigin::ExternalChange && file.source == ConfigSource::User {
                self.global_committed();
            }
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
        let (settings, cac) = self.target_files(workspace, change.source)?;
        self.commit_layer_files(
            change.source,
            settings,
            cac,
            WriteScope::Registered(owner),
            change.mutation,
            Some(change.hash),
        )
        .await
    }

    pub(crate) async fn apply_mutation_scoped(
        &self,
        owner: Option<String>,
        workspace: &WorkspaceHandle,
        source: WritableSource,
        mutation: SettingsMutation,
    ) -> Result<WriteResult, SettingsError> {
        let (settings, cac) = self.target_files(workspace, source)?;
        self.commit_layer_files(
            source,
            settings,
            cac,
            WriteScope::Registered(owner),
            mutation,
            None,
        )
        .await
    }

    pub(super) async fn commit_layer_files(
        &self,
        source: WritableSource,
        settings: FileLayer,
        cac: Option<FileLayer>,
        scope: WriteScope,
        mutation: SettingsMutation,
        expected_hash: Option<LayerHash>,
    ) -> Result<WriteResult, SettingsError> {
        self.ensure_loaded(&settings).await?;
        if let Some(file) = &cac {
            if source == WritableSource::User {
                self.global_record(&file.target).await?;
            } else {
                self.ensure_loaded(file).await?;
            }
        }

        let (catalog, owner, extensions) = match scope {
            WriteScope::Registered(owner) => (self.state().catalog.clone(), owner, Document::new()),
            WriteScope::Global {
                catalog,
                extensions,
            } => (catalog, None, extensions),
        };
        let (mut settings_mut, cac_mut) = catalog.partition_mutation(&mutation)?;
        if !extensions.is_empty() && settings_mut.is_none() {
            settings_mut = Some(SettingsMutation::Patch(Document::new()));
        }
        if let Some(edit) = &cac_mut
            && cac.is_none()
        {
            catalog.apply(source, &Document::new(), edit, owner.as_deref())?;
            return Err(SettingsError::InvalidTarget(
                "target layer does not have a .cac.json file".into(),
            ));
        }

        // Serialize decisions about the combined hash, including writers touching opposite
        // halves of a layer. Keep the same settings -> cac order for gates and disk locks.
        let settings_gate = self.gate(settings.target.path()).lock_owned().await;
        let cac_gate = match &cac {
            Some(file) => Some(self.gate(file.target.path()).lock_owned().await),
            _ => None,
        };
        let write = LayerWrite {
            engine: self.clone(),
            source,
            settings,
            cac,
            catalog,
            owner,
            extensions,
            expected_hash,
        };
        blocking(move || {
            let _gates = (settings_gate, cac_gate);
            let result = write.commit(settings_mut.as_ref(), cac_mut.as_ref());
            // A single edit can change both files. Publish once while both gates
            // are still held, including a confirmed first write on PartialGlobal.
            if source == WritableSource::User {
                write.engine.state().global_committed();
            }
            result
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

/// All disk work for one mutation runs on the same blocking worker. Once the first
/// file is saved, dropping the caller cannot interrupt the second save or Git cleanup.
struct LayerWrite {
    engine: SettingsEngine,
    source: WritableSource,
    settings: FileLayer,
    cac: Option<FileLayer>,
    catalog: Arc<super::catalog::FieldCatalog>,
    owner: Option<String>,
    extensions: Document,
    expected_hash: Option<LayerHash>,
}

impl LayerWrite {
    fn check_baseline(
        &self,
        settings_hash: LayerHash,
        cac_document: Option<(&Document, LayerHash)>,
    ) -> Result<(), SettingsError> {
        let cac_hash = cac_document.map(|(_, hash)| hash);
        let current_hash = canonical::combined_layer_hash(settings_hash, cac_hash);
        if let Some(expected_hash) = self.expected_hash {
            if current_hash != expected_hash {
                return Err(SettingsError::LayerHashConflict {
                    source: self.source,
                    expected_hash,
                    current_hash,
                });
            }
        }

        let state = self.engine.state();
        if !self.extensions.is_empty() && !Arc::ptr_eq(&state.catalog, &self.catalog) {
            return Err(SettingsError::SourceBusy(
                "settings registrations changed during the edit".into(),
            ));
        }
        state.check_settings_baseline(&self.settings, settings_hash)?;
        let Some(file) = &self.cac else { return Ok(()) };
        let record = if self.source == WritableSource::User {
            state.global_record.as_ref()
        } else {
            state.records.get(file.target.path())
        };
        let matches = match record.map(|r| &r.disk) {
            Some(Disk::Present(_, hash)) => Some(*hash) == cac_hash,
            Some(Disk::Missing) => cac_hash.is_none(),
            _ => false,
        };
        drop(state);
        if !matches {
            if self.expected_hash.is_some() {
                return Err(SettingsError::SourceBusy(
                    "external preferences change is awaiting refresh".into(),
                ));
            }
            // CacJson changes do not go through ConfigChange. A blind merge reads the
            // newest preferences, so publish them under the same gates even on a no-op.
            let disk = match cac_document {
                Some((doc, hash)) => Disk::Present(Arc::new(doc.clone()), hash),
                None => Disk::Missing,
            };
            self.publish(file, disk, ChangeOrigin::ExternalChange);
        }
        Ok(())
    }

    fn publish(&self, file: &FileLayer, disk: Disk, origin: ChangeOrigin) {
        if file.family == StorageFamily::CacJson && self.source == WritableSource::User {
            self.engine.publish_global(&file.target, disk, Some(origin));
        } else {
            self.engine
                .publish(file, Record::layer_baseline(disk), Some(origin));
        }
    }

    fn settings_hash(&self) -> Result<LayerHash, SettingsError> {
        self.settings
            .target
            .read()?
            .as_ref()
            .map(canonical::layer_hash)
            .transpose()
            .map(|hash| hash.unwrap_or_else(canonical::missing_hash))
    }

    fn draft(
        &self,
        original: Option<&Document>,
        edit: &SettingsMutation,
    ) -> Result<Document, SettingsError> {
        self.catalog.apply(
            self.source,
            original.unwrap_or(&Document::new()),
            edit,
            self.owner.as_deref(),
        )
    }

    fn save(
        &self,
        file: &FileLayer,
        locked: &mut super::storage::LockedFile,
        draft: Document,
    ) -> Result<WriteResult, SettingsError> {
        let updated = locked.commit(draft).inspect_err(|err| {
            if matches!(err, SettingsError::CommitUnconfirmed { .. }) {
                // A replace may already have happened. Preserve the uncertainty
                // error, but still attempt to protect the local file.
                let _ = self.ensure_ignored(file);
            }
        })?;
        if updated.changed {
            let raw = locked
                .document()
                .expect("a saved document is present")
                .clone();
            let disk = Disk::Present(Arc::new(raw), updated.hash);
            self.publish(file, disk, ChangeOrigin::InternalWrite);
        }
        Ok(updated)
    }

    fn commit(
        &self,
        settings_edit: Option<&SettingsMutation>,
        cac_edit: Option<&SettingsMutation>,
    ) -> Result<WriteResult, SettingsError> {
        // Creating .cac for a lock alone would make the next workspace discovery
        // stop here instead of inheriting a parent project. A removal from two
        // missing files has no commit phase. Still verify the token and edit rights.
        let removes_only = |mutation: &SettingsMutation| match mutation {
            SettingsMutation::Patch(patch) => patch.values().all(|value| value.is_null()),
            SettingsMutation::Edits(edits) => edits.iter().all(|edit| {
                matches!(
                    edit,
                    SettingsEdit::Remove { .. } | SettingsEdit::RemovePath { .. }
                )
            }),
        };
        if self.extensions.values().all(|v| v.is_null())
            && settings_edit.is_none_or(removes_only)
            && cac_edit.is_none_or(removes_only)
            && self.settings.target.read()?.is_none()
            && self
                .cac
                .as_ref()
                .map(|file| file.target.read())
                .transpose()?
                .flatten()
                .is_none()
        {
            let hash = canonical::missing_hash();
            self.check_baseline(hash, None)?;
            for edit in [settings_edit, cac_edit].into_iter().flatten() {
                self.draft(None, edit)?;
            }
            return Ok(WriteResult {
                hash,
                changed: false,
            });
        }
        // The settings sidecar serializes the *layer* across Core processes.
        // Even writers changing opposite halves must not both pass the same CAS.
        // Keep it through phase two; empty requests still have no disk side effects.
        let mut lock = (settings_edit.is_some() || cac_edit.is_some())
            .then(|| self.settings.target.lock(self.source, LOCK_TIMEOUT))
            .transpose()?;
        if settings_edit.is_none()
            && let Some(edit) = cac_edit
        {
            let saved = self.commit_cac(edit, None)?;
            return self.finish(saved);
        }
        let settings_hash = match &lock {
            Some(lock) => *lock.hash(),
            None => self.settings_hash()?,
        };
        let cac_doc = self
            .cac
            .as_ref()
            .map(|file| file.target.read())
            .transpose()?
            .flatten();
        let cac_hash = cac_doc.as_ref().map(canonical::layer_hash).transpose()?;
        self.check_baseline(settings_hash, cac_doc.as_ref().zip(cac_hash))?;
        let (Some(lock), Some(edit)) = (lock.as_mut(), settings_edit) else {
            return Ok(WriteResult {
                hash: canonical::combined_layer_hash(settings_hash, cac_hash),
                changed: false,
            });
        };
        let mut draft = self.draft(lock.document(), edit)?;
        // Each unregistered value is opaque. Do not perform layer merging,
        // array deduplication or field projection inside it.
        for (key, value) in &self.extensions {
            if value.is_null() {
                draft.remove(key);
            } else {
                draft.insert(key.clone(), value.clone());
            }
        }
        if let Some(edit) = cac_edit {
            // Reject malformed edits to either file before making either change.
            self.draft(cac_doc.as_ref(), edit)?;
        }
        let saved = self.save(&self.settings, lock, draft)?;
        let mut result = WriteResult {
            hash: canonical::combined_layer_hash(saved.hash, cac_hash),
            changed: saved.changed,
        };
        if let Some(edit) = cac_edit {
            match self.commit_cac(edit, Some(result.hash)) {
                Ok(second) => {
                    result.hash = second.hash;
                    result.changed |= second.changed;
                }
                Err(err) if saved.changed => {
                    let mut message = err.to_string();
                    if self.ensure_ignored(&self.settings).is_err() {
                        message.push_str(" (also failed to update .gitignore for local settings)");
                    }
                    return Err(SettingsError::PartialGlobal {
                        user_status: "committed".into(),
                        global_status: if matches!(err, SettingsError::CommitUnconfirmed { .. }) {
                            "unconfirmed"
                        } else {
                            "not_committed"
                        }
                        .into(),
                        message,
                    });
                }
                Err(err) => return Err(err),
            }
        }
        self.finish(result)
    }

    fn commit_cac(
        &self,
        edit: &SettingsMutation,
        after_settings: Option<LayerHash>,
    ) -> Result<WriteResult, SettingsError> {
        let file = self.cac.as_ref().expect("target checked before commit");
        let mut lock = file.target.lock(self.source, LOCK_TIMEOUT)?;
        let settings_hash = self.settings_hash()?;
        let cac_hash = lock.document().map(|_| *lock.hash());
        if let Some(expected_hash) = after_settings {
            // Recheck the pair after waiting for the second lock. Editors can
            // replace files without participating in our lock protocol.
            let current_hash = canonical::combined_layer_hash(settings_hash, cac_hash);
            if current_hash != expected_hash {
                return Err(SettingsError::LayerHashConflict {
                    source: self.source,
                    expected_hash,
                    current_hash,
                });
            }
        } else {
            self.check_baseline(settings_hash, lock.document().zip(cac_hash))?;
        }
        let draft = self.draft(lock.document(), edit)?;
        let updated = self.save(file, &mut lock, draft)?;
        // A remove on an absent file is a no-op. Absence is encoded as None,
        // unlike an existing document whose content happens to be empty.
        Ok(WriteResult {
            hash: canonical::combined_layer_hash(
                settings_hash,
                lock.document().map(|_| updated.hash),
            ),
            changed: updated.changed,
        })
    }

    fn ensure_ignored(&self, file: &FileLayer) -> Result<(), SettingsError> {
        if self.source == WritableSource::Local
            && let (Some(root), Some(rule)) = (&file.project_root, file.gitignore_rule)
            && file.target.path().is_file()
        {
            super::storage::ensure_local_gitignored(root, &file.target, rule)?;
        }
        Ok(())
    }

    fn finish(&self, result: WriteResult) -> Result<WriteResult, SettingsError> {
        // Attempt both rules even if one target cannot be protected.
        let settings = self.ensure_ignored(&self.settings);
        let cac = self
            .cac
            .as_ref()
            .map(|file| self.ensure_ignored(file))
            .transpose();
        settings.and(cac).map_err(|_| SettingsError::PostCommit {
            source: self.source,
            stage: "gitignore".into(),
            hash: result.hash,
        })?;
        Ok(result)
    }
}
