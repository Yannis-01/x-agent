use super::catalog::{FieldCatalog, merge_layer};
use super::workspace::Input;
use super::{Disk, SnapshotEntry, canonical};
use core_contracts::settings::*;

pub(super) fn build(entry: &SnapshotEntry) -> Result<WorkspaceConfigView, SettingsError> {
    let mut effective = Document::new();
    let mut layers = Vec::with_capacity(entry.workspace.layers.len());
    let mut diagnostics = Vec::new();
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
                project(
                    &entry.catalog,
                    source,
                    &defaults,
                    canonical::layer_hash(&defaults)?,
                    &mut layer,
                    &mut effective,
                    &mut diagnostics,
                    false,
                )?;
            }
            Input::Flag => {
                if let Some(raw) = entry.workspace.binding.flag_document.as_ref() {
                    project(
                        &entry.catalog,
                        source,
                        raw,
                        canonical::layer_hash(raw)?,
                        &mut layer,
                        &mut effective,
                        &mut diagnostics,
                        true,
                    )?;
                }
            }
            Input::Disabled => layer.status = LayerStatus::Disabled,
            Input::Missing => (),
            Input::File(file) => {
                let record = &entry.records[file.target.path()];
                if let Some(message) = &record.diagnostic {
                    diagnostics.push(issue(source, message));
                }
                match &record.disk {
                    Disk::Present(raw, hash) => {
                        project(
                            &entry.catalog,
                            source,
                            raw,
                            hash.clone(),
                            &mut layer,
                            &mut effective,
                            &mut diagnostics,
                            true,
                        )?;
                    }
                    Disk::Missing if file.can_write() => {
                        layer.hash = Some(canonical::missing_hash())
                    }
                    Disk::Missing => (),
                    Disk::Invalid(message) => {
                        layer.status = LayerStatus::Invalid;
                        diagnostics.push(issue(source, message));
                    }
                }
            }
        }
        layers.push(layer);
    }
    diagnostics.extend(entry.catalog.effective_diagnostics(&effective));
    let effective_hash = canonical::effective_hash(&effective)?;
    Ok(WorkspaceConfigView {
        effective,
        effective_hash,
        layers,
        diagnostics,
    })
}

fn issue(source: ConfigSource, message: &str) -> FieldDiagnostic {
    FieldDiagnostic {
        source: Some(source),
        path: String::new(),
        message: message.to_owned(),
    }
}

#[allow(clippy::too_many_arguments)]
fn project(
    catalog: &FieldCatalog,
    source: ConfigSource,
    raw: &Document,
    hash: LayerHash,
    layer: &mut ConfigLayer,
    effective: &mut Document,
    diagnostics: &mut Vec<FieldDiagnostic>,
    migrate: bool,
) -> Result<(), SettingsError> {
    layer.hash = Some(hash);
    let logical = if migrate {
        match catalog.migrate(source, raw) {
            Ok(value) => value,
            Err(err) => {
                diagnostics.push(issue(source, &err.to_string()));
                if source == ConfigSource::Flag {
                    layer.status = LayerStatus::Invalid;
                    layer.values = Some(catalog.project(source, raw).values);
                    return Ok(());
                }
                raw.clone()
            }
        }
    } else {
        raw.clone()
    };
    let projection = catalog.project(source, &logical);
    layer.values = Some(projection.values);
    layer.status = if projection.invalid {
        LayerStatus::Invalid
    } else {
        LayerStatus::Included
    };
    diagnostics.extend(projection.diagnostics);
    if !projection.invalid {
        merge_layer(effective, &projection.accepted);
    }
    Ok(())
}
