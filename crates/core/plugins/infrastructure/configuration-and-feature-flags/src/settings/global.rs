use super::{
    Disk, FileLayer, Record, SettingsEngine, blocking, catalog::FieldCatalog, io::LOCK_TIMEOUT,
    storage::FileTarget,
};
use core_contracts::settings::*;
use core_services::base::settings_events::{ChangeOrigin, ChangeTarget, SettingsChange};
use std::sync::Arc;

fn global_key(key: &str) -> bool {
    matches!(key, "theme" | "obs" | "projects" | "env")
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
    fn global_user(&self) -> Result<FileLayer, SettingsError> {
        let existing = self.state().global_user.clone();
        if let Some(file) = existing {
            self.sync_watches();
            return Ok(file);
        }
        let root = &self.inner.paths.user_dir;
        let target = FileTarget::resolve(root, &root.join("settings.json"))?;
        if target.path() == self.global_target()?.path() {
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
                writable: Some(WritableSource::User),
                target,
                project_root: None,
            })
            .clone();
        drop(state);
        self.sync_watches();
        Ok(user)
    }
    fn publish_global(&self, target: &FileTarget, disk: Disk, origin: Option<ChangeOrigin>) {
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
            migration_retry: None,
        }));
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
    async fn global_record(&self, target: &FileTarget) -> Result<Arc<Record>, SettingsError> {
        let existing = || self.state().global_record.clone();
        if let Some(r) = existing() {
            return Ok(r);
        }
        let _gate = self.gate(target.path()).lock_owned().await;
        if let Some(r) = existing() {
            return Ok(r);
        }
        let file = target.clone();
        let disk = blocking(move || file.read().and_then(Disk::from_document)).await?;
        self.publish_global(target, disk, None);
        existing().ok_or_else(|| SettingsError::Unavailable("global source was retired".into()))
    }
    pub async fn read_global(
        &self,
        workspace: &WorkspaceHandle,
    ) -> Result<Document, SettingsError> {
        self.workspace(workspace)?;
        let user = self.global_user()?;
        self.ensure_loaded(&user).await?;
        let global = self.global_target()?;
        self.global_record(&global).await?;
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
        let user_raw = raw_document(&user_doc)?;
        let logical = catalog
            .migrate(ConfigSource::User, &user_raw)
            .unwrap_or(user_raw);
        let mut public = catalog.project(ConfigSource::User, &logical).values;
        public.extend(
            project(&catalog, &global_doc)?
                .into_iter()
                .filter(|(k, _)| global_key(k)),
        );
        Ok(public)
    }
    pub async fn update_global(
        &self,
        workspace: &WorkspaceHandle,
        patch: Document,
    ) -> Result<Document, SettingsError> {
        self.workspace(workspace)?;
        // Keep an accepted two-file update running when the HTTP caller disconnects.
        let engine = self.clone();
        let workspace = workspace.clone();
        tokio::spawn(async move { engine.commit_global(&workspace, patch).await })
            .await
            .map_err(|e| SettingsError::Unavailable(e.to_string()))?
    }

    async fn commit_global(
        &self,
        workspace: &WorkspaceHandle,
        patch: Document,
    ) -> Result<Document, SettingsError> {
        let (g, u): (Document, Document) = patch.into_iter().partition(|(k, _)| global_key(k));
        let user = self.global_user()?;
        let global = self.global_target()?;
        let grec = self.global_record(&global).await?;
        // Both files contribute to the successful response, including an untouched file.
        // Check global syntax before first-load migration can change the user file.
        let global_raw = raw_document(&grec)?;
        self.ensure_loaded(&user).await?;
        let (urec, catalog) = {
            let s = self.state();
            (
                s.records
                    .get(user.target.path())
                    .cloned()
                    .ok_or(SettingsError::UnknownWorkspace)?,
                s.catalog.clone(),
            )
        };
        let user_raw = raw_document(&urec)?;
        let plan = |patch: Document,
                    rec: &Record,
                    raw: &Document|
         -> Result<Option<WriteFields>, SettingsError> {
            if patch.is_empty() {
                return Ok(None);
            }
            let hash = rec
                .disk
                .writable_hash()
                .ok_or_else(|| SettingsError::SourceSyntax("unreadable target".into()))?;
            let change = WriteFields::patch(WritableSource::User, hash, patch);
            catalog.validate_change(WritableSource::User, raw, &change.mutation)?;
            Ok(Some(change))
        };
        let user_change = plan(u, &urec, &user_raw)?;
        let global_change = plan(g, &grec, &global_raw)?;
        let mut committed = false;
        if let Some(change) = user_change {
            let result = self.commit_file(user, None, change).await?;
            committed = result.changed;
        }
        if let Some(change) = global_change {
            let permit = self.gate(global.path()).lock_owned().await;
            let engine = self.clone();
            let result = blocking(move || {
                let _permit = permit;
                let mut lock = global.lock(WritableSource::User, LOCK_TIMEOUT)?;
                lock.compare(&change.hash)?;
                let empty = Document::new();
                let draft = catalog.apply(
                    WritableSource::User,
                    lock.document().unwrap_or(&empty),
                    &change.mutation,
                    None,
                )?;
                let disk = Disk::from_document(Some(draft.clone()))?;
                let result = lock.commit(draft)?;
                if result.changed {
                    engine.publish_global(&global, disk, Some(ChangeOrigin::InternalWrite));
                }
                Ok(())
            })
            .await;
            if let Err(e) = result {
                if !committed {
                    return Err(e);
                }
                let status = if matches!(e, SettingsError::CommitUnconfirmed { .. }) {
                    "unconfirmed"
                } else {
                    "not_committed"
                };
                return Err(SettingsError::PartialGlobal {
                    user_status: "committed".into(),
                    global_status: status.into(),
                    message: e.to_string(),
                });
            }
        }
        self.read_global(workspace).await
    }
    pub fn merge_flag_inputs(
        &self,
        lower: &Document,
        higher: &Document,
    ) -> Result<Document, SettingsError> {
        let catalog = self.state().catalog.clone();
        let mut combined = catalog.migrate(ConfigSource::Flag, lower)?;
        fn overlay(a: &mut Document, b: Document) {
            use serde_json::Value;
            for (key, value) in b {
                match (a.get_mut(&key), value) {
                    (Some(Value::Object(x)), Value::Object(y)) => overlay(x, y),
                    (_, value) => {
                        a.insert(key, value);
                    }
                }
            }
        }
        overlay(&mut combined, catalog.migrate(ConfigSource::Flag, higher)?);
        Ok(combined)
    }
}

fn raw_document(record: &Record) -> Result<Document, SettingsError> {
    match &record.disk {
        Disk::Missing => Ok(Document::new()),
        Disk::Present(d, _) => Ok(d.as_ref().clone()),
        Disk::Invalid(e) => Err(SettingsError::SourceSyntax(e.clone())),
    }
}
fn project(catalog: &FieldCatalog, record: &Record) -> Result<Document, SettingsError> {
    let raw = raw_document(record)?;
    Ok(catalog.project(ConfigSource::User, &raw).values)
}

#[cfg(test)]
#[path = "../../tests/unit/settings/global.rs"]
mod tests;
