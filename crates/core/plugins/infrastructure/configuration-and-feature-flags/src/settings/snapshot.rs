use super::catalog::{FieldCatalog, merge_layer};
use super::environment::{merge_environment, session_env};
use super::workspace::Input;
use super::{Disk, Record, SnapshotEntry, canonical};
use configuration_and_feature_flags_contracts::settings::*;
use std::collections::BTreeMap;

/// Host-only fields share the snapshot lifetime but never enter the serialized configuration.
pub(super) struct Snapshot {
    pub view: WorkspaceConfigView,
    pub environment: BTreeMap<String, String>,
}

#[derive(Default)]
struct Accumulator {
    effective: Document,
    environment: Document,
    diagnostics: Vec<FieldDiagnostic>,
}

pub(super) fn build(
    entry: &SnapshotEntry,
    viewer_owner: Option<&str>,
) -> Result<Snapshot, SettingsError> {
    let mut combined = Accumulator::default();
    let mut layers = Vec::with_capacity(entry.workspace.layers.len());
    for (source, input) in &entry.workspace.layers {
        let source = *source;
        let mut layer = ConfigLayer {
            source,
            status: LayerStatus::Missing,
            values: None,
            hash: None,
        };
        match input {
            Input::Defaults => {
                let defaults = entry.catalog.defaults();
                combined.project_single(
                    &entry.catalog,
                    &mut layer,
                    &defaults,
                    canonical::layer_hash(&defaults)?,
                    None,
                    viewer_owner,
                );
            }
            Input::Flag => {
                // A binding may supply its own flags. Share the process fallback
                // across snapshots instead of copying it into every binding.
                if let Some(raw) = entry
                    .workspace
                    .binding
                    .flag_document
                    .as_ref()
                    .or(entry.startup.flag_document.as_ref())
                {
                    combined.project_single(
                        &entry.catalog,
                        &mut layer,
                        raw,
                        canonical::layer_hash(raw)?,
                        None,
                        viewer_owner,
                    );
                }
            }
            Input::Disabled => layer.status = LayerStatus::Disabled,
            Input::Missing => (),
            Input::Files { settings, cac_json } => {
                let settings_record = &entry.records[settings.target.path()];
                let cac_entry = cac_json
                    .as_deref()
                    .map(|file| (file.can_write(), entry.records[file.target.path()].as_ref()));
                combined.project_pair(
                    &entry.catalog,
                    &mut layer,
                    settings.can_write(),
                    settings_record,
                    cac_entry,
                    viewer_owner,
                )?;
            }
        }
        layers.push(layer);
    }
    let Accumulator {
        effective,
        environment,
        mut diagnostics,
    } = combined;
    diagnostics.extend(entry.catalog.effective_diagnostics(&effective));
    let effective_hash = canonical::effective_hash(&effective)?;
    Ok(Snapshot {
        view: WorkspaceConfigView {
            effective,
            effective_hash,
            layers,
            diagnostics,
        },
        environment: session_env(&environment),
    })
}

pub(super) fn build_user_layer(
    catalog: &FieldCatalog,
    settings_can_write: bool,
    settings_record: &Record,
    cac_can_write: bool,
    cac_record: &Record,
    viewer_owner: Option<&str>,
) -> Result<(ConfigLayer, Vec<FieldDiagnostic>), SettingsError> {
    let mut combined = Accumulator::default();
    let mut layer = ConfigLayer {
        source: ConfigSource::User,
        status: LayerStatus::Missing,
        values: None,
        hash: None,
    };
    combined.project_pair(
        catalog,
        &mut layer,
        settings_can_write,
        settings_record,
        Some((cac_can_write, cac_record)),
        viewer_owner,
    )?;
    Ok((layer, combined.diagnostics))
}

impl Accumulator {
    fn issue(&mut self, source: ConfigSource, message: &str) {
        self.diagnostics.push(FieldDiagnostic {
            source: Some(source),
            path: String::new(),
            message: message.to_owned(),
        });
    }

