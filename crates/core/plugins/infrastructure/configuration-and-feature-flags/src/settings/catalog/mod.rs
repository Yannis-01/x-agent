//! Immutable field catalog snapshots are shared while layer views are built.
mod changes;
mod document;
mod migration;
mod projection;
mod protection;
mod schema;
mod shape_projection;
pub use document::merge_layer;
pub use projection::LayerProjection;
pub use schema::SchemaKind;

use super::validation::validate_registration;

use configuration_and_feature_flags_contracts::settings::{
    ConfigSource, Document, FieldSpec, FieldType, Registration, SettingsError,
};
use document::{below, check_path, child, get, put};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug)]
struct Entry {
    owner: String,
    path: String,
    storage: String,
    field: FieldSpec,
    private: bool,
}

#[derive(Clone, Default, Debug)]
pub struct FieldCatalog {
    entries: BTreeMap<String, Entry>,
    registrations: BTreeMap<String, Registration>,
}

impl FieldCatalog {
    pub fn register(&mut self, registration: Registration) -> Result<bool, SettingsError> {
        if registration.owner.is_empty() || registration.fields.is_empty() {
            return Err(SettingsError::InvalidRequest(
                "A plugin id and field declarations are required".into(),
            ));
        }
        if let Some(old) = self.registrations.get(&registration.owner) {
            let compat = |r: &Registration| {
                r.compat
                    .as_ref()
                    .map(|v| (v.path_pairs.clone(), v.rule_id.clone()))
            };
            let same_validator = match (&old.validator, &registration.validator) {
                (
                    configuration_and_feature_flags_contracts::settings::FieldValidator::Plugin {
                        rule_id: a,
                        ..
                    },
                    configuration_and_feature_flags_contracts::settings::FieldValidator::Plugin {
                        rule_id: b,
                        ..
                    },
                ) => a == b,
                (a, b) => std::mem::discriminant(a) == std::mem::discriminant(b),
            };
            if old.fields == registration.fields
                && compat(old) == compat(&registration)
                && old.legacy_kinds == registration.legacy_kinds
                && old.public_projection.as_ref().map(|v| &v.0)
                    == registration.public_projection.as_ref().map(|v| &v.0)
                && same_validator
            {
                return Ok(false);
            }
            return Err(conflict(
                &registration.fields[0].path,
                &registration.owner,
                &registration.owner,
            ));
        }
        let mut candidate = self.clone();
        for field in &registration.fields {
            candidate.insert_field(&registration.owner, field, "", "", false)?;
        }
        let private_paths: BTreeSet<_> = candidate
            .entries
            .values()
            .filter(|e| e.owner == registration.owner && e.private)
            .map(|e| e.path.clone())
            .collect();
        for entry in candidate
            .entries
            .values_mut()
            .filter(|e| e.owner == registration.owner)
        {
            entry.private |= entry
                .path
                .match_indices('.')
                .any(|(i, _)| private_paths.contains(&entry.path[..i]));
        }
        let owner = registration.owner.clone();
        candidate.registrations.insert(owner, registration);
        candidate.check_collisions()?;
        *self = candidate;
        Ok(true)
    }

    fn insert_field(
        &mut self,
        owner: &str,
        field: &FieldSpec,
        parent: &str,
        storage_parent: &str,
        private: bool,
    ) -> Result<(), SettingsError> {
        check_path(&field.path)?;
        let path = child(parent, &field.path);
        let storage = field
            .stored_at
            .clone()
            .unwrap_or_else(|| child(storage_parent, &field.path));
        check_path(&storage)?;
        if (!field.properties.is_empty() || field.open) && field.kind != FieldType::Object {
            return Err(SettingsError::InvalidRequest(format!(
                "{path} must declare an object"
            )));
        }
        if !field.has_valid_bounds() {
            return Err(SettingsError::InvalidRequest(format!(
                "Invalid numeric bounds for {path}"
            )));
        }
        if let Some(entry) = self.entries.get(&path) {
            return Err(conflict(&path, owner, &entry.owner));
        }
        let private = private || field.private;
        self.entries.insert(
            path.clone(),
            Entry {
                owner: owner.into(),
                path: path.clone(),
                storage: storage.clone(),
                field: {
                    let mut spec = field.clone();
                    if spec.kind == FieldType::Any {
                        spec.shape.get_or_insert_with(Default::default);
                    }
                    spec
                },
                private,
            },
        );
        for sub in &field.properties {
            self.insert_field(owner, sub, &path, &storage, private)?;
        }
        Ok(())
    }

