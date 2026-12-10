use super::{Disk, FileLayer, Record, SettingsEngine, blocking, canonical, external::same_disk};
use configuration_and_feature_flags_contracts::services::settings_events::{
    ChangeOrigin, ChangeTarget, SettingsChange,
};
use configuration_and_feature_flags_contracts::settings::*;
use std::{sync::Arc, time::Duration};

pub(super) const LOCK_TIMEOUT: Duration = Duration::from_secs(5);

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
        let (settings_file, cac_file) = self.target_files(workspace, change.source)?;
        let is_global_cac = change.source == WritableSource::User && cac_file.is_some();
        self.ensure_loaded(&settings_file).await?;
        if let Some(cac) = &cac_file {
            if is_global_cac {
                self.global_record(&cac.target).await?;
            } else {
                self.ensure_loaded(cac).await?;
            }
        }
        self.commit_layer_files(
            change.source,
            settings_file,
            cac_file,
            owner,
            change.mutation,
            Some(change.hash),
            is_global_cac,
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
        let (settings_file, cac_file) = self.target_files(workspace, source)?;
        let is_global_cac = source == WritableSource::User && cac_file.is_some();
        self.ensure_loaded(&settings_file).await?;
        if let Some(cac) = &cac_file {
            if is_global_cac {
                self.global_record(&cac.target).await?;
            } else {
                self.ensure_loaded(cac).await?;
            }
        }
        self.commit_layer_files(
            source,
            settings_file,
            cac_file,
            owner,
            mutation,
            None,
            is_global_cac,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn commit_layer_files(
        &self,
        source: WritableSource,
        settings_file: FileLayer,
        cac_file: Option<FileLayer>,
        owner: Option<String>,
        mutation: SettingsMutation,
        expected_hash: Option<LayerHash>,
        is_global_cac: bool,
    ) -> Result<WriteResult, SettingsError> {
        let catalog = self.state().catalog.clone();
        let (settings_mut, cac_mut) = catalog.partition_mutation(&mutation)?;
        if let Some(c_mut) = &cac_mut
            && cac_file.is_none()
        {
            catalog.apply(source, &Document::new(), c_mut, owner.as_deref())?;
            return Err(SettingsError::InvalidTarget(
                "target layer does not have a .cac.json file".into(),
            ));
        }

        let accepted_combined = if expected_hash.is_some() {
            let state = self.state();
            let accepted_settings = state
                .records
                .get(settings_file.target.path())
                .and_then(|r| r.disk.writable_hash());
            let accepted_cac = match &cac_file {
                None => Some(None),
                Some(cac) => {
                    let record = if is_global_cac {
                        state.global_record.as_ref()
                    } else {
                        state.records.get(cac.target.path())
                    };
                    match record.map(|r| &r.disk) {
                        Some(Disk::Present(_, hash)) => Some(Some(*hash)),
                        Some(Disk::Missing) => Some(None),
                        Some(Disk::Invalid(_)) | None => None,
                    }
                }
            };
            match (accepted_settings, accepted_cac) {
                (Some(s), Some(c)) => Some(canonical::combined_layer_hash(s, c)),
                _ => None,
            }
        } else {
            None
        };

        if settings_mut.is_none() && cac_mut.is_none() {
            let s_file = settings_file.clone();
            let c_file = cac_file.clone();
            return blocking(move || {
                let s_hash = match s_file.target.read().and_then(Disk::from_document) {
                    Ok(disk) => disk.writable_hash().unwrap_or_else(canonical::missing_hash),
                    Err(err) if expected_hash.is_some() => return Err(err),
                    Err(_) => canonical::missing_hash(),
                };
                let c_present_hash = match &c_file {
                    None => None,
                    Some(cac) => match cac.target.read().and_then(Disk::from_document) {
                        Ok(Disk::Present(_, hash)) => Some(hash),
                        Ok(Disk::Missing) | Ok(Disk::Invalid(_)) => None,
                        Err(err) if expected_hash.is_some() => return Err(err),
                        Err(_) => None,
                    },
                };
                let current_combined = canonical::combined_layer_hash(s_hash, c_present_hash);
                if let Some(expected) = expected_hash {
                    if current_combined != expected {
                        return Err(SettingsError::LayerHashConflict {
                            source,
                            expected_hash: expected,
                            current_hash: current_combined,
                        });
                    }
                    if accepted_combined != Some(expected) {
                        return Err(SettingsError::SourceBusy(
                            "external settings change is awaiting review".into(),
                        ));
                    }
                }
                Ok(WriteResult {
                    hash: current_combined,
                    changed: false,
                })
            })
            .await;
        }

        // Stage 1: settings file
        let mut settings_ran = false;
        let mut settings_changed = false;
        let mut final_settings_hash = canonical::missing_hash();
        let mut pre_cac_present_hash = None;

        if let Some(s_mut) = settings_mut {
            settings_ran = true;
            let settings_permit = self.gate(settings_file.target.path()).lock_owned().await;
            let engine = self.clone();
            let s_file = settings_file.clone();
            let c_file = cac_file.clone();
            let c_mut_ref = cac_mut.clone();
            let catalog_c = catalog.clone();
            let owner_c = owner.clone();
            (settings_changed, final_settings_hash, pre_cac_present_hash) = blocking(move || {
                let _permit = settings_permit;
                let mut s_lock = s_file.target.lock(source, LOCK_TIMEOUT)?;
                let (pre_cac_doc, pre_cac_hash) = match &c_file {
                    None => (None, None),
                    Some(cac) => match cac.target.read().and_then(Disk::from_document) {
                        Ok(Disk::Present(doc, hash)) => (Some(doc), Some(hash)),
                        Ok(Disk::Missing) | Ok(Disk::Invalid(_)) => (None, None),
                        Err(err) if expected_hash.is_some() || c_mut_ref.is_some() => {
                            return Err(err);
                        }
                        Err(_) => (None, None),
                    },
                };
                if let Some(expected) = expected_hash {
                    let current_combined =
                        canonical::combined_layer_hash(*s_lock.hash(), pre_cac_hash);
                    if current_combined != expected {
                        return Err(SettingsError::LayerHashConflict {
                            source,
                            expected_hash: expected,
                            current_hash: current_combined,
                        });
                    }
                    if accepted_combined != Some(expected) {
                        return Err(SettingsError::SourceBusy(
                            "external settings change is awaiting review".into(),
                        ));
                    }
                }
                let empty = Document::new();
                let s_draft = catalog_c.apply(
                    source,
                    s_lock.document().unwrap_or(&empty),
                    &s_mut,
                    owner_c.as_deref(),
                )?;
                if let Some(c_mut) = &c_mut_ref {
                    catalog_c.apply(
                        source,
                        pre_cac_doc.as_deref().unwrap_or(&empty),
                        c_mut,
                        owner_c.as_deref(),
                    )?;
                }
                let raw = Arc::new(s_draft.clone());
                let updated = s_lock.commit(s_draft)?;
                if updated.changed {
                    engine.publish(
                        &s_file,
                        Record::layer_baseline(Disk::Present(raw, updated.hash)),
                        Some(ChangeOrigin::InternalWrite),
                    );
                }
                drop(s_lock);
                Ok((updated.changed, updated.hash, pre_cac_hash))
            })
            .await?;
        }

        // Stage 2: .cac*.json file
        let mut cac_changed = false;
        let mut final_cac_present_hash = pre_cac_present_hash;

        if let Some(c_mut) = cac_mut {
            let cac_ref = cac_file.clone().expect("cac_file checked above");
            let cac_permit = self.gate(cac_ref.target.path()).lock_owned().await;
            let engine = self.clone();
            let s_file = settings_file.clone();
            let catalog_c = catalog.clone();
            let owner_c = owner.clone();
            (cac_changed, final_cac_present_hash, final_settings_hash) = blocking(move || {
                let _permit = cac_permit;
                let wrap_partial = |err: SettingsError| -> SettingsError {
                    if !settings_changed {
                        return err;
                    }
                    SettingsError::PartialGlobal {
                        user_status: "committed".into(),
                        global_status: if matches!(err, SettingsError::CommitUnconfirmed { .. }) {
                            "unconfirmed"
                        } else {
                            "not_committed"
                        }
                        .into(),
                        message: err.to_string(),
                    }
                };
                let mut c_lock = cac_ref
                    .target
                    .lock(source, LOCK_TIMEOUT)
                    .map_err(wrap_partial)?;
                let c_present_hash = c_lock.document().map(|_| *c_lock.hash());

                let s_hash = if settings_ran {
                    if let Some(_) = expected_hash
                        && c_present_hash != pre_cac_present_hash
                    {
                        return Err(wrap_partial(SettingsError::LayerHashConflict {
                            source,
                            expected_hash: pre_cac_present_hash
                                .unwrap_or_else(canonical::missing_hash),
                            current_hash: *c_lock.hash(),
                        }));
                    }
                    final_settings_hash
                } else {
                    let s_hash = match s_file.target.read().and_then(Disk::from_document) {
                        Ok(disk) => disk.writable_hash().unwrap_or_else(canonical::missing_hash),
                        Err(err) if expected_hash.is_some() => return Err(wrap_partial(err)),
                        Err(_) => canonical::missing_hash(),
                    };
                    if let Some(expected) = expected_hash {
                        let current_combined =
                            canonical::combined_layer_hash(s_hash, c_present_hash);
                        if current_combined != expected {
                            return Err(wrap_partial(SettingsError::LayerHashConflict {
                                source,
                                expected_hash: expected,
                                current_hash: current_combined,
                            }));
                        }
                        if accepted_combined != Some(expected) {
                            return Err(wrap_partial(SettingsError::SourceBusy(
                                "external settings change is awaiting review".into(),
                            )));
                        }
                    }
                    s_hash
                };

                let empty = Document::new();
                let c_draft = catalog_c
                    .apply(
                        source,
                        c_lock.document().unwrap_or(&empty),
                        &c_mut,
                        owner_c.as_deref(),
                    )
                    .map_err(wrap_partial)?;
                let raw = Arc::new(c_draft.clone());
                let updated = c_lock.commit(c_draft).map_err(wrap_partial)?;
                if updated.changed {
                    if is_global_cac {
                        engine.publish_global(
                            &cac_ref.target,
                            Disk::Present(raw, updated.hash),
                            Some(ChangeOrigin::InternalWrite),
                        );
                    } else {
                        engine.publish(
                            &cac_ref,
                            Record::layer_baseline(Disk::Present(raw, updated.hash)),
                            Some(ChangeOrigin::InternalWrite),
                        );
                    }
                }
                drop(c_lock);
                Ok((updated.changed, Some(updated.hash), s_hash))
            })
            .await?;
        }

        let final_hash =
            canonical::combined_layer_hash(final_settings_hash, final_cac_present_hash);
        if source == WritableSource::Local {
            if settings_file.target.path().is_file()
                && let (Some(root), Some(rule)) =
                    (&settings_file.project_root, settings_file.gitignore_rule)
            {
                super::storage::ensure_local_gitignored(root, &settings_file.target, rule)
                    .map_err(|_| SettingsError::PostCommit {
                        source,
                        stage: "gitignore".into(),
                        hash: final_hash,
                    })?;
            }
            if let Some(cac) = &cac_file
                && cac.target.path().is_file()
                && let (Some(root), Some(rule)) = (&cac.project_root, cac.gitignore_rule)
            {
                super::storage::ensure_local_gitignored(root, &cac.target, rule).map_err(|_| {
                    SettingsError::PostCommit {
                        source,
                        stage: "gitignore".into(),
                        hash: final_hash,
                    }
                })?;
            }
        }

        Ok(WriteResult {
            hash: final_hash,
            changed: settings_changed || cac_changed,
        })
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
