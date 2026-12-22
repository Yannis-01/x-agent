//! Immutable field catalog snapshots are shared while layer views are built.
mod changes;
mod document;
mod projection;
mod protection;
mod schema;
mod shape_projection;
pub use document::merge_layer;
pub use projection::LayerProjection;
pub use schema::SchemaKind;

use super::validation::validate_registration;

use configuration_and_feature_flags_contracts::settings::{
    ConfigSource, Document, FieldSpec, FieldType, Registration, SettingsError, SettingsMutation,
    StorageFamily, WritableSource,
};
use document::{below, check_path, child, get, put, top_segment};
use std::collections::{BTreeMap, BTreeSet};

pub const BUILTIN_OWNER: &str = "__builtin_cac_json__";

/// Request routing and session context are never settings.
pub(crate) fn is_config_context(key: &str) -> bool {
    matches!(
        key,
        "scope" | "patch" | "directory" | "workspace" | "sessionID" | "sessionId" | "session_id"
    )
}

#[derive(Clone, Debug)]
struct Entry {
    owner: String,
    path: String,
    storage: String,
    family: StorageFamily,
    readable: Option<Vec<ConfigSource>>,
    shared: bool,
    field: FieldSpec,
    private: bool,
}

impl Entry {
    fn allows_read(&self, source: ConfigSource) -> bool {
        if self.family == StorageFamily::CacJson
            && matches!(
                source,
                ConfigSource::UserLocal | ConfigSource::Additional | ConfigSource::Flag
            )
        {
            return false;
        }
        self.readable
            .as_ref()
            .is_none_or(|sources| source == ConfigSource::Plugin || sources.contains(&source))
    }
}

#[derive(Clone, Default, Debug)]
pub struct FieldCatalog {
    entries: BTreeMap<String, Entry>,
    registrations: BTreeMap<String, Registration>,
}

fn builtin_cac_json_fields() -> Vec<FieldSpec> {
    let user_only = [WritableSource::User];
    let obs_sources = [
        WritableSource::User,
        WritableSource::Project,
        WritableSource::Local,
    ];
    vec![
        FieldSpec::object("projects")
            .open()
            .in_cac_json()
            .only_in(user_only)
            .shared(),
        FieldSpec::string("theme")
            .in_cac_json()
            .only_in(user_only)
            .shared(),
        FieldSpec::boolean("verbose")
            .in_cac_json()
            .only_in(user_only)
            .shared(),
        FieldSpec::string("editorMode")
            .in_cac_json()
            .only_in(user_only)
            .shared(),
        FieldSpec::new("showCacheStats", FieldType::Any)
            .in_cac_json()
            .only_in(user_only)
            .shared(),
        FieldSpec::boolean("showExpandedTodos")
            .in_cac_json()
            .only_in(user_only)
            .shared(),
        FieldSpec::boolean("copyFullResponse")
            .in_cac_json()
            .only_in(user_only)
            .shared(),
        FieldSpec::boolean("autoUpdates")
            .in_cac_json()
            .only_in(user_only)
            .shared(),
        FieldSpec::boolean("fileCheckpointingEnabled")
            .in_cac_json()
            .only_in(user_only)
            .shared(),
        FieldSpec::object("obs")
            .open()
            .in_cac_json()
            .only_in(obs_sources)
            .shared()
            .properties([
                FieldSpec::string("host"),
                FieldSpec::integer("port").range(1.0, 65535.0),
                FieldSpec::string("displayUrl"),
            ]),
    ]
}

impl FieldCatalog {
    pub fn with_builtins() -> Self {
        let mut catalog = Self::default();
        catalog
            .register(Registration::new(BUILTIN_OWNER, builtin_cac_json_fields()))
            .expect("built-in .cac.json fields must be valid");
        catalog
    }

