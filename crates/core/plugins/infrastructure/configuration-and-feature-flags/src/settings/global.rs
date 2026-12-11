use super::{Disk, FileLayer, Record, SettingsEngine, blocking, storage::FileTarget};
use configuration_and_feature_flags_contracts::services::settings_events::{
    ChangeOrigin, ChangeTarget, SettingsChange,
};
use configuration_and_feature_flags_contracts::settings::*;
use std::sync::Arc;

impl SettingsEngine {
    pub(super) fn global_target(&self) -> Result<FileTarget, SettingsError> {
        if let Some(target) = self.inner.global_target.get() {
            return Ok(target.clone());
        }
        let home = &self.inner.paths.home_dir;
        let target = FileTarget::resolve(home, &home.join(".cac.json"))?;
        let state = self.state();
        if state.references(target.path()) {
            return Err(SettingsError::InvalidTarget(
                "global preferences and a settings layer resolve to the same file".into(),
            ));
        }
        Ok(self.inner.global_target.get_or_init(|| target).clone())
    }

    pub(super) fn global_cac_layer(&self) -> Result<FileLayer, SettingsError> {
        let target = self.global_target()?;
        Ok(FileLayer {
            source: ConfigSource::User,
            family: StorageFamily::CacJson,
            writable: Some(WritableSource::User),
            target,
            project_root: None,
            gitignore_rule: None,
        })
    }

    pub(super) fn global_user(&self) -> Result<FileLayer, SettingsError> {
        let existing = self.state().global_user.clone();
        if let Some(file) = existing {
            self.sync_watches();
            return Ok(file);
        }
        let root = &self.inner.paths.user_dir;
        let target = FileTarget::resolve(root, &root.join("settings.json"))?;
        if self
            .inner
            .global_target
            .get()
            .is_some_and(|g| g.path() == target.path())
        {
            return Err(SettingsError::InvalidTarget(
                "global preferences and user settings resolve to the same file".into(),
            ));
        }
        let mut state = self.state();
        if state
            .files()
            .any(|f| f.target.path() == target.path() && f.source != ConfigSource::User)
        {
            return Err(SettingsError::InvalidTarget(
                "user and project settings resolve to the same file".into(),
            ));
        }
        if !state.references(target.path()) {
            state.retire_layer(target.path());
        }
        let user = state
            .global_user
            .get_or_insert(FileLayer {
                source: ConfigSource::User,
                family: StorageFamily::Settings,
                writable: Some(WritableSource::User),
                target,
                project_root: None,
                gitignore_rule: None,
            })
            .clone();
        drop(state);
        self.sync_watches();
        Ok(user)
    }

    pub(super) fn publish_global(
        &self,
        target: &FileTarget,
        disk: Disk,
        origin: Option<ChangeOrigin>,
    ) {
        let mut s = self.state();
        let path = target.path();
        if s.global_record
            .as_ref()
            .is_some_and(|r| super::external::same_disk(&r.disk, &disk))
        {
            return;
        }
        let previous = s.global_record.replace(Arc::new(Record {
            disk,
            diagnostic: None,
        }));
        s.snapshots
            .retain(|_, entry| !entry.records.contains_key(path));
        if let Some(origin) = origin
            && (previous.is_some() || origin == ChangeOrigin::InternalWrite)
        {
            let change = SettingsChange {
                target: ChangeTarget::GlobalStore,
                path: path.to_owned(),
                project_root: None,
                origin,
            };
            s.listeners.retain(|tx| tx.send(change.clone()).is_ok());
        }
    }

    pub(crate) async fn poll_global(&self) -> Result<(), SettingsError> {
        let target = self.global_target()?;
        let _gate = self.gate(target.path()).lock_owned().await;
        let reader = target.clone();
        let disk = blocking(move || reader.read().and_then(Disk::from_document)).await;
        self.publish_global(
            &target,
            disk.unwrap_or_else(|e| Disk::Invalid(e.to_string())),
            Some(ChangeOrigin::ExternalChange),
        );
        Ok(())
    }

    pub(super) async fn global_record(
        &self,
        target: &FileTarget,
    ) -> Result<Arc<Record>, SettingsError> {
        let existing = || self.state().global_record.clone();
        if let Some(r) = existing() {
            return Ok(r);
        }
        let _gate = self.gate(target.path()).lock_owned().await;
        if let Some(r) = existing() {
            return Ok(r);
        }
        let file = target.clone();
        let disk = blocking(move || match file.read().and_then(Disk::from_document) {
            Ok(disk) => Ok(disk),
            Err(SettingsError::SourceSyntax(msg)) => Ok(Disk::Invalid(msg)),
            Err(err) => Err(err),
        })
        .await?;
        self.publish_global(target, disk, None);
        existing().ok_or_else(|| SettingsError::Unavailable("global source was retired".into()))
    }

    pub async fn read_global(
        &self,
        workspace: &WorkspaceHandle,
    ) -> Result<Document, SettingsError> {
        self.workspace(workspace)?;
        self.read_user_global().await
    }

