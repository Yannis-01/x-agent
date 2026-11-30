use super::document::{merge_value, remove};
use super::*;
use core_contracts::settings::{SettingsEdit, SettingsMutation, WritableSource};
use serde_json::Value;

struct Change<'a> {
    catalog: &'a FieldCatalog,
    owner: Option<&'a str>,
    source: WritableSource,
    candidate: Document,
    touched: BTreeSet<String>,
}

impl FieldCatalog {
    fn change<'a>(
        &'a self,
        source: WritableSource,
        original: &Document,
        mutation: &SettingsMutation,
        owner: Option<&'a str>,
    ) -> Result<Change<'a>, SettingsError> {
        let mut change = Change {
            catalog: self,
            owner,
            source,
            candidate: original.clone(),
            touched: BTreeSet::new(),
        };
        match mutation {
            SettingsMutation::Patch(patch) => change.patch("", patch)?,
            SettingsMutation::Edits(edits) => {
                for edit in edits {
                    match edit {
                        SettingsEdit::Set { path, value } => change.set(path, value)?,
                        SettingsEdit::Remove { path } => change.clear(path)?,
                    }
                }
            }
        }
        Ok(change)
    }

    pub fn apply(
        &self,
        source: WritableSource,
        original: &Document,
        mutation: &SettingsMutation,
        owner: Option<&str>,
    ) -> Result<Document, SettingsError> {
        Ok(self.change(source, original, mutation, owner)?.candidate)
    }

    /// Called by SDK/administrative adapters outside the storage critical section.
    pub fn validate_change(
        &self,
        source: WritableSource,
        original: &Document,
        mutation: &SettingsMutation,
    ) -> Result<(), SettingsError> {
        let change = self.change(source, original, mutation, None)?;
        let mut diagnostics = Vec::new();
        let owners: BTreeSet<_> = change
            .touched
            .iter()
            .filter_map(|p| self.owner_of(p))
            .collect();
        for owner in owners {
            let r = &self.registrations[owner];
            if self.entries.values().any(|e| {
                e.owner == owner
                    && e.private
                    && change
                        .touched
                        .iter()
                        .any(|p| p == &e.path || below(p, &e.path) || below(&e.path, p))
            }) {
                return Err(SettingsError::InvalidRequest(
                    "A private setting cannot be edited through this endpoint".into(),
                ));
            }
            if r.public_projection.is_some()
                || self
                    .entries
                    .values()
                    .any(|e| e.owner == owner && e.field.shape.is_some())
            {
                let hidden = |doc: &Document| {
                    hidden_fields(
                        &Value::Object(self.owner_view(r, doc, true)),
                        Some(&Value::Object(self.owner_view(r, doc, false))),
                    )
                };
                if hidden(original) != hidden(&change.candidate) {
                    return Err(SettingsError::InvalidRequest(
                        "The edit would change private settings".into(),
                    ));
                }
            }
            let kind = Some(source.into());
            let before = r.validate(kind, &self.owner_view(r, original, true))?;
            for mut issue in r.validate(kind, &self.owner_view(r, &change.candidate, true))? {
                if !before.contains(&issue)
                    || issue.path.is_empty()
                    || change
                        .touched
                        .iter()
                        .any(|p| p == &issue.path || below(p, &issue.path) || below(&issue.path, p))
                {
                    issue.source = kind;
                    diagnostics.push(issue);
                }
            }
        }
        if diagnostics.is_empty() {
            Ok(())
        } else {
            Err(SettingsError::Validation(diagnostics))
        }
    }
}

fn hidden_fields(raw: &Value, visible: Option<&Value>) -> Option<Value> {
    match (raw, visible) {
        (_, None) => Some(raw.clone()),
        (Value::Object(a), Some(Value::Object(b))) => {
            let hidden: Document = a
                .iter()
                .filter_map(|(key, value)| {
                    hidden_fields(value, b.get(key)).map(|h| (key.clone(), h))
                })
                .collect();
            (!hidden.is_empty()).then_some(Value::Object(hidden))
        }
        (Value::Array(a), Some(Value::Array(b))) if a.len() == b.len() => {
            let hidden: Document = a
                .iter()
                .zip(b)
                .enumerate()
                .filter_map(|(i, (item, visible))| {
                    hidden_fields(item, Some(visible)).map(|v| (i.to_string(), v))
                })
                .collect();
            (!hidden.is_empty()).then_some(Value::Object(hidden))
        }
        (_, Some(public)) if raw != public => Some(raw.clone()),
        _ => None,
    }
}

