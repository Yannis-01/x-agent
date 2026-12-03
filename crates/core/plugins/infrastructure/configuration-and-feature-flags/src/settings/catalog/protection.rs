//! Protect private storage and redacted values when the public adapter validates an edit.
use super::document::remove;
use super::projection::OwnerView;
use super::*;
use configuration_and_feature_flags_contracts::settings::SettingsValue as Value;

impl FieldCatalog {
    pub(super) fn changes_protected_data(
        &self,
        r: &Registration,
        original: &Document,
        candidate: &Document,
        before: &Document,
        after: &Document,
    ) -> bool {
        self.protected_storage_changed(r, original, candidate)
            || self.protected_view(r, original, before) != self.protected_view(r, candidate, after)
    }

    fn protected_storage_changed(
        &self,
        r: &Registration,
        before: &Document,
        after: &Document,
    ) -> bool {
        for e in self.entries.values().filter(|e| e.owner == r.owner) {
            if e.private {
                let current = |doc: &Document| {
                    let value = get(doc, &e.storage);
                    !r.legacy_kinds
                        .get(&e.storage)
                        .is_some_and(|kind| value.is_some_and(|v| kind.accepts(v)))
                };
                if get(before, &e.storage).filter(|_| current(before))
                    != get(after, &e.storage).filter(|_| current(after))
                {
                    return true;
                }
            }
            for (old, _) in r
                .compat
                .iter()
                .flat_map(|rule| &rule.path_pairs)
                .filter(|(_, new)| new == &e.storage)
            {
                let old_value = r.legacy_value(old, get(before, old));
                let new_value = r.legacy_value(old, get(after, old));
                if old_value != new_value
                    && (e.private
                        || old_value.and_then(|v| self.protected_alias(r, e, before, v))
                            != new_value.and_then(|v| self.protected_alias(r, e, after, v)))
                {
                    return true;
                }
            }
            // A mapped child reserves its logical name. A stale value at that name is
            // neither the child's current storage nor an editable extension of its parent.
            for (i, _) in e.path.match_indices('.') {
                let Some(parent) = self.entries.get(&e.path[..i]).filter(|p| p.field.open) else {
                    continue;
                };
                let shadow = format!("{}{}", parent.storage, &e.path[i..]);
                if shadow != e.storage
                    && get(before, &shadow) != get(after, &shadow)
                    && self.unregistered_members(r, &shadow, before)
                        != self.unregistered_members(r, &shadow, after)
                {
                    return true;
                }
            }
        }
        false
    }

    fn unregistered_members(&self, r: &Registration, path: &str, raw: &Document) -> Option<Value> {
        let mut value = get(raw, path)?.clone();
        let current = self.entries.values().map(|e| e.storage.as_str());
        let historical = r
            .compat
            .iter()
            .flat_map(|rule| &rule.path_pairs)
            .filter(|(old, _)| r.legacy_value(old, get(raw, old)).is_some())
            .map(|(old, _)| old.as_str());
        let mut has_children = false;
        for key in current.chain(historical) {
            if key == path {
                return None;
            }
            if below(key, path) {
                has_children = true;
                if let Value::Object(map) = &mut value {
                    remove(map, &key[path.len() + 1..]);
                }
            }
        }
        (!has_children || !value.as_object().is_some_and(Document::is_empty)).then_some(value)
    }

    /// A current value can shadow several old values. Check each changed alias under
    /// the destination's visibility contract before allowing its removal from disk.
    fn protected_alias(
        &self,
        r: &Registration,
        e: &Entry,
        raw: &Document,
        value: &Value,
    ) -> Option<Hidden> {
        let mut document = raw.clone();
        if put(&mut document, &e.storage, value.clone()).is_err() {
            return Some(Hidden::whole(value));
        }
        let blocked_ancestors = e
            .path
            .match_indices('.')
            .map(|(i, _)| &e.path[..i])
            .filter(|p| {
                self.entries
                    .get(*p)
                    .and_then(|parent| Self::stored_value(r, parent, &document))
                    .is_some_and(|v| !v.is_object() && !v.is_null())
            })
            .collect();
        let visible = self.owner_view_except(r, &document, OwnerView::Edit, &blocked_ancestors);
        hidden_fields(value, get(&visible, &e.path))
    }

