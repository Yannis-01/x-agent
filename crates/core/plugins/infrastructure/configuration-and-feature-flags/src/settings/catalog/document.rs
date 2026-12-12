use crate::settings::canonical::canonical_value;
use configuration_and_feature_flags_contracts::settings::SettingsValue as Value;
use configuration_and_feature_flags_contracts::settings::{Document, SettingsError};
use std::collections::BTreeSet;

pub(super) fn check_path(path: &str) -> Result<(), SettingsError> {
    if path.is_empty()
        || path
            .split('.')
            .any(|k| k.is_empty() || k.chars().any(char::is_control))
    {
        return Err(SettingsError::InvalidRequest(format!(
            "Invalid settings path {path:?}"
        )));
    }
    Ok(())
}
pub(super) fn child(parent: &str, key: &str) -> String {
    if parent.is_empty() {
        key.to_owned()
    } else {
        format!("{parent}.{key}")
    }
}
pub(super) fn below(path: &str, parent: &str) -> bool {
    path.strip_prefix(parent)
        .is_some_and(|s| s.starts_with('.'))
}
pub(super) fn top_segment(path: &str) -> &str {
    path.split('.').next().unwrap_or(path)
}
pub(super) fn get<'a>(doc: &'a Document, path: &str) -> Option<&'a Value> {
    let mut keys = path.split('.');
    let mut value = doc.get(keys.next()?)?;
    for key in keys {
        value = value.as_object()?.get(key)?;
    }
    Some(value)
}
pub(super) fn put(doc: &mut Document, path: &str, value: Value) -> Result<(), SettingsError> {
    let mut rest = path;
    let mut parent = doc;
    while let Some((key, tail)) = rest.split_once('.') {
        parent = parent
            .entry(key.to_owned())
            .or_insert_with(|| Value::Object(Document::new()))
            .as_object_mut()
            .ok_or_else(|| {
                SettingsError::InvalidRequest(format!("A non-object ancestor blocks {path}"))
            })?;
        rest = tail;
    }
    parent.insert(rest.into(), value);
    Ok(())
}
pub(super) fn set_at_segments(
    doc: &mut Document,
    base_storage: &str,
    tail: &[String],
    value: Value,
) -> Result<(), SettingsError> {
    let mut parent = doc;
    for key in base_storage.split('.') {
        parent = parent
            .entry(key.to_owned())
            .or_insert_with(|| Value::Object(Document::new()))
            .as_object_mut()
            .ok_or_else(|| {
                SettingsError::InvalidRequest(format!(
                    "A non-object ancestor blocks {base_storage}"
                ))
            })?;
    }
    let Some((last, prefix)) = tail.split_last() else {
        return Err(SettingsError::InvalidRequest(
            "Path segments must not be empty".into(),
        ));
    };
    for key in prefix {
        parent = parent
            .entry(key.clone())
            .or_insert_with(|| Value::Object(Document::new()))
            .as_object_mut()
            .ok_or_else(|| {
                SettingsError::InvalidRequest(format!(
                    "A non-object ancestor blocks {base_storage}.{key}"
                ))
            })?;
    }
    parent.insert(last.clone(), value);
    Ok(())
}
pub(super) fn remove_at_segments(doc: &mut Document, base_storage: &str, tail: &[String]) -> bool {
    let Some((last, prefix)) = tail.split_last() else {
        return false;
    };
    let mut parent = doc;
    for key in base_storage.split('.') {
        let Some(next) = parent.get_mut(key).and_then(Value::as_object_mut) else {
            return false;
        };
        parent = next;
    }
    for key in prefix {
        let Some(next) = parent.get_mut(key).and_then(Value::as_object_mut) else {
            return false;
        };
        parent = next;
    }
    parent.remove(last).is_some()
}
pub(super) fn remove(doc: &mut Document, path: &str) -> bool {
    if let Some((head, tail)) = path.split_once('.') {
        if let Some(Value::Object(child)) = doc.get_mut(head)
            && remove(child, tail)
        {
            if child.is_empty() {
                doc.remove(head);
            }
            return true;
        }
        return false;
    }
    doc.remove(path).is_some()
}

pub fn merge_layer(effective: &mut Document, layer: &Document) {
    for (key, value) in layer {
        if value.is_null() {
            effective.remove(key);
        } else {
            merge_value(effective.entry(key.clone()).or_insert(Value::Null), value);
        }
    }
}

pub(super) fn merge_value(target: &mut Value, value: &Value) {
    match value {
        Value::Object(map) => {
            if !target.is_object() {
                *target = Value::Object(Document::new());
            }
            if let Value::Object(current) = target {
                merge_layer(current, map);
            }
        }
        Value::Array(items) => {
            if !target.is_array() {
                *target = Value::Array(Vec::new());
            }
            if let Value::Array(current) = target {
                // Exact decimal comparison must agree with layer hashes, including nested values.
                let key =
                    |v: &Value| canonical_value(v).unwrap_or_else(|_| v.to_string().into_bytes());
                let mut seen = BTreeSet::new();
                current.retain(|value| seen.insert(key(value)));
                for item in items {
                    if seen.insert(key(item)) {
                        current.push(item.clone());
                    }
                }
            }
        }
        other => *target = other.clone(),
    }
}