    pub fn register(&mut self, registration: Registration) -> Result<bool, SettingsError> {
        if registration.owner.is_empty() || registration.fields.is_empty() {
            return Err(SettingsError::InvalidRequest(
                "A plugin id and field declarations are required".into(),
            ));
        }
        if let Some(old) = self.registrations.get(&registration.owner) {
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
        if registration.owner != BUILTIN_OWNER {
            let claimed: BTreeSet<&str> = registration
                .fields
                .iter()
                .filter(|f| f.storage_family == StorageFamily::CacJson && !f.path.contains('.'))
                .flat_map(|f| {
                    std::iter::once(top_segment(&f.path))
                        .chain(f.stored_at.as_deref().map(top_segment))
                })
                .collect();
            let has_exact_builtin_top =
                candidate.registrations.get(BUILTIN_OWNER).is_some_and(|r| {
                    r.fields
                        .iter()
                        .any(|f| claimed.contains(top_segment(&f.path)))
                });
            if has_exact_builtin_top {
                candidate.entries.retain(|_, e| {
                    !(e.owner == BUILTIN_OWNER
                        && (claimed.contains(top_segment(&e.path))
                            || claimed.contains(top_segment(&e.storage))))
                });
                if let Some(builtin) = candidate.registrations.get_mut(BUILTIN_OWNER) {
                    builtin
                        .fields
                        .retain(|f| !claimed.contains(top_segment(&f.path)));
                    if builtin.fields.is_empty() {
                        candidate.registrations.remove(BUILTIN_OWNER);
                    }
                }
            }
        }
        for field in &registration.fields {
            candidate.insert_field(&registration.owner, field, "", "", None, None, false, false)?;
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

    #[allow(clippy::too_many_arguments)]
    fn insert_field(
        &mut self,
        owner: &str,
        field: &FieldSpec,
        parent: &str,
        storage_parent: &str,
        parent_family: Option<StorageFamily>,
        parent_readable: Option<&[ConfigSource]>,
        parent_shared: bool,
        private: bool,
    ) -> Result<(), SettingsError> {
        check_path(&field.path)?;
        let path = child(parent, &field.path);
        let storage = field
            .stored_at
            .clone()
            .unwrap_or_else(|| child(storage_parent, &field.path));
        check_path(&storage)?;
        let family = match parent_family {
            Some(pf) => {
                if field.storage_family != StorageFamily::Settings && field.storage_family != pf {
                    return Err(SettingsError::InvalidRequest(format!(
                        "{path} cannot use a different storage family than its parent"
                    )));
                }
                pf
            }
            None => field.storage_family,
        };
        if family == StorageFamily::CacJson
            && field
                .writable
                .as_ref()
                .is_some_and(|w| w.contains(&WritableSource::UserLocal))
        {
            return Err(SettingsError::InvalidTarget(format!(
                "{path} in .cac.json cannot declare UserLocal as writable"
            )));
        }
        let readable = match (&field.readable, parent_readable) {
            (Some(fr), Some(pr)) => {
                if fr.iter().any(|s| !pr.contains(s)) {
                    return Err(SettingsError::InvalidRequest(format!(
                        "{path} cannot widen its parent readable sources"
                    )));
                }
                Some(fr.clone())
            }
            (Some(fr), None) => Some(fr.clone()),
            (None, Some(pr)) => Some(pr.to_vec()),
            (None, None) => None,
        };
        let shared = parent_shared || field.shared;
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
                family,
                readable: readable.clone(),
                shared,
                field: {
                    let mut spec = field.clone();
                    spec.storage_family = family;
                    spec.readable = readable.clone();
                    spec.shared = shared;
                    if spec.kind == FieldType::Any {
                        spec.shape.get_or_insert_with(Default::default);
                    }
                    spec
                },
                private,
            },
        );
        for sub in &field.properties {
            self.insert_field(
                owner,
                sub,
                &path,
                &storage,
                Some(family),
                readable.as_deref(),
                shared,
                private,
            )?;
        }
        Ok(())
    }

    fn check_collisions(&self) -> Result<(), SettingsError> {
        let mut disk: BTreeMap<&str, &Entry> = BTreeMap::new();
        let mut top_logical_family: BTreeMap<&str, (&Entry, StorageFamily)> = BTreeMap::new();
        let mut top_storage_family: BTreeMap<&str, (&Entry, StorageFamily)> = BTreeMap::new();
        for entry in self.entries.values() {
            if let Some((other, family)) =
                top_logical_family.insert(top_segment(&entry.path), (entry, entry.family))
                && family != entry.family
            {
                return Err(conflict(&entry.path, &entry.owner, &other.owner));
            }
            if let Some((other, family)) =
                top_storage_family.insert(top_segment(&entry.storage), (entry, entry.family))
                && family != entry.family
            {
                return Err(conflict(&entry.storage, &entry.owner, &other.owner));
            }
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

    pub fn family_of_top_key(&self, key: &str) -> Option<StorageFamily> {
        self.entries
            .values()
            .find(|e| e.path == key || below(&e.path, key))
            .map(|e| e.family)
    }

    /// Only unclaimed top-level names in user settings can be passed through.
    /// A physical alias, even for a hidden child, reserves its entire disk root.
    pub(in crate::settings) fn global_extension(&self, key: &str) -> bool {
        !key.contains('.')
            && check_path(key).is_ok()
            && !is_config_context(key)
            && !matches!(key, "$schema" | "model" | "provider")
            && !self
                .entries
                .values()
                .any(|entry| top_segment(&entry.path) == key || top_segment(&entry.storage) == key)
    }

    pub fn partition_mutation(
        &self,
        mutation: &SettingsMutation,
    ) -> Result<(Option<SettingsMutation>, Option<SettingsMutation>), SettingsError> {
        match mutation {
            SettingsMutation::Patch(patch) => {
                let mut settings_patch = Document::new();
                let mut cac_patch = Document::new();
                for (key, value) in patch {
                    if key.contains('.') || key.is_empty() {
                        return Err(SettingsError::InvalidRequest(
                            "Use nested objects for patch paths".into(),
                        ));
                    }
                    match self.family_of_top_key(key) {
                        Some(StorageFamily::CacJson) => {
                            cac_patch.insert(key.clone(), value.clone());
                        }
                        Some(StorageFamily::Settings) | None => {
                            settings_patch.insert(key.clone(), value.clone());
                        }
                    }
                }
                Ok((
                    (!settings_patch.is_empty()).then_some(SettingsMutation::Patch(settings_patch)),
                    (!cac_patch.is_empty()).then_some(SettingsMutation::Patch(cac_patch)),
                ))
            }
            SettingsMutation::Edits(edits) => {
                let mut settings_edits = Vec::new();
                let mut cac_edits = Vec::new();
                for edit in edits {
                    let top = match edit {
                        configuration_and_feature_flags_contracts::settings::SettingsEdit::Set { path, .. }
                        | configuration_and_feature_flags_contracts::settings::SettingsEdit::Remove { path } => {
                            check_path(path)?;
                            top_segment(path)
                        }
                        configuration_and_feature_flags_contracts::settings::SettingsEdit::SetPath { segments, .. }
                        | configuration_and_feature_flags_contracts::settings::SettingsEdit::RemovePath { segments } => {
                            if segments.is_empty()
                                || segments
                                    .iter()
                                    .any(|s| s.is_empty() || s.chars().any(char::is_control))
                            {
                                return Err(SettingsError::InvalidRequest(
                                    "Invalid settings path segments".into(),
                                ));
                            }
                            segments[0].as_str()
                        }
                    };
                    match self.family_of_top_key(top) {
                        Some(StorageFamily::CacJson) => cac_edits.push(edit.clone()),
                        Some(StorageFamily::Settings) | None => settings_edits.push(edit.clone()),
                    }
                }
                Ok((
                    (!settings_edits.is_empty()).then_some(SettingsMutation::Edits(settings_edits)),
                    (!cac_edits.is_empty()).then_some(SettingsMutation::Edits(cac_edits)),
                ))
            }
        }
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
