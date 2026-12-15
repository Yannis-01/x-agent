use super::{
    Disk, Record, SettingsEngine, blocking,
    catalog::SchemaKind,
    io::{LOCK_TIMEOUT, read_disk},
    storage::{FileTarget, SchemaExport},
};
use configuration_and_feature_flags_contracts::settings::{
    Document, SettingsError, WritableSource,
};
use std::sync::Arc;
use tokio::sync::watch;

const SCHEMA_FILE: &str = "settings.schema.json";

impl SettingsEngine {
    fn user_schema_reference(&self) -> Result<String, SettingsError> {
        let root = &self.inner.paths.user_dir;
        if let Some(target) = &self.inner.user_settings_override
            && !target.is_in_directory(root)
        {
            return url::Url::from_file_path(root.join(SCHEMA_FILE))
                .map(String::from)
                .map_err(|()| SettingsError::InvalidTarget("invalid user schema path".into()));
        }
        Ok(format!("./{SCHEMA_FILE}"))
    }

    pub(crate) async fn initialize_user_settings(&self) -> Result<(), SettingsError> {
        let engine = self.clone();
        let user = blocking(move || {
            // Reserve the global store when available, just as workspace binding does.
            let _ = engine.global_target();
            engine.global_user()
        })
        .await?;
        let permit = self.gate(user.target.path()).lock_owned().await;
        let engine = self.clone();
        blocking(move || {
            let _permit = permit;
            // A missing file on re-apply is an external change to the accepted layer.
            if engine.state().records.contains_key(user.target.path()) {
                return Ok(());
            }
            let disk = read_disk(&user);
            let missing = disk == Disk::Missing;
            engine.publish(&user, Record::layer_baseline(disk), None);
            if missing {
                let mut file = user.target.lock(WritableSource::User, LOCK_TIMEOUT)?;
                if file.document().is_none() {
                    let seed = Document::from([(
                        "$schema".into(),
                        engine.user_schema_reference()?.into(),
                    )]);
                    match file.commit(seed.clone()) {
                        Ok(saved) => engine.publish(
                            &user,
                            Record::layer_baseline(Disk::Present(Arc::new(seed), saved.hash)),
                            None,
                        ),
                        // A concurrent creator's contents go through the external change review.
                        Err(SettingsError::LayerHashConflict { .. }) => (),
                        Err(error) => return Err(error),
                    }
                }
            }
            Ok(())
        })
        .await
    }

    pub(crate) fn catalog_changes(&self) -> watch::Receiver<()> {
        self.inner.catalog_changed.subscribe()
    }

    pub(crate) async fn export_user_schema(&self) -> Result<SchemaExport, SettingsError> {
        let engine = self.clone();
        blocking(move || {
            let root = &engine.inner.paths.user_dir;
            let target = FileTarget::generated(root, SCHEMA_FILE)?;
            if engine.state().references(target.path())
                || engine
                    .inner
                    .global_target
                    .get()
                    .is_some_and(|g| g.path() == target.path())
            {
                return Err(SettingsError::InvalidTarget(
                    "schema aliases a configuration file".into(),
                ));
            }
            target.write_generated_schema(engine.schema(SchemaKind::Layer))
        })
        .await
    }
}
