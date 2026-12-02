//! Serializable value shapes used by plugin field declarations and the schema exporter.
//! Fixed object properties become ordinary catalog paths. Keyed maps, item types
//! and union branches remain attached to their field so dynamic keys stay literal.
use super::SettingsValue as Value;
use super::{FieldSpec, FieldType, SettingsNumber};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{collections::BTreeMap, sync::Arc};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ValueShape {
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    kind: Option<FieldType>,
    #[serde(rename = "enum", default, skip_serializing_if = "Vec::is_empty")]
    choices: Vec<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    any_of: Vec<Self>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    properties: BTreeMap<String, Self>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    required: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    additional_properties: Option<Box<Self>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    items: Option<Box<Self>>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    write_only: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    default: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    minimum: Option<SettingsNumber>,
    #[serde(skip_serializing_if = "Option::is_none")]
    maximum: Option<SettingsNumber>,
}

pub fn declared_fields(json: &str) -> Vec<FieldSpec> {
    let fields: BTreeMap<String, ValueShape> =
        serde_json::from_str(json).expect("the bundled owner's field declarations must be valid");
    fields
        .into_iter()
        .map(|(name, shape)| shape.field(name))
        .collect()
}

impl ValueShape {
    fn field(mut self, name: String) -> FieldSpec {
        let mut field = FieldSpec::new(name, self.kind.unwrap_or(FieldType::Any));
        field.private = self.write_only;
        field.default = self.default.take();
        field.minimum = self.minimum.clone();
        field.maximum = self.maximum.clone();
        if self.kind == Some(FieldType::Object) {
            field.open = self.additional_properties.is_some();
            for (name, shape) in std::mem::take(&mut self.properties) {
                let required = self.required.contains(&name);
                let mut child = shape.field(name);
                child.required = required;
                field.properties.push(child);
            }
            self.required.clear();
        }
        if field.open
            || !self.choices.is_empty()
            || !self.any_of.is_empty()
            || self.items.is_some()
            || field.kind == FieldType::Any
        {
            field.shape = Some(Arc::new(self));
        }
        field
    }

    fn accepts(&self, value: &Value, masks: bool) -> bool {
        self.accepts_field(value, masks, |_| false)
    }

    pub(super) fn accepts_field(
        &self,
        value: &Value,
        masks: bool,
        fixed: impl Fn(&str) -> bool,
    ) -> bool {
        if masks && value.is_null() {
            return true;
        }
        if !self.choices.is_empty() && !self.choices.contains(value) {
            return false;
        }
        if !self.any_of.is_empty() && !self.any_of.iter().any(|s| s.accepts(value, masks)) {
            return false;
        }
        match self.kind {
            None | Some(FieldType::Any) => true,
            Some(FieldType::String) => value.is_string(),
            Some(FieldType::Boolean) => value.is_boolean(),
            Some(FieldType::Integer) => value
                .as_number()
                .is_some_and(|n| n.is_integer() && self.in_range(n)),
            Some(FieldType::Number) => value.as_number().is_some_and(|n| self.in_range(n)),
            Some(FieldType::Array) => value.as_array().is_some_and(|a| {
                self.items
                    .as_ref()
                    .is_none_or(|item| a.iter().all(|v| item.accepts(v, false)))
            }),
            Some(FieldType::Object) => value.as_object().is_some_and(|map| {
                (masks
                    || self.required.iter().all(|k| {
                        map.contains_key(k) || self.properties.get(k).is_some_and(|s| s.write_only)
                    }))
                    && map.iter().all(|(key, value)| {
                        // Named properties promoted to FieldSpec are validated at their own paths.
                        fixed(key)
                            || self
                                .properties
                                .get(key)
                                .or(self.additional_properties.as_deref())
                                .is_none_or(|s| s.accepts(value, masks))
                    })
            }),
        }
    }

    fn in_range(&self, n: &super::SettingsNumber) -> bool {
        super::validation::in_range(n, self.minimum.as_ref(), self.maximum.as_ref())
    }

    pub(super) fn has_valid_bounds(&self) -> bool {
        !matches!((&self.minimum, &self.maximum), (Some(a), Some(b)) if a > b)
            && self
                .properties
                .values()
                .chain(&self.any_of)
                .chain(self.items.as_deref())
                .chain(self.additional_properties.as_deref())
                .all(Self::has_valid_bounds)
    }

    /// A closed record only publishes declared properties. Opaque extensions
    /// have no declared credential-bearing children so structured values are
    /// projected recursively before they can enter an SDK response.
    pub fn public_value(&self, value: &Value) -> Option<Value> {
        self.project(value, false)
    }

    /// Used only to compare protected data across a public edit. A malformed value at a
    /// declared public path can be repaired even when no union branch accepts it on reads.
    pub fn editable_value(&self, value: &Value) -> Option<Value> {
        self.project(value, true)
    }

