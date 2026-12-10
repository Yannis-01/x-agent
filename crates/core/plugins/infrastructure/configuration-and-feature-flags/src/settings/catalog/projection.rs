use super::document::remove;
use super::*;
use configuration_and_feature_flags_contracts::settings::FieldDiagnostic;
use configuration_and_feature_flags_contracts::settings::SettingsValue as Value;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum OwnerView {
    All,
    Read,
    Edit,
    ScopedRead { is_owner: bool },
}

impl OwnerView {
    fn include_private(self) -> bool {
        matches!(self, Self::All | Self::ScopedRead { is_owner: true })
    }

    fn redact(self, shared: bool) -> bool {
        match self {
            Self::All | Self::ScopedRead { is_owner: true } => false,
            Self::ScopedRead { is_owner: false } => !shared,
            Self::Read | Self::Edit => true,
        }
    }

    fn run_public_projection(self) -> bool {
        !matches!(self, Self::All | Self::ScopedRead { is_owner: true })
    }
}

#[derive(Debug, Clone, Default)]
pub struct LayerProjection {
    pub values: Document,
    pub accepted: Document,
    pub diagnostics: Vec<FieldDiagnostic>,
    pub invalid: bool,
}

impl FieldCatalog {
    pub fn project(&self, source: ConfigSource, raw: &Document) -> LayerProjection {
        self.project_with_owner(source, raw, None, None)
    }

    pub fn project_with_owner(
        &self,
        source: ConfigSource,
        raw: &Document,
        family: Option<StorageFamily>,
        viewer_owner: Option<&str>,
    ) -> LayerProjection {
        let mut result = LayerProjection::default();
        for r in self.registrations.values() {
            let all = self.owner_view_for(r, source, raw, family, OwnerView::All);
            let view = match viewer_owner {
                Some(viewer) => OwnerView::ScopedRead {
                    is_owner: viewer == r.owner,
                },
                None => OwnerView::Read,
            };
            let visible = self.owner_view_for(r, source, raw, family, view);
            let mut usable = visible.clone();
            if let Ok(issues) = validate_registration(r, Some(source), &all) {
                for mut issue in issues {
                    issue.source = Some(source);
                    if self.owner_of(&issue.path) == Some(&r.owner) {
                        remove(&mut usable, &issue.path);
                    } else {
                        usable.clear();
                    }
                    result.diagnostics.push(issue);
                }
            } else if !all.is_empty() {
                usable.clear();
                for path in all.keys() {
                    result.diagnostics.push(FieldDiagnostic {
                        source: Some(source),
                        path: path.clone(),
                        message: format!("{} has no validator for this setting", r.owner),
                    });
                }
            }
            overlay_projection(&mut result.values, visible);
            overlay_projection(&mut result.accepted, usable);
        }
        if source == ConfigSource::Flag && !result.diagnostics.is_empty() {
            result.invalid = true;
            result.accepted.clear();
        }
        result
    }

