//! Project declared nested values for reads and for checking protected data during edits.
use configuration_and_feature_flags_contracts::settings::{
    FieldType, SettingsValue as Value, ValueShape,
};

pub(super) fn project(shape: &ValueShape, value: &Value, edit: bool) -> Option<Value> {
    if shape.is_write_only() {
        return None;
    }
    if value.is_null() {
        return Some(Value::Null);
    }
    if !shape.any_of().is_empty() {
        let matched = shape
            .any_of()
            .iter()
            .filter(|s| s.accepts_layer_value(value))
            .max_by_key(|s| {
                value.as_object().map_or(0, |map| {
                    map.keys()
                        .filter(|key| s.properties().contains_key(*key))
                        .count()
                })
            });
        let mut visible = match matched {
            Some(branch) => project(branch, value, edit),
            None if edit => invalid_union_edit_view(shape, value),
            None => None,
        }?;
        // A union may also declare its own record members or array item shape.
        if !shape.properties().is_empty()
            || shape.additional_properties().is_some()
            || shape.items().is_some()
        {
            let own = project_members(shape, value, edit)?;
            intersect_visible(&mut visible, &own, value, edit);
        }
        return Some(visible);
    }
    project_members(shape, value, edit)
}

fn project_members(shape: &ValueShape, value: &Value, edit: bool) -> Option<Value> {
    match value {
        Value::Object(map) if shape.kind() == Some(FieldType::Object) => {
            let visible = map
                .iter()
                .filter_map(|(key, value)| {
                    let declared = shape.properties().get(key);
                    let child = declared.or(shape.additional_properties())?;
                    if declared.is_none() && child.kind().is_none() && sensitive_extension_key(key)
                    {
                        return None;
                    }
                    project(child, value, edit).map(|v| (key.clone(), v))
                })
                .collect();
            Some(Value::Object(visible))
        }
        Value::Array(items) if shape.kind() == Some(FieldType::Array) => {
            let item = shape.items()?;
            Some(Value::Array(
                items
                    .iter()
                    .map(|v| project(item, v, edit).unwrap_or_else(|| redacted_slot(v, edit)))
                    .collect(),
            ))
        }
        v if (shape.kind().is_none() || shape.kind() == Some(FieldType::Any))
            && shape.choices().is_empty() =>
        {
            Some(public_extension(v))
        }
        Value::Object(_) | Value::Array(_) => None,
        v => Some(v.clone()),
    }
}

fn invalid_union_edit_view(shape: &ValueShape, value: &Value) -> Option<Value> {
    let mut compatible = shape
        .any_of()
        .iter()
        .filter(|branch| matches_kind(branch, value));
    let Some(first) = compatible.next() else {
        // A scalar at the public field has no undeclared descendants. An object or an
        // array without a declaration may contain opaque data and must stay untouched.
        return (!value.is_object() && !value.is_array() && !has_private_variant(shape))
            .then(|| value.clone());
    };
    let mut visible = project(first, value, true)?;
    for branch in compatible {
        // Invalid data cannot select an unambiguous branch. Protect everything hidden
        // by any compatible declaration until a valid branch can be selected.
        intersect_visible(&mut visible, &project(branch, value, true)?, value, true);
    }
    Some(visible)
}

fn matches_kind(shape: &ValueShape, value: &Value) -> bool {
    shape.kind().is_none_or(|kind| match kind {
        FieldType::Integer => value.is_number(),
        _ => kind.accepts(value),
    }) && (shape.any_of().is_empty() || shape.any_of().iter().any(|b| matches_kind(b, value)))
}

fn has_private_variant(shape: &ValueShape) -> bool {
    shape.is_write_only() || shape.any_of().iter().any(has_private_variant)
}

// Read views use null placeholders at concealed array positions. Write checks compare
// the slot against its original value, including when that protected value is itself null.
fn redacted_slot(raw: &Value, edit: bool) -> Value {
    if edit && raw.is_null() {
        Value::Bool(false)
    } else {
        Value::Null
    }
}

fn intersect_visible(left: &mut Value, right: &Value, raw: &Value, edit: bool) {
    match (left, right) {
        (Value::Object(left), Value::Object(right)) => left.retain(|key, value| {
            let Some(other) = right.get(key) else {
                return false;
            };
            intersect_visible(value, other, &raw[key.as_str()], edit);
            true
        }),
        (Value::Array(left), Value::Array(right)) => {
            for (index, (value, other)) in left.iter_mut().zip(right).enumerate() {
                intersect_visible(value, other, &raw[index], edit);
            }
        }
        (left, right) if left != right => *left = redacted_slot(raw, edit),
        _ => {}
    }
}

// Unknown records within explicitly open extension payloads can carry private
// authentication material. Named members of closed records have their own visibility.
fn public_extension(value: &Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.iter()
                .filter(|(name, _)| !sensitive_extension_key(name))
                .map(|(key, value)| (key.clone(), public_extension(value)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(public_extension).collect()),
        other => other.clone(),
    }
}

fn sensitive_extension_key(name: &str) -> bool {
    let key = name.to_ascii_lowercase().replace(['_', '-'], "");
    matches!(
        key.as_str(),
        "env" | "environment" | "headers" | "authorization" | "cookie" | "credentials"
    ) || ["token", "secret", "password", "apikey", "privatekey"]
        .iter()
        .any(|suffix| key.ends_with(suffix))
}
