//! Deliberately fail-closed JSON Schema subset for generic tool inputs.
use tool_execution_contracts::ToolRuntimeError;
use serde_json::{Map, Value};
use std::collections::BTreeSet;

pub(super) struct InputSchema(Value);
impl InputSchema {
    pub(super) fn compile(
        schema: &Value,
        max_bytes: usize,
        max_depth: usize,
    ) -> Result<Self, ToolRuntimeError> {
        if !within_limits(schema, max_bytes, max_depth) || !supported(schema, 0, max_depth) {
            return Err(ToolRuntimeError::InvalidDefinition {
                detail: "unsupported or excessive input schema".into(),
            });
        }
        Ok(Self(schema.clone()))
    }
    pub(super) fn validate(&self, value: &Value) -> bool {
        matches(&self.0, value)
    }
}

pub(super) fn within_limits(value: &Value, max_bytes: usize, max_depth: usize) -> bool {
    fn depth(value: &Value, current: usize, max_depth: usize, max_bytes: usize) -> bool {
        if current >= max_depth {
            return false;
        }
        match value {
            Value::Array(items) => {
                items.len() <= max_bytes
                    && items
                        .iter()
                        .all(|value| depth(value, current + 1, max_depth, max_bytes))
            }
            Value::Object(items) => {
                items.len() <= max_bytes
                    && items.iter().all(|(key, value)| {
                        key.len() <= max_bytes && depth(value, current + 1, max_depth, max_bytes)
                    })
            }
            Value::String(value) => value.len() <= max_bytes,
            _ => true,
        }
    }
    struct Limited(usize);
    impl std::io::Write for Limited {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if bytes.len() > self.0 {
                return Err(std::io::Error::other("JSON limit"));
            }
            self.0 -= bytes.len();
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    depth(value, 0, max_depth, max_bytes)
        && serde_json::to_writer(Limited(max_bytes), value).is_ok()
}
fn bound(fields: &Map<String, Value>, key: &str) -> Option<usize> {
    fields
        .get(key)?
        .as_u64()
        .and_then(|value| usize::try_from(value).ok())
}
fn supported(schema: &Value, depth: usize, limit: usize) -> bool {
    if depth >= limit {
        return false;
    }
    if schema.is_boolean() {
        return true;
    }
    let Some(fields) = schema.as_object() else {
        return false;
    };
    let kind = fields.get("type").and_then(Value::as_str);
    if fields.contains_key("type")
        && !matches!(
            kind,
            Some("object" | "array" | "string" | "number" | "integer" | "boolean" | "null")
        )
    {
        return false;
    }
    for (key, value) in fields {
        let valid = match key.as_str() {
            "type" => true,
            "$schema" => depth == 0 && value == "https://json-schema.org/draft/2020-12/schema",
            "$id" | "$comment" | "title" | "description" => value.is_string(),
            "enum" => value.as_array().is_some_and(|items| {
                !items.is_empty()
                    && items
                        .iter()
                        .enumerate()
                        .all(|(i, item)| !items[..i].iter().any(|other| equal(item, other)))
            }),
            "properties" => {
                kind == Some("object")
                    && value.as_object().is_some_and(|properties| {
                        properties
                            .values()
                            .all(|value| supported(value, depth + 1, limit))
                    })
            }
            "required" => {
                kind == Some("object")
                    && value.as_array().is_some_and(|values| {
                        let names: Option<BTreeSet<_>> = values.iter().map(Value::as_str).collect();
                        names.is_some_and(|names| names.len() == values.len())
                    })
            }
            "additionalProperties" => kind == Some("object") && supported(value, depth + 1, limit),
            "items" => kind == Some("array") && supported(value, depth + 1, limit),
            "minItems" | "maxItems" => kind == Some("array") && bound(fields, key).is_some(),
            "minLength" | "maxLength" => kind == Some("string") && bound(fields, key).is_some(),
            _ => false,
        };
        if !valid {
            return false;
        }
    }
    for (min, max) in [("minItems", "maxItems"), ("minLength", "maxLength")] {
        if bound(fields, min).unwrap_or(0) > bound(fields, max).unwrap_or(usize::MAX) {
            return false;
        }
    }
    true
}
fn matches(schema: &Value, value: &Value) -> bool {
    if let Some(allowed) = schema.as_bool() {
        return allowed;
    }
    let fields = schema.as_object().expect("compiled schema");
    if fields.get("enum").is_some_and(|items| {
        !items
            .as_array()
            .expect("compiled enum")
            .iter()
            .any(|item| equal(item, value))
    }) {
        return false;
    }
    let within = |size, min, max| {
        size >= bound(fields, min).unwrap_or(0) && size <= bound(fields, max).unwrap_or(usize::MAX)
    };
    match fields.get("type").and_then(Value::as_str) {
        None => true,
        Some("null") => value.is_null(),
        Some("boolean") => value.is_boolean(),
        Some("number") => value.is_number(),
        Some("integer") => {
            value.is_i64()
                || value.is_u64()
                || value
                    .as_f64()
                    .is_some_and(|number| number.is_finite() && number.fract() == 0.0)
        }
        Some("string") => value
            .as_str()
            .is_some_and(|text| within(text.chars().count(), "minLength", "maxLength")),
        Some("array") => value.as_array().is_some_and(|items| {
            within(items.len(), "minItems", "maxItems")
                && items.iter().all(|item| {
                    fields
                        .get("items")
                        .is_none_or(|schema| matches(schema, item))
                })
        }),
        Some("object") => value.as_object().is_some_and(|object| {
            fields.get("required").is_none_or(|required| {
                required
                    .as_array()
                    .expect("compiled required")
                    .iter()
                    .all(|key| object.contains_key(key.as_str().expect("compiled key")))
            }) && object.iter().all(|(key, value)| {
                fields
                    .get("properties")
                    .and_then(Value::as_object)
                    .and_then(|properties| properties.get(key))
                    .or_else(|| fields.get("additionalProperties"))
                    .is_none_or(|schema| matches(schema, value))
            })
        }),
        Some(_) => unreachable!("compiled schema type"),
    }
}

/// JSON Schema numeric equality is mathematical, including nested enum values.
/// Preserve exact i64/u64 values: promoting every number to f64 would merge
/// adjacent large integers. A floating value can equal an integer only if it
/// is integral and converts back to that exact integer. Saturation outside
/// i128 cannot equal the much narrower represented i64/u64 integer range.
fn equal(left: &Value, right: &Value) -> bool {
    fn integer(number: &serde_json::Number) -> Option<i128> {
        number
            .as_i64()
            .map(i128::from)
            .or_else(|| number.as_u64().map(i128::from))
    }
    fn float_integer(float: f64, integer: i128) -> bool {
        float.is_finite() && float.fract() == 0.0 && float as i128 == integer
    }
    match (left, right) {
        (Value::Number(left), Value::Number(right)) => match (integer(left), integer(right)) {
            (Some(left), Some(right)) => left == right,
            (Some(left), None) => right
                .as_f64()
                .is_some_and(|right| float_integer(right, left)),
            (None, Some(right)) => left.as_f64().is_some_and(|left| float_integer(left, right)),
            (None, None) => match (left.as_f64(), right.as_f64()) {
                (Some(left), Some(right)) => left == right,
                _ => false,
            },
        },
        (Value::Array(left), Value::Array(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .zip(right)
                    .all(|(left, right)| equal(left, right))
        }
        (Value::Object(left), Value::Object(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .all(|(key, left)| right.get(key).is_some_and(|right| equal(left, right)))
        }
        _ => left == right,
    }
}