    fn protected_view(&self, r: &Registration, raw: &Document, all: &Document) -> ProtectedView {
        // A malformed scalar and a child stored at a separate disk path cannot share
        // the same logical JSON object. Compare each without hiding the other.
        let blockers: BTreeSet<&str> = self
            .entries
            .values()
            .filter(|e| e.owner == r.owner && e.field.kind == FieldType::Object)
            .filter(|e| {
                Self::stored_value(r, e, raw).is_some_and(|v| !v.is_object() && !v.is_null())
            })
            .filter(|e| self.entries.keys().any(|path| below(path, &e.path)))
            .map(|e| e.path.as_str())
            .collect();
        let editable = self.owner_view_except(r, raw, OwnerView::Edit, &blockers);
        if blockers.is_empty() {
            return ProtectedView {
                members: hidden_object(all, &editable),
                malformed_parents: BTreeMap::new(),
            };
        }
        let normalized = self.owner_view_except(r, raw, OwnerView::All, &blockers);
        let mut malformed_parents = BTreeMap::new();
        for &path in &blockers {
            let ancestors = blockers
                .iter()
                .copied()
                .filter(|parent| below(path, parent))
                .collect();
            let complete = self.owner_view_except(r, raw, OwnerView::All, &ancestors);
            let editable = self.owner_view_except(r, raw, OwnerView::Edit, &ancestors);
            if let Some(hidden) =
                get(&complete, path).and_then(|v| hidden_fields(v, get(&editable, path)))
            {
                malformed_parents.insert(path.to_owned(), hidden);
            }
        }
        ProtectedView {
            members: hidden_object(&normalized, &editable),
            malformed_parents,
        }
    }
}

#[derive(PartialEq)]
struct ProtectedView {
    members: BTreeMap<String, Hidden>,
    malformed_parents: BTreeMap<String, Hidden>,
}

// A hidden array position and an object member named "0" are different storage paths.
// Recursing into wholly hidden containers lets a visible sibling appear beside the same
// protected value without treating that as a modification.
#[derive(PartialEq)]
enum Hidden {
    Scalar(Value),
    Object(BTreeMap<String, Hidden>),
    Array(BTreeMap<usize, Hidden>),
}

impl Hidden {
    fn whole(raw: &Value) -> Self {
        match raw {
            Value::Object(map) => Self::Object(
                map.iter()
                    .map(|(k, v)| (k.clone(), Self::whole(v)))
                    .collect(),
            ),
            Value::Array(items) => Self::Array(items.iter().map(Self::whole).enumerate().collect()),
            scalar => Self::Scalar(scalar.clone()),
        }
    }
}

fn hidden_object(raw: &Document, visible: &Document) -> BTreeMap<String, Hidden> {
    raw.iter()
        .filter_map(|(key, value)| hidden_fields(value, visible.get(key)).map(|h| (key.clone(), h)))
        .collect()
}

fn hidden_fields(raw: &Value, visible: Option<&Value>) -> Option<Hidden> {
    match (raw, visible) {
        (_, None) => Some(Hidden::whole(raw)),
        (Value::Object(a), Some(Value::Object(b))) => {
            let hidden = hidden_object(a, b);
            (!hidden.is_empty()).then_some(Hidden::Object(hidden))
        }
        (Value::Array(a), Some(Value::Array(b))) if a.len() == b.len() => {
            let hidden: BTreeMap<_, _> = a
                .iter()
                .zip(b)
                .enumerate()
                .filter_map(|(i, (item, visible))| {
                    hidden_fields(item, Some(visible)).map(|v| (i, v))
                })
                .collect();
            (!hidden.is_empty()).then_some(Hidden::Array(hidden))
        }
        (_, Some(public)) if raw != public => Some(Hidden::whole(raw)),
        _ => None,
    }
}
