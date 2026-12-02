//! Serializable value shapes used by plugin field declarations and the schema exporter.
//! Fixed object properties become ordinary catalog paths. Keyed maps, item types
//! and union branches remain attached to their field so dynamic keys stay literal.
use super::SettingsValue as Value;
use super::{FieldSpec, FieldType, SettingsNumber};
use serde::{Deserialize, Serialize};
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
    pub fn kind(&self) -> Option<FieldType> {
        self.kind
    }

    pub fn choices(&self) -> &[Value] {
        &self.choices
    }

    pub fn any_of(&self) -> &[Self] {
        &self.any_of
    }

    pub fn properties(&self) -> &BTreeMap<String, Self> {
        &self.properties
    }

    pub fn required(&self) -> &[String] {
        &self.required
    }

    pub fn additional_properties(&self) -> Option<&Self> {
        self.additional_properties.as_deref()
    }

    pub fn items(&self) -> Option<&Self> {
        self.items.as_deref()
    }

    pub fn is_write_only(&self) -> bool {
        self.write_only
    }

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

    /// Check a value from one settings layer. A null may mask inherited values,
    /// and a partial object may obtain its missing required fields from another layer.
    pub fn accepts_layer_value(&self, value: &Value) -> bool {
        self.accepts(value, true)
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
}
