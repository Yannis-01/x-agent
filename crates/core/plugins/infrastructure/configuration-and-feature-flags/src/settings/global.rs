use super::{
    Disk, FieldCatalog, FileLayer, Record, SettingsEngine, blocking, io::WriteScope,
    storage::FileTarget,
};
use configuration_and_feature_flags_contracts::services::settings_events::{
    ChangeOrigin, ChangeTarget, SettingsChange,
};
use configuration_and_feature_flags_contracts::settings::*;
use std::sync::Arc;

/// Only registered values undergo contract-specific normalization. Keep opaque
/// user JSON separate until the HTTP response or event has been projected.
#[derive(Default)]
pub(crate) struct GlobalView {
    pub registered: Document,
    pub extensions: Document,
}

impl GlobalView {
    pub(crate) fn into_document(mut self) -> Document {
        self.registered.extend(self.extensions);
        self.registered
    }
}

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
        let layer = self.user_settings_layer()?;
        let target = &layer.target;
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
        let user = state.global_user.get_or_insert(layer).clone();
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
            if origin == ChangeOrigin::ExternalChange {
                s.global_committed();
            }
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
        self.read_user_global().await.map(GlobalView::into_document)
    }

    pub(crate) async fn read_user_global(&self) -> Result<GlobalView, SettingsError> {
        let startup = &self.inner.startup;
        if !startup.allows(ConfigSource::User) {
            let catalog = self.state().catalog.clone();
            return Ok(GlobalView {
                registered: startup.desktop_view(&catalog, Document::new()),
                ..Default::default()
            });
        }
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
        self.desktop_settings(&catalog, &user_doc, &global_doc)
    }

    /// GET, PATCH receipts and global notifications use the same public view.
    pub(super) fn desktop_settings(
        &self,
        catalog: &FieldCatalog,
        user: &Record,
        preferences: &Record,
    ) -> Result<GlobalView, SettingsError> {
        let startup = &self.inner.startup;
        if !startup.allows(ConfigSource::User) {
            return Ok(GlobalView {
                registered: startup.desktop_view(catalog, Document::new()),
                ..Default::default()
            });
        }
        let raw = raw_document(user)?;
        raw_document(preferences)?;
        let (layer, _) =
            super::snapshot::build_user_layer(catalog, false, user, false, preferences, None)?;
        let extensions = raw
            .iter()
            .filter(|(key, _)| catalog.global_extension(key))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        Ok(GlobalView {
            registered: startup.desktop_view(catalog, layer.values.unwrap_or_default()),
            extensions,
        })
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
        self.commit_layer_files(
            WritableSource::User,
            user,
            Some(global),
            WriteScope::Registered(owner),
            mutation,
            expected_hash,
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
            .map(GlobalView::into_document)
    }

    pub(crate) async fn commit_global(&self, patch: Document) -> Result<GlobalView, SettingsError> {
        if !self.inner.startup.allows(ConfigSource::User) {
            return Err(SettingsError::SourceDisabled {
                source: ConfigSource::User,
            });
        }
        let global = self.global_cac_layer()?;
        let user = self.global_user()?;
        let grec = self.global_record(&global.target).await?;
        let global_raw = raw_document(&grec)?;

        self.ensure_loaded(&user).await?;
        let urec = self
            .state()
            .records
            .get(user.target.path())
            .cloned()
            .ok_or_else(|| {
                SettingsError::Unavailable("user settings baseline unavailable".into())
            })?;
        let user_raw = raw_document(&urec)?;
        let user_hash = urec.disk.writable_hash().expect("readable source");
        let cac_present_hash = match &grec.disk {
            Disk::Present(_, hash) => Some(*hash),
            Disk::Missing => None,
            Disk::Invalid(_) => unreachable!("checked by raw_document"),
        };
        let expected_hash = super::canonical::combined_layer_hash(user_hash, cac_present_hash);

        let catalog = self.state().catalog.clone();
        let (extensions, registered) = patch
            .into_iter()
            .partition(|(key, _)| catalog.global_extension(key));
        let mutation = SettingsMutation::Patch(registered);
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
                WriteScope::Global {
                    catalog,
                    extensions,
                },
                mutation,
                Some(expected_hash),
            )
            .await?;
        self.read_user_global().await
    }
}

pub(super) fn raw_document(record: &Record) -> Result<Arc<Document>, SettingsError> {
    match &record.disk {
        Disk::Missing => Ok(Arc::default()),
        Disk::Present(d, _) => Ok(d.clone()),
        Disk::Invalid(e) => Err(SettingsError::SourceSyntax(e.clone())),
    }
}

#[cfg(test)]
#[path = "../../tests/unit/settings/global.rs"]
mod tests;