    fn project(&self, value: &Value, edit: bool) -> Option<Value> {
        if self.write_only {
            return None;
        }
        if value.is_null() {
            return Some(Value::Null);
        }
        if !self.any_of.is_empty() {
            let matched = self
                .any_of
                .iter()
                .filter(|s| s.accepts(value, true))
                .max_by_key(|s| {
                    value.as_object().map_or(0, |map| {
                        map.keys()
                            .filter(|key| s.properties.contains_key(*key))
                            .count()
                    })
                });
            let mut visible = match matched {
                Some(branch) => branch.project(value, edit),
                None if edit => self.invalid_union_edit_view(value),
                None => None,
            }?;
            // A union may also declare its own record members or array item shape.
            if !self.properties.is_empty()
                || self.additional_properties.is_some()
                || self.items.is_some()
            {
                let own = self.project_members(value, edit)?;
                intersect_visible(&mut visible, &own, value, edit);
            }
            return Some(visible);
        }
        self.project_members(value, edit)
    }

    fn project_members(&self, value: &Value, edit: bool) -> Option<Value> {
        match value {
            Value::Object(map) if self.kind == Some(FieldType::Object) => {
                let visible = map
                    .iter()
                    .filter_map(|(key, value)| {
                        let declared = self.properties.get(key);
                        let child = declared.or(self.additional_properties.as_deref())?;
                        if declared.is_none()
                            && child.kind.is_none()
                            && sensitive_extension_key(key)
                        {
                            return None;
                        }
                        child.project(value, edit).map(|v| (key.clone(), v))
                    })
                    .collect();
                Some(Value::Object(visible))
            }
            Value::Array(items) if self.kind == Some(FieldType::Array) => {
                let item = self.items.as_deref()?;
                Some(Value::Array(
                    items
                        .iter()
                        .map(|v| {
                            item.project(v, edit)
                                .unwrap_or_else(|| redacted_slot(v, edit))
                        })
                        .collect(),
                ))
            }
            v if (self.kind.is_none() || self.kind == Some(FieldType::Any))
                && self.choices.is_empty() =>
            {
                Some(public_extension(v))
            }
            Value::Object(_) | Value::Array(_) => None,
            v => Some(v.clone()),
        }
    }

    fn invalid_union_edit_view(&self, value: &Value) -> Option<Value> {
        let mut compatible = self
            .any_of
            .iter()
            .filter(|branch| branch.matches_kind(value));
        let Some(first) = compatible.next() else {
            // A scalar at the public field has no undeclared descendants. An object or an
            // array without a declaration may contain opaque data and must stay untouched.
            return (!value.is_object() && !value.is_array() && !self.has_private_variant())
                .then(|| value.clone());
        };
        let mut visible = first.project(value, true)?;
        for branch in compatible {
            // Invalid data cannot select an unambiguous branch. Protect everything hidden
            // by any compatible declaration until a valid branch can be selected.
            intersect_visible(&mut visible, &branch.project(value, true)?, value, true);
        }
        Some(visible)
    }

    fn matches_kind(&self, value: &Value) -> bool {
        self.kind.is_none_or(|kind| match kind {
            FieldType::Integer => value.is_number(),
            _ => kind.accepts(value),
        }) && (self.any_of.is_empty() || self.any_of.iter().any(|b| b.matches_kind(value)))
    }

    fn has_private_variant(&self) -> bool {
        self.write_only || self.any_of.iter().any(Self::has_private_variant)
    }

    pub fn public_schema(&self, layer: bool) -> Value {
        let schema = self.schema_body(layer);
        if layer && schema.as_object().is_some_and(|map| !map.is_empty()) {
            Value::Object(
                [(
                    "anyOf".into(),
                    Value::Array(vec![schema, json!({"type":"null"}).into()]),
                )]
                .into(),
            )
        } else {
            schema
        }
    }

    fn schema_body(&self, layer: bool) -> Value {
        let mut schema = Value::from_serializable(self).expect("value shapes serialize");
        let map = schema.as_object_mut().expect("value shape is an object");
        map.remove("writeOnly");
        if self.kind == Some(FieldType::Object) {
            let properties = self
                .properties
                .iter()
                .filter(|(_, v)| !v.write_only)
                .map(|(k, v)| (k.clone(), v.public_schema(layer)))
                .collect();
            map.insert("properties".into(), Value::Object(properties));
            map.insert(
                "additionalProperties".into(),
                self.additional_properties
                    .as_deref()
                    .map(|s| s.public_schema(layer))
                    .unwrap_or(Value::Bool(layer)),
            );
            let required: Vec<_> = self
                .required
                .iter()
                .filter(|k| self.properties.get(*k).is_some_and(|v| !v.write_only))
                .collect();
            if layer || required.is_empty() {
                map.remove("required");
            } else {
                map.insert("required".into(), json!(required).into());
            }
        }
        if let Some(item) = &self.items {
            map.insert("items".into(), item.public_schema(false));
        }
        if !self.any_of.is_empty() {
            map.insert(
                "anyOf".into(),
                Value::Array(self.any_of.iter().map(|s| s.schema_body(layer)).collect()),
            );
        }
        schema
    }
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