impl Change<'_> {
    fn check(&self, path: &str) -> Result<&Entry, SettingsError> {
        check_path(path)?;
        let entry = self.catalog.covering_entry(path).ok_or_else(|| {
            SettingsError::InvalidRequest(format!("Unregistered settings path {path}"))
        })?;
        if self.owner.is_some_and(|owner| owner != entry.owner) {
            return Err(SettingsError::InvalidRequest(format!(
                "Settings path {path} is owned by {}",
                entry.owner
            )));
        }
        for e in self
            .catalog
            .entries
            .values()
            .filter(|e| path == e.path || below(path, &e.path))
        {
            if e.field
                .writable
                .as_ref()
                .is_some_and(|sources| !sources.contains(&self.source))
            {
                return Err(SettingsError::InvalidTarget(format!(
                    "{path} cannot be changed in {:?}",
                    self.source
                )));
            }
        }
        Ok(entry)
    }

    fn physical(&self, path: &str) -> Result<String, SettingsError> {
        let e = self.check(path)?;
        let key = format!("{}{}", e.storage, &path[e.path.len()..]);
        if path != e.path && self.reserved(&e.path, &key) {
            return Err(SettingsError::InvalidRequest(format!(
                "Reserved storage path at {path}"
            )));
        }
        Ok(key)
    }

    /// Open extensions may not address another logical field through its current or old disk name.
    fn reserved(&self, ancestor: &str, disk: &str) -> bool {
        let overlaps = |p: &str| p == disk || below(p, disk) || below(disk, p);
        self.catalog
            .entries
            .values()
            .any(|e| !below(ancestor, &e.path) && e.path != ancestor && overlaps(&e.storage))
            || self.catalog.registrations.values().any(|r| {
                r.compat.as_ref().is_some_and(|rule| {
                    rule.path_pairs.iter().any(|(old, _)| {
                        let current_object = r.legacy_kinds.contains_key(old)
                            && self
                                .catalog
                                .entries
                                .get(ancestor)
                                .is_some_and(|e| e.storage == *old);
                        !current_object && overlaps(old)
                    })
                })
            })
    }

    fn patch(&mut self, parent: &str, patch: &Document) -> Result<(), SettingsError> {
        for (key, value) in patch {
            if key.contains('.') || key.is_empty() {
                return Err(SettingsError::InvalidRequest(
                    "Use nested objects for patch paths".into(),
                ));
            }
            let path = child(parent, key);
            if !self.catalog.entries.contains_key(&path)
                && self.catalog.covering_entry(&path).is_none()
                && self.catalog.entries.keys().any(|s| below(s, &path))
                && let Some(sub) = value.as_object()
            {
                self.patch(&path, sub)?;
                continue;
            }
            let e = self.check(&path)?;
            if value.is_null() {
                self.clear(&path)?;
                continue;
            }
            if e.path == path && e.field.kind == FieldType::Object {
                match value.as_object() {
                    Some(sub) => self.patch_object(&path, sub)?,
                    None => self.set(&path, value)?,
                }
                continue;
            }
            let physical = self.physical(&path)?;
            if let Some(children) = value.as_object() {
                if let Some(updated) = patched_object(get(&self.candidate, &physical), children) {
                    put(&mut self.candidate, &physical, updated)?;
                }
                self.touched.insert(path);
                continue;
            }
            let mut result = get(&self.candidate, &physical)
                .cloned()
                .unwrap_or(Value::Null);
            merge_value(&mut result, value);
            put(&mut self.candidate, &physical, result)?;
            self.touched.insert(path);
        }
        Ok(())
    }

    fn patch_object(&mut self, path: &str, patch: &Document) -> Result<(), SettingsError> {
        let e = self.check(path)?;
        if !e.field.open {
            return self.patch(path, patch);
        }
        let storage = e.storage.clone();
        let mut registered = Document::new();
        let mut extras = Document::new();
        for (key, value) in patch {
            let logical = child(path, key);
            if !key.contains('.')
                && (self.catalog.entries.contains_key(&logical)
                    || self.catalog.entries.keys().any(|p| below(p, &logical)))
            {
                registered.insert(key.clone(), value.clone());
            } else {
                let disk = child(&storage, key);
                if !key.contains('.') && self.reserved(path, &disk) {
                    return Err(SettingsError::InvalidRequest(format!(
                        "Reserved storage path at {logical}"
                    )));
                }
                extras.insert(key.clone(), value.clone());
            }
        }
        if !extras.is_empty() {
            let existing = get(&self.candidate, &storage);
            if existing.is_some_and(|v| !v.is_object()) {
                return Err(SettingsError::InvalidRequest(format!(
                    "Cannot split a non-object at {path}"
                )));
            }
            if let Some(updated) = patched_object(existing, &extras) {
                put(&mut self.candidate, &storage, updated)?;
            }
            self.touched.insert(path.into());
        }
        self.patch(path, &registered)
    }

    fn set(&mut self, path: &str, value: &Value) -> Result<(), SettingsError> {
        self.clear(path)?;
        self.replace_value(path, value)
    }

    /// Write an exact replacement. Children with independent disk paths are assigned separately.
    fn replace_value(&mut self, path: &str, value: &Value) -> Result<(), SettingsError> {
        let declared = self.catalog.entries.get(path);
        let implicit = declared.is_none() && self.catalog.entries.keys().any(|p| below(p, path));
        if implicit
            || declared.is_some_and(|e| e.field.kind == FieldType::Object) && value.is_object()
        {
            let children = value.as_object().ok_or_else(|| {
                SettingsError::InvalidRequest(format!("Expected an object at {path}"))
            })?;
            let open = declared.is_some_and(|e| e.field.open);
            let storage = declared.map(|e| e.storage.clone());
            let mut extras = Document::new();
            for (key, val) in children {
                let nested = child(path, key);
                if !key.contains('.')
                    && (self.catalog.entries.contains_key(&nested)
                        || self.catalog.entries.keys().any(|p| below(p, &nested)))
                {
                    self.replace_value(&nested, val)?;
                } else if let Some(disk) = storage.as_deref().filter(|_| open) {
                    if !key.contains('.') && self.reserved(path, &child(disk, key)) {
                        return Err(SettingsError::InvalidRequest(format!(
                            "Reserved storage path at {nested}"
                        )));
                    }
                    extras.insert(key.clone(), val.clone());
                } else {
                    return Err(SettingsError::InvalidRequest(format!(
                        "Unregistered settings path {nested}"
                    )));
                }
            }
            if let Some(disk) = storage
                && (!extras.is_empty() || children.is_empty())
            {
                let mut existing = get(&self.candidate, &disk)
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                existing.extend(extras);
                put(&mut self.candidate, &disk, Value::Object(existing))?;
            }
        } else {
            let disk = self.physical(path)?;
            put(&mut self.candidate, &disk, value.clone())?;
        }
        Ok(())
    }

    fn clear(&mut self, path: &str) -> Result<(), SettingsError> {
        let e = self.check(path)?;
        let base = self.physical(path)?;
        let owner = e.owner.clone();
        let mut storages = BTreeSet::new();
        storages.insert(base);
        for sub in self
            .catalog
            .entries
            .values()
            .filter(|e| below(&e.path, path))
        {
            self.check(&sub.path)?;
            if sub.owner != owner {
                return Err(SettingsError::InvalidRequest(format!(
                    "Cannot replace multiple owners at {path}"
                )));
            }
            storages.insert(sub.storage.clone());
        }
        let old: Vec<_> = self.catalog.registrations[&owner]
            .compat
            .iter()
            .flat_map(|c| &c.path_pairs)
            .filter(|(old, new)| {
                storages.contains(new)
                    && (!self.catalog.registrations[&owner]
                        .legacy_kinds
                        .contains_key(old)
                        || self.catalog.registrations[&owner]
                            .legacy_value(old, get(&self.candidate, old))
                            .is_some())
            })
            .map(|(old, _)| old.clone())
            .collect();
        for physical in storages.iter().chain(old.iter()) {
            if let Some(value) = get(&self.candidate, physical)
                && !self.removable(physical, value, &owner)
            {
                return Err(SettingsError::InvalidRequest(format!(
                    "Replacing {path} would remove unregistered storage fields"
                )));
            }
            for (i, _) in physical.match_indices('.') {
                let ancestor = &physical[..i];
                if get(&self.candidate, ancestor).is_some_and(|v| !v.is_object())
                    && !storages.contains(ancestor)
                {
                    return Err(SettingsError::InvalidRequest(format!(
                        "Cannot split a parent mask at {ancestor}"
                    )));
                }
            }
        }
        for physical in storages.iter().chain(old.iter()) {
            remove(&mut self.candidate, physical);
        }
        self.touched.insert(path.into());
        Ok(())
    }

    fn removable(&self, physical: &str, value: &Value, owner: &str) -> bool {
        if let Some(e) = self
            .catalog
            .entries
            .values()
            .find(|e| e.storage == physical)
        {
            if e.owner != owner {
                return false;
            }
            if e.field.kind != FieldType::Object || e.field.open {
                return true;
            }
        } else if self.catalog.registrations[owner]
            .compat
            .iter()
            .any(|c| c.path_pairs.iter().any(|(from, _)| from == physical))
        {
            return true;
        } else if !self
            .catalog
            .entries
            .values()
            .any(|e| e.owner == owner && below(&e.storage, physical))
        {
            return self
                .catalog
                .entries
                .values()
                .any(|e| e.owner == owner && e.field.open && below(physical, &e.storage));
        }
        value.as_object().is_none_or(|map| {
            map.iter()
                .all(|(k, v)| !k.contains('.') && self.removable(&child(physical, k), v, owner))
        })
    }
}

// Deleting a missing child must not materialize its ancestors in the source document.
fn patched_object(previous: Option<&Value>, patch: &Document) -> Option<Value> {
    let mut updated = previous
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    for (key, value) in patch {
        match value {
            Value::Null => {
                updated.remove(key);
            }
            Value::Object(children) => {
                if let Some(child) = patched_object(updated.get(key), children) {
                    updated.insert(key.clone(), child);
                }
            }
            value => merge_value(updated.entry(key).or_insert(Value::Null), value),
        }
    }
    (previous.is_some_and(Value::is_object) || patch.is_empty() || !updated.is_empty())
        .then_some(Value::Object(updated))
}
