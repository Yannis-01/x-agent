use super::{
    Disk, Record, SettingsEngine, blocking,
    catalog::SchemaKind,
    io::{LOCK_TIMEOUT, read_disk},
    storage::FileTarget,
};
use configuration_and_feature_flags_contracts::settings::{
    Document, SettingsError, WritableSource,
};
use std::sync::Arc;
use tokio::sync::watch;

const SCHEMA_FILE: &str = "settings.schema.json";

impl SettingsEngine {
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
            let disk = read_disk(&user);
            let missing = disk == Disk::Missing;
            {
                let mut state = engine.state();
                if !state.records.contains_key(user.target.path()) {
                    state.publish_layer(&user, Record::layer_baseline(disk, None), None);
                }
            }
            if missing {
                let mut file = user.target.lock(WritableSource::User, LOCK_TIMEOUT)?;
                if file.document().is_none() {
                    let seed =
                        Document::from([("$schema".into(), format!("./{SCHEMA_FILE}").into())]);
                    match file.commit(seed.clone()) {
                        Ok(saved) => engine.publish(
                            &user,
                            Record::layer_baseline(Disk::Present(Arc::new(seed), saved.hash), None),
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

    pub(crate) async fn export_user_schema(&self) -> Result<(), SettingsError> {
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
            let schema = engine.schema(SchemaKind::Layer);
            let mut bytes = serde_json::to_vec_pretty(&schema)
                .map_err(|e| SettingsError::Storage(e.to_string()))?;
            bytes.push(b'\n');
            target.write_generated(&bytes)
        })
        .await
    }
}