    fn project_single(
        &mut self,
        catalog: &FieldCatalog,
        layer: &mut ConfigLayer,
        raw: &Document,
        hash: LayerHash,
        family: Option<StorageFamily>,
        viewer_owner: Option<&str>,
    ) {
        let source = layer.source;
        layer.hash = Some(hash);
        let projection = catalog.project_with_owner(source, raw, family, viewer_owner);
        // Consumers such as permission evaluation also read individual layers.
        // A rejected Flag document must not contribute rules through that path.
        layer.values = (!projection.invalid).then_some(projection.values);
        layer.status = if projection.invalid {
            LayerStatus::Invalid
        } else {
            LayerStatus::Included
        };
        if !projection.invalid {
            merge_layer(&mut self.effective, &projection.accepted);
            self.collect_env(catalog, source, raw, &projection.diagnostics);
        }
        self.diagnostics.extend(projection.diagnostics);
    }

    fn project_pair(
        &mut self,
        catalog: &FieldCatalog,
        layer: &mut ConfigLayer,
        settings_can_write: bool,
        settings_record: &Record,
        cac_entry: Option<(bool, &Record)>,
        viewer_owner: Option<&str>,
    ) -> Result<(), SettingsError> {
        let source = layer.source;
        if let Some(message) = &settings_record.diagnostic {
            self.issue(source, message);
        }
        if let Some((_, cac_record)) = cac_entry
            && let Some(message) = &cac_record.diagnostic
        {
            self.issue(source, message);
        }

        let mut invalid = false;
        if let Disk::Invalid(message) = &settings_record.disk {
            self.issue(source, message);
            invalid = true;
        }
        if let Some((_, cac_record)) = cac_entry
            && let Disk::Invalid(message) = &cac_record.disk
        {
            self.issue(source, message);
            invalid = true;
        }
        if invalid {
            layer.status = LayerStatus::Invalid;
            return Ok(());
        }

        let (settings_doc, settings_present_hash) = match &settings_record.disk {
            Disk::Present(raw, hash) => (Some(raw), Some(*hash)),
            Disk::Missing => (None, None),
            Disk::Invalid(_) => unreachable!(),
        };
        let (cac_doc, cac_present_hash) = match cac_entry.map(|(_, r)| &r.disk) {
            Some(Disk::Present(raw, hash)) => (Some(raw), Some(*hash)),
            Some(Disk::Missing) | None => (None, None),
            Some(Disk::Invalid(_)) => unreachable!(),
        };
        let cac_can_write = cac_entry.is_some_and(|(w, _)| w);

        if settings_present_hash.is_some()
            || cac_present_hash.is_some()
            || settings_can_write
            || cac_can_write
        {
            let base_hash = settings_present_hash.unwrap_or_else(canonical::missing_hash);
            layer.hash = Some(canonical::combined_layer_hash(base_hash, cac_present_hash));
        }

        if settings_doc.is_none() && cac_doc.is_none() {
            return Ok(());
        }

        let mut values = Document::new();
        let mut accepted = Document::new();
        let mut layer_diagnostics = Vec::new();
        let mut proj_invalid = false;

        // Families have disjoint top-level keys. Only the cross-layer merge below
        // should consume null masks or deduplicate arrays.
        for (family, raw) in [
            (StorageFamily::Settings, settings_doc),
            (StorageFamily::CacJson, cac_doc),
        ] {
            let Some(raw) = raw else { continue };
            let p = catalog.project_with_owner(source, raw, Some(family), viewer_owner);
            proj_invalid |= p.invalid;
            values.extend(p.values);
            accepted.extend(p.accepted);
            layer_diagnostics.extend(p.diagnostics);
        }

        layer.values = Some(values);
        layer.status = if proj_invalid {
            LayerStatus::Invalid
        } else {
            LayerStatus::Included
        };
        if !proj_invalid {
            merge_layer(&mut self.effective, &accepted);
            let env_raw = match catalog.family_of_top_key("env") {
                Some(StorageFamily::CacJson) => cac_doc,
                _ => settings_doc,
            };
            if let Some(raw) = env_raw {
                self.collect_env(catalog, source, raw, &layer_diagnostics);
            }
        }
        self.diagnostics.extend(layer_diagnostics);
        Ok(())
    }

    fn collect_env(
        &mut self,
        catalog: &FieldCatalog,
        source: ConfigSource,
        raw: &Document,
        layer_diagnostics: &[FieldDiagnostic],
    ) {
        if catalog.owner_of("env").is_some()
            && !layer_diagnostics
                .iter()
                .any(|d| d.path.is_empty() || d.path == "env" || d.path.starts_with("env."))
        {
            merge_environment(&mut self.environment, raw, source, &mut self.diagnostics);
        }
    }
}
