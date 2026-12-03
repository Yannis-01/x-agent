use super::document::remove;
use super::*;
use configuration_and_feature_flags_contracts::settings::PathValues;
use configuration_and_feature_flags_contracts::settings::SettingsValue as Value;

impl FieldCatalog {
    /// Collect all conversions against the same unmodified layer before applying any of them.
    pub fn migrate(
        &self,
        source: ConfigSource,
        original: &Document,
    ) -> Result<Document, SettingsError> {
        let mut writes: BTreeMap<String, Value> = BTreeMap::new();
        let mut deletes = BTreeSet::new();
        for r in self.registrations.values() {
            let Some(rule) = &r.compat else { continue };
            let pairs: Vec<_> = rule
                .path_pairs
                .iter()
                .map(|(old, new)| PathValues {
                    old_path: old,
                    new_path: new,
                    old_value: r.legacy_value(old, get(original, old)),
                    new_value: get(original, new),
                })
                .collect();
            for pair in &pairs {
                for (i, _) in pair.old_path.match_indices('.') {
                    let ancestor = &pair.old_path[..i];
                    if get(original, ancestor).is_some_and(Value::is_null)
                        && !below(pair.new_path, ancestor)
                    {
                        return Err(SettingsError::InvalidRequest(format!(
                            "Cannot migrate the inheritance mask at {ancestor} without changing its extent"
                        )));
                    }
                }
            }
            if !pairs.iter().any(|v| v.old_value.is_some()) {
                continue;
            }
            for edit in (rule.convert)(source, &pairs)? {
                let pair = pairs
                    .iter()
                    .find(|p| {
                        p.old_path == edit.from && p.new_path == edit.to && p.old_value.is_some()
                    })
                    .ok_or_else(|| {
                        SettingsError::InvalidRequest(
                            "A compatibility callback proposed an undeclared edit".into(),
                        )
                    })?;
                if let Ok(target) =
                    configuration_and_feature_flags_contracts::settings::WritableSource::try_from(
                        source,
                    )
                {
                    let entry = self
                        .entries
                        .values()
                        .find(|e| e.storage == edit.to && e.owner == r.owner)
                        .ok_or_else(|| {
                            SettingsError::InvalidRequest("Undeclared migration target".into())
                        })?;
                    if self.entries.values().any(|e| {
                        (e.path == entry.path || below(&entry.path, &e.path))
                            && e.field
                                .writable
                                .as_ref()
                                .is_some_and(|allowed| !allowed.contains(&target))
                    }) {
                        return Err(SettingsError::InvalidTarget(format!(
                            "Cannot migrate {} in {source:?}",
                            entry.path
                        )));
                    }
                }
                if writes
                    .keys()
                    .any(|path| below(path, &edit.to) || below(&edit.to, path))
                {
                    return Err(SettingsError::InvalidRequest(format!(
                        "Overlapping migration edits at {}",
                        edit.to
                    )));
                }
                if pair.new_value.is_some_and(|v| v != &edit.value) {
                    return Err(SettingsError::InvalidRequest(format!(
                        "Cannot replace an explicit current value at {}",
                        edit.to
                    )));
                }
                if writes.get(&edit.to).is_some_and(|v| v != &edit.value) {
                    return Err(SettingsError::InvalidRequest(format!(
                        "Conflicting migration values at {}",
                        edit.to
                    )));
                }
                deletes.insert(edit.from);
                writes.insert(edit.to, edit.value);
            }
        }
        let mut candidate = original.clone();
        for old in deletes {
            remove(&mut candidate, &old);
        }
        for (path, value) in writes {
            put(&mut candidate, &path, value)?;
        }
        Ok(candidate)
    }
}
