//! SDK project edits are validated as public input against the accepted, unredacted layer.

use super::{SettingsEngine, blocking, global::raw_document};
use configuration_and_feature_flags_contracts::{
    services::BoundWorkspace,
    settings::{
        ConfigSource, Document, SettingsError, SettingsMutation, WorkspaceBinding, WritableSource,
        WriteFields,
    },
};

impl SettingsEngine {
    pub(crate) async fn patch_project(
        &self,
        binding: WorkspaceBinding,
        patch: Document,
    ) -> Result<Document, SettingsError> {
        let engine = self.clone();
        let workspace = blocking(move || {
            let handle = engine.bind_workspace(binding)?;
            Ok(BoundWorkspace::new(handle, move |handle| {
                engine.close_workspace(handle)
            }))
        })
        .await?;
        let source = WritableSource::Project;
        let (settings, cac) = self.target_files(&workspace, source)?;
        let bound = self.workspace(&workspace)?;
        let entry = self.entry(&workspace, bound.clone()).await?;
        let mutation = SettingsMutation::Patch(patch);
        let (settings_edit, cac_edit) = entry.catalog.partition_mutation(&mutation)?;

        // The public view omits private keys. Validate the actual pair of files so that
        // replacing a parent object cannot silently delete its hidden descendants.
        for (file, edit) in [(Some(&settings), settings_edit), (cac.as_ref(), cac_edit)] {
            let Some(file) = file else {
                if edit.is_some() {
                    return Err(SettingsError::InvalidTarget(
                        "project has no writable target for this setting".into(),
                    ));
                }
                continue;
            };
            let original = raw_document(&entry.records[file.target.path()])?;
            if let Some(edit) = edit {
                entry.catalog.validate_change(source, &original, &edit)?;
            }
        }

        // The combined hash belongs to exactly the snapshot validated above. If either
        // file changed in the meantime the writer rejects the stale edit.
        let hash = entry
            .built()
            .await?
            .view
            .layers
            .iter()
            .find(|layer| layer.source == ConfigSource::Project)
            .and_then(|layer| layer.hash)
            .ok_or_else(|| SettingsError::InvalidTarget("project layer is not writable".into()))?;
        self.write_fields(
            &workspace,
            WriteFields {
                source,
                hash,
                mutation,
            },
        )
        .await?;
        let updated = self.entry(&workspace, bound).await?.built().await?;
        Ok(updated.view.effective.clone())
    }
}
