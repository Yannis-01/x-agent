use super::catalog::{FieldCatalog, merge_layer};
use super::environment::{merge_environment, session_env};
use super::workspace::Input;
use super::{Disk, SnapshotEntry, canonical};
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

pub(super) fn build(entry: &SnapshotEntry) -> Result<Snapshot, SettingsError> {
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
                combined.project(
                    &entry.catalog,
                    &mut layer,
                    &defaults,
                    canonical::layer_hash(&defaults)?,
                );
            }
            Input::Flag => {
                if let Some(raw) = &entry.workspace.binding.flag_document {
                    combined.project(&entry.catalog, &mut layer, raw, canonical::layer_hash(raw)?);
                }
            }
            Input::Disabled => layer.status = LayerStatus::Disabled,
            Input::Missing => (),
            Input::File(file) => {
                let record = &entry.records[file.target.path()];
                if let Some(message) = &record.diagnostic {
                    combined.issue(source, message);
                }
                match &record.disk {
                    Disk::Present(raw, hash) => {
                        combined.project(&entry.catalog, &mut layer, raw, *hash)
                    }
                    Disk::Missing if file.can_write() => {
                        layer.hash = Some(canonical::missing_hash())
                    }
                    Disk::Missing => (),
                    Disk::Invalid(message) => {
                        layer.status = LayerStatus::Invalid;
                        combined.issue(source, message);
                    }
                }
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

impl Accumulator {
    fn issue(&mut self, source: ConfigSource, message: &str) {
        self.diagnostics.push(FieldDiagnostic {
            source: Some(source),
            path: String::new(),
            message: message.to_owned(),
        });
    }

    fn project(
        &mut self,
        catalog: &FieldCatalog,
        layer: &mut ConfigLayer,
        raw: &Document,
        hash: LayerHash,
    ) {
        let source = layer.source;
        layer.hash = Some(hash);
        let logical = if source == ConfigSource::Plugin {
            raw.clone()
        } else {
            match catalog.migrate(source, raw) {
                Ok(value) => value,
                Err(error) => {
                    self.issue(source, &error.to_string());
                    if source == ConfigSource::Flag {
                        layer.status = LayerStatus::Invalid;
                        layer.values = Some(catalog.project(source, raw).values);
                        return;
                    }
                    raw.clone()
                }
            }
        };
        let projection = catalog.project(source, &logical);
        layer.values = Some(projection.values);
        layer.status = if projection.invalid {
            LayerStatus::Invalid
        } else {
            LayerStatus::Included
        };
        if !projection.invalid {
            merge_layer(&mut self.effective, &projection.accepted);
            if catalog.owner_of("env").is_some()
                && !projection
                    .diagnostics
                    .iter()
                    .any(|d| d.path.is_empty() || d.path == "env" || d.path.starts_with("env."))
            {
                merge_environment(
                    &mut self.environment,
                    &logical,
                    source,
                    &mut self.diagnostics,
                );
            }
        }
        self.diagnostics.extend(projection.diagnostics);
    }
}