    pub(crate) async fn read_user_global(&self) -> Result<Document, SettingsError> {
        let global = self.global_cac_layer()?;
        let user = self.global_user()?;
        self.ensure_loaded(&user).await?;
        self.global_record(&global.target).await?;
        let (user_doc, global_doc, catalog) = {
            let s = self.state();
            (
                s.records
                    .get(user.target.path())
                    .cloned()
                    .ok_or(SettingsError::UnknownWorkspace)?,
                s.global_record
                    .clone()
                    .expect("global baseline is retained"),
                s.catalog.clone(),
            )
        };
        let _ = raw_document(&user_doc)?;
        let _ = raw_document(&global_doc)?;
        let (layer, _) = super::snapshot::build_user_layer(
            &catalog,
            user.can_write(),
            &user_doc,
            global.can_write(),
            &global_doc,
            None,
        )?;
        Ok(layer.values.unwrap_or_default())
    }

    pub async fn read_user(
        &self,
        viewer_owner: Option<&str>,
    ) -> Result<ConfigLayer, SettingsError> {
        let global = self.global_cac_layer()?;
        let user = self.global_user()?;
        self.ensure_loaded(&user).await?;
        self.global_record(&global.target).await?;
        let (user_doc, global_doc, catalog) = {
            let s = self.state();
            (
                s.records.get(user.target.path()).cloned().ok_or_else(|| {
                    SettingsError::Unavailable("user settings baseline unavailable".into())
                })?,
                s.global_record
                    .clone()
                    .expect("global baseline is retained"),
                s.catalog.clone(),
            )
        };
        let (layer, _) = super::snapshot::build_user_layer(
            &catalog,
            user.can_write(),
            &user_doc,
            global.can_write(),
            &global_doc,
            viewer_owner,
        )?;
        Ok(layer)
    }

    pub async fn write_user(
        &self,
        mutation: SettingsMutation,
        expected_hash: Option<LayerHash>,
    ) -> Result<WriteResult, SettingsError> {
        self.write_user_scoped(None, mutation, expected_hash).await
    }

    pub(crate) async fn write_user_scoped(
        &self,
        owner: Option<String>,
        mutation: SettingsMutation,
        expected_hash: Option<LayerHash>,
    ) -> Result<WriteResult, SettingsError> {
        let global = self.global_cac_layer()?;
        let user = self.global_user()?;
        self.ensure_loaded(&user).await?;
        self.global_record(&global.target).await?;
        self.commit_layer_files(
            WritableSource::User,
            user,
            Some(global),
            owner,
            mutation,
            expected_hash,
            true,
        )
        .await
    }

    pub async fn update_global(
        &self,
        workspace: &WorkspaceHandle,
        patch: Document,
    ) -> Result<Document, SettingsError> {
        // Admission and close are ordered by the workspace table lock. After admission the
        // two service-wide files belong to this operation even if the handle is closed.
        self.workspace(workspace)?;
        let engine = self.clone();
        tokio::spawn(async move { engine.commit_global(patch).await })
            .await
            .map_err(|e| SettingsError::Unavailable(e.to_string()))?
    }

    async fn commit_global(&self, patch: Document) -> Result<Document, SettingsError> {
        let global = self.global_cac_layer()?;
        let user = self.global_user()?;
        let grec = self.global_record(&global.target).await?;
        let global_raw = raw_document(&grec)?;

        let existing_user = self.state().records.get(user.target.path()).cloned();
        let urec = match existing_user {
            Some(record) => record,
            None => {
                let _permit = self.gate(user.target.path()).lock_owned().await;
                let target = user.target.clone();
                let disk = blocking(move || target.read().and_then(Disk::from_document)).await?;
                let record = Arc::new(Record::layer_baseline(disk));
                self.state()
                    .records
                    .insert(user.target.path().to_owned(), record.clone());
                record
            }
        };
        let user_raw = raw_document(&urec)?;
        let user_hash = urec.disk.writable_hash().expect("readable source");
        let cac_present_hash = match &grec.disk {
            Disk::Present(_, hash) => Some(*hash),
            Disk::Missing => None,
            Disk::Invalid(_) => unreachable!("checked by raw_document"),
        };
        let expected_hash = super::canonical::combined_layer_hash(user_hash, cac_present_hash);

        let catalog = self.state().catalog.clone();
        let mutation = SettingsMutation::Patch(patch);
        let (settings_mut, cac_mut) = catalog.partition_mutation(&mutation)?;
        if let Some(m) = &settings_mut {
            catalog.validate_change(WritableSource::User, &user_raw, m)?;
        }
        if let Some(m) = &cac_mut {
            catalog.validate_change(WritableSource::User, &global_raw, m)?;
        }

        let _ = self
            .commit_layer_files(
                WritableSource::User,
                user,
                Some(global),
                None,
                mutation,
                Some(expected_hash),
                true,
            )
            .await?;
        self.read_user_global().await
    }
}

fn raw_document(record: &Record) -> Result<Arc<Document>, SettingsError> {
    match &record.disk {
        Disk::Missing => Ok(Arc::default()),
        Disk::Present(d, _) => Ok(d.clone()),
        Disk::Invalid(e) => Err(SettingsError::SourceSyntax(e.clone())),
    }
}

#[cfg(test)]
#[path = "../../tests/unit/settings/global.rs"]
mod tests;