    pub fn effective_diagnostics(&self, effective: &Document) -> Vec<FieldDiagnostic> {
        let mut diagnostics = Vec::new();
        for r in self.registrations.values() {
            let mut owned = Document::new();
            for e in self.entries.values().filter(|e| e.owner == r.owner) {
                if let Some(v) = get(effective, &e.path) {
                    let _ = put(&mut owned, &e.path, v.clone());
                }
            }
            diagnostics.extend(
                validate_registration(r, None, &owned)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|mut d| {
                        d.source = None;
                        d
                    }),
            );
        }
        diagnostics
    }

    pub(super) fn owner_view(&self, r: &Registration, raw: &Document, view: OwnerView) -> Document {
        self.owner_view_except(r, None, raw, None, view, &BTreeSet::new())
    }

    pub(super) fn owner_view_for(
        &self,
        r: &Registration,
        source: ConfigSource,
        raw: &Document,
        family: Option<StorageFamily>,
        view: OwnerView,
    ) -> Document {
        self.owner_view_except(r, Some(source), raw, family, view, &BTreeSet::new())
    }

    pub(super) fn owner_view_except(
        &self,
        r: &Registration,
        source: Option<ConfigSource>,
        raw: &Document,
        family: Option<StorageFamily>,
        view: OwnerView,
        omit: &BTreeSet<&str>,
    ) -> Document {
        let include_private = view.include_private();
        let mut out = Document::new();
        let mut collapsed = Vec::new();
        for e in self.entries.values().filter(|e| {
            e.owner == r.owner
                && (include_private || !e.private)
                && family.is_none_or(|f| e.family == f)
                && source.is_none_or(|s| e.allows_read(s))
        }) {
            if omit.contains(e.path.as_str()) {
                let _ = put(&mut out, &e.path, Value::Object(Document::new()));
                continue;
            }
            let value = Self::stored_value(r, e, raw);
            let masked = e.path.match_indices('.').any(|(i, _)| {
                let p = &e.path[..i];
                let physical = self.entries.get(p).map(|a| a.storage.as_str()).unwrap_or(p);
                get(raw, physical).is_some_and(Value::is_null)
            }) || e
                .storage
                .match_indices('.')
                .any(|(i, _)| get(raw, &e.storage[..i]).is_some_and(Value::is_null));
            let mut value = match value {
                Some(Value::Null) if e.field.kind == FieldType::Object => {
                    collapsed.push(e.path.as_str());
                    Value::Object(Document::new())
                }
                Some(Value::Object(data)) if e.field.kind == FieldType::Object => {
                    let mut extras = if e.field.open {
                        data.clone()
                    } else {
                        Document::new()
                    };
                    if e.field.open {
                        for descendant in self
                            .entries
                            .values()
                            .filter(|child| below(&child.storage, &e.storage))
                        {
                            remove(&mut extras, &descendant.storage[e.storage.len() + 1..]);
                        }
                        // A child's logical name belongs to that child even when its actual
                        // storage path is elsewhere.
                        for child in self
                            .entries
                            .values()
                            .filter(|child| below(&child.path, &e.path))
                        {
                            remove(&mut extras, &child.path[e.path.len() + 1..]);
                        }
                    }
                    Value::Object(extras)
                }
                // Invalid containers have no declared public shape. Keep them for the owner's
                // diagnostics without exposing unknown descendants in a public response.
                Some(v)
                    if view.redact(e.shared)
                        && e.field.shape.is_none()
                        && !v.is_null()
                        && ((v.is_object() && e.field.kind != FieldType::Object)
                            || (v.is_array() && e.field.kind != FieldType::Array)
                            || (view != OwnerView::Edit
                                && e.field.kind == FieldType::Object
                                && !v.is_object())) =>
                {
                    continue;
                }
                Some(v) => v.clone(),
                None if masked => Value::Null,
                None => continue,
            };
            if masked && value.is_null() && e.field.kind == FieldType::Object {
                collapsed.push(e.path.as_str());
                value = Value::Object(Document::new());
            }
            if view.redact(e.shared)
                && let Some(shape) = &e.field.shape
            {
                let visible =
                    super::shape_projection::project(shape, &value, view == OwnerView::Edit);
                let Some(visible) = visible else {
                    continue;
                };
                value = visible;
            }
            let _ = put(&mut out, &e.path, value);
        }
        for path in collapsed.into_iter().rev() {
            if get(&out, path)
                .and_then(Value::as_object)
                .is_some_and(|m| m.values().all(Value::is_null))
            {
                let _ = put(&mut out, path, Value::Null);
            }
        }
        if view.run_public_projection()
            && let Some((_, project)) = &r.public_projection
        {
            project(&mut out);
        }
        out
    }

    pub(super) fn stored_value<'a>(
        _r: &Registration,
        e: &Entry,
        raw: &'a Document,
    ) -> Option<&'a Value> {
        get(raw, &e.storage)
    }
}

/// Projections from different owners may share an implicit object prefix.
/// Unlike the effective configuration, explicit nulls remain present in a layer.
fn overlay_projection(target: &mut Document, source: Document) {
    for (k, v) in source {
        match (target.get_mut(&k), v) {
            (Some(Value::Object(a)), Value::Object(b)) => overlay_projection(a, b),
            (_, v) => {
                target.insert(k, v);
            }
        }
    }
}