    fn check_collisions(&self) -> Result<(), SettingsError> {
        let mut disk: BTreeMap<&str, &Entry> = BTreeMap::new();
        for entry in self.entries.values() {
            for (path, other) in &self.entries {
                if below(&entry.path, path)
                    && (other.owner != entry.owner || other.field.kind != FieldType::Object)
                {
                    return Err(conflict(&entry.path, &entry.owner, &other.owner));
                }
            }
            if let Some(other) = disk.insert(&entry.storage, entry) {
                return Err(conflict(&entry.storage, &entry.owner, &other.owner));
            }
        }
        for r in self.registrations.values() {
            if let Some(c) = &r.compat {
                let mut seen = BTreeSet::new();
                for (from, to) in &c.path_pairs {
                    check_path(from)?;
                    check_path(to)?;
                    let dest = self
                        .entries
                        .values()
                        .find(|e| e.storage == *to && e.owner == r.owner)
                        .ok_or_else(|| {
                            SettingsError::InvalidRequest(format!(
                                "Undeclared migration destination {to}"
                            ))
                        })?;
                    if from == to || !seen.insert(from) {
                        return Err(SettingsError::InvalidRequest(format!(
                            "Ambiguous old path {from}"
                        )));
                    }
                    if let Some(other) = disk.get(from.as_str()) {
                        if other.owner != r.owner
                            || !r
                                .legacy_kinds
                                .get(from)
                                .is_some_and(|kind| !kind.overlaps(other.field.kind))
                        {
                            return Err(conflict(from, &r.owner, &other.owner));
                        }
                    } else {
                        disk.insert(from, dest);
                    }
                }
            }
        }
        for r in self.registrations.values() {
            if let Some(rule) = &r.compat {
                if r.legacy_kinds
                    .keys()
                    .any(|p| !rule.path_pairs.iter().any(|(old, _)| p == old))
                {
                    return Err(SettingsError::InvalidRequest(
                        "Undeclared legacy type discriminator".into(),
                    ));
                }
                for (old, _) in &rule.path_pairs {
                    if disk.keys().any(|p| below(p, old)) {
                        return Err(SettingsError::InvalidRequest(format!(
                            "Historical path {old} overlaps a registered storage subtree"
                        )));
                    }
                }
            }
        }
        for (&path, entry) in &disk {
            if let Some(other) = self.entries.values().find(|e| {
                entry.owner != e.owner
                    && (path == e.path || below(path, &e.path) || below(&e.path, path))
            }) {
                return Err(conflict(path, &entry.owner, &other.owner));
            }
            for ancestor in path.match_indices('.').map(|(i, _)| &path[..i]) {
                if let Some(other) = disk.get(ancestor)
                    && (entry.owner != other.owner
                        || other.field.kind != FieldType::Object
                        || !below(&entry.path, &other.path))
                {
                    return Err(conflict(path, &entry.owner, &other.owner));
                }
            }
        }
        Ok(())
    }

    pub fn owner_of(&self, path: &str) -> Option<&str> {
        self.covering_entry(path)
            .map(|e| e.owner.as_str())
            .or_else(|| {
                let mut owners = self
                    .entries
                    .values()
                    .filter(|e| below(&e.path, path))
                    .map(|e| e.owner.as_str());
                let first = owners.next()?;
                owners.all(|o| o == first).then_some(first)
            })
    }

    fn covering_entry(&self, path: &str) -> Option<&Entry> {
        if let Some(e) = self.entries.get(path) {
            return Some(e);
        }
        for (i, _) in path.rmatch_indices('.') {
            if let Some(e) = self.entries.get(&path[..i]) {
                return e.field.open.then_some(e);
            }
        }
        None
    }

    /// Defaults use the current physical layout, like the other inputs to the hashing pipeline.
    pub fn defaults(&self) -> Document {
        let mut logical = Document::new();
        for entry in self.entries.values() {
            if let Some(value) = &entry.field.default {
                let _ = put(&mut logical, &entry.path, value.clone());
            }
        }
        let mut out = Document::new();
        for entry in self.entries.values() {
            let Some(value) = get(&logical, &entry.path) else {
                continue;
            };
            if let Some(object) = value
                .as_object()
                .filter(|_| entry.field.kind == FieldType::Object)
            {
                let mut extras = object.clone();
                for sub in self
                    .entries
                    .values()
                    .filter(|sub| below(&sub.path, &entry.path))
                {
                    document::remove(&mut extras, &sub.path[entry.path.len() + 1..]);
                }
                if object.is_empty() || !extras.is_empty() {
                    let _ = put(
                        &mut out,
                        &entry.storage,
                        configuration_and_feature_flags_contracts::settings::SettingsValue::Object(
                            extras,
                        ),
                    );
                }
            } else {
                let _ = put(&mut out, &entry.storage, value.clone());
            }
        }
        out
    }

    pub fn registrations(&self) -> impl Iterator<Item = &Registration> {
        self.registrations.values()
    }
}

fn conflict(path: &str, requester: &str, other: &str) -> SettingsError {
    SettingsError::FieldOwnershipConflict {
        path: path.into(),
        requested_owner: requester.into(),
        registered_owner: other.into(),
    }
}
