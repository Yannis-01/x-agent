use super::document::{merge_value, remove, remove_at_segments, set_at_segments};
use super::projection::OwnerView;
use super::*;
use configuration_and_feature_flags_contracts::settings::SettingsValue as Value;
use configuration_and_feature_flags_contracts::settings::{
    SettingsEdit, SettingsMutation, WritableSource,
};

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
                        SettingsEdit::SetPath { segments, value } => {
                            change.set_path(segments, value)?
                        }
                        SettingsEdit::RemovePath { segments } => change.remove_path(segments)?,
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
        self.validate_change_as(source, original, mutation, None)
    }

    pub fn validate_change_as(
        &self,
        source: WritableSource,
        original: &Document,
        mutation: &SettingsMutation,
        owner_scope: Option<&str>,
    ) -> Result<(), SettingsError> {
        let change = self.change(source, original, mutation, owner_scope)?;
        let mut diagnostics = Vec::new();
        let owners: BTreeSet<_> = change
            .touched
            .iter()
            .filter_map(|p| self.owner_of(p))
            .collect();
        for owner in owners {
            let r = &self.registrations[owner];
            let is_owner = owner_scope == Some(owner);
            if !is_owner
                && self.entries.values().any(|e| {
                    e.owner == owner
                        && e.private
                        && change
                            .touched
                            .iter()
                            .any(|p| p == &e.path || below(p, &e.path))
                })
            {
                return Err(SettingsError::InvalidRequest(
                    "A private setting cannot be edited through this endpoint".into(),
                ));
            }
            let before = self.owner_view(r, original, OwnerView::All);
            let after = self.owner_view(r, &change.candidate, OwnerView::All);
            if !is_owner
                && self.changes_protected_data(r, original, &change.candidate, &before, &after)
            {
                return Err(SettingsError::InvalidRequest(
                    "The edit would change private settings".into(),
                ));
            }
            let kind = Some(source.into());
            let before_issues = validate_registration(r, kind, &before)?;
            for mut issue in validate_registration(r, kind, &after)? {
                if !before_issues.contains(&issue)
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

impl Change<'_> {
    fn check(&self, path: &str) -> Result<&Entry, SettingsError> {
        check_path(path)?;
        let entry = self.catalog.covering_entry(path).ok_or_else(|| {
            SettingsError::InvalidRequest(format!("Unregistered settings path {path}"))
        })?;
        if self
            .owner
            .is_some_and(|owner| owner != entry.owner && !entry.shared)
        {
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

    /// Open extensions may not address another logical field through its current disk name.
    fn reserved(&self, ancestor: &str, disk: &str) -> bool {
        let overlaps = |p: &str| p == disk || below(p, disk) || below(disk, p);
        self.catalog
            .entries
            .values()
            .any(|e| !below(ancestor, &e.path) && e.path != ancestor && overlaps(&e.storage))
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
        let open = e.field.open;
        let storage = e.storage.clone();
        let original = get(&self.candidate, &storage);
        if original.is_some_and(|v| v.is_boolean() || v.is_number() || v.is_string())
            && patched_object(original, patch).is_some()
        {
            // The current object declaration owns a malformed scalar at this exact path.
            // Keep separately stored child fields and replace only that scalar.
            put(
                &mut self.candidate,
                &storage,
                Value::Object(Document::new()),
            )?;
            self.touched.insert(path.into());
        }
        if !open {
            return self.patch(path, patch);
        }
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

    fn resolve_segments(&self, segments: &[String]) -> Result<(&Entry, usize), SettingsError> {
        if segments.is_empty()
            || segments
                .iter()
                .any(|s| s.is_empty() || s.chars().any(char::is_control))
        {
            return Err(SettingsError::InvalidRequest(
                "Invalid settings path segments".into(),
            ));
        }
        let mut logical = String::new();
        let mut matched: Option<(&Entry, usize)> = None;
        for (idx, seg) in segments.iter().enumerate() {
            if seg.contains('.') {
                break;
            }
            logical = child(&logical, seg);
            if let Some(entry) = self.catalog.entries.get(&logical) {
                matched = Some((entry, idx + 1));
            } else if !self.catalog.entries.keys().any(|k| below(k, &logical)) {
                break;
            }
        }
        let Some((entry, matched_len)) = matched else {
            return Err(SettingsError::InvalidRequest(format!(
                "Unregistered settings path {}",
                segments.join(".")
            )));
        };
        if self
            .owner
            .is_some_and(|owner| owner != entry.owner && !entry.shared)
        {
            return Err(SettingsError::InvalidRequest(format!(
                "Settings path {} is owned by {}",
                entry.path, entry.owner
            )));
        }
        for e in self.catalog.entries.values().filter(|e| {
            e.path == entry.path
                || below(&entry.path, &e.path)
                || (matched_len == segments.len() && below(&e.path, &entry.path))
        }) {
            if e.field
                .writable
                .as_ref()
                .is_some_and(|sources| !sources.contains(&self.source))
            {
                return Err(SettingsError::InvalidTarget(format!(
                    "{} cannot be changed in {:?}",
                    segments.join("."),
                    self.source
                )));
            }
        }
        if matched_len < segments.len() {
            if entry.field.kind != FieldType::Object || !entry.field.open {
                return Err(SettingsError::InvalidRequest(format!(
                    "Unregistered settings path {}",
                    segments.join(".")
                )));
            }
            let first_tail = &segments[matched_len];
            if !first_tail.contains('.')
                && self.reserved(&entry.path, &child(&entry.storage, first_tail))
            {
                return Err(SettingsError::InvalidRequest(format!(
                    "Reserved storage path at {}",
                    segments.join(".")
                )));
            }
        }
        Ok((entry, matched_len))
    }

    fn set_path(&mut self, segments: &[String], value: &Value) -> Result<(), SettingsError> {
        let (entry, matched_len) = self.resolve_segments(segments)?;
        let entry_path = entry.path.clone();
        let entry_storage = entry.storage.clone();
        if matched_len == segments.len() {
            return self.set(&entry_path, value);
        }
        set_at_segments(
            &mut self.candidate,
            &entry_storage,
            &segments[matched_len..],
            value.clone(),
        )?;
        self.touched.insert(entry_path);
        Ok(())
    }

    fn remove_path(&mut self, segments: &[String]) -> Result<(), SettingsError> {
        let (entry, matched_len) = self.resolve_segments(segments)?;
        let entry_path = entry.path.clone();
        let entry_storage = entry.storage.clone();
        if matched_len == segments.len() {
            return self.clear(&entry_path);
        }
        remove_at_segments(
            &mut self.candidate,
            &entry_storage,
            &segments[matched_len..],
        );
        self.touched.insert(entry_path);
        Ok(())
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
        for physical in storages.iter() {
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
        for physical in storages.iter() {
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
            value => merge_value(updated.entry(key.to_owned()).or_insert(Value::Null), value),
        }
    }
    (previous.is_some_and(Value::is_object) || patch.is_empty() || !updated.is_empty())
        .then_some(Value::Object(updated))
}
