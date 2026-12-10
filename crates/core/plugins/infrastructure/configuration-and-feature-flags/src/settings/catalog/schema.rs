use super::*;
use configuration_and_feature_flags_contracts::settings::{SettingsValue as Value, ValueShape};
use serde_json::json;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SchemaKind {
    Layer,
    Effective,
}

impl FieldCatalog {
    pub fn schema(&self, kind: SchemaKind) -> Value {
        let mut root = Value::from(
            json!({"$schema":"https://json-schema.org/draft/2020-12/schema","type":"object","properties":{},"additionalProperties": kind == SchemaKind::Layer}),
        );
        let defaults = self.defaults();
        let public_defaults = self.project(ConfigSource::Plugin, &defaults).values;
        for e in self
            .entries
            .values()
            .filter(|e| e.family == StorageFamily::Settings && !e.private)
        {
            let path = if kind == SchemaKind::Layer {
                &e.storage
            } else {
                &e.path
            };
            let mut parent = &mut root;
            let required_below = (kind == SchemaKind::Effective && e.field.required).then(|| {
                path.rmatch_indices('.')
                    .find(|(i, _)| self.entries.contains_key(&path[..*i]))
                    .map_or(0, |(i, _)| i)
            });
            let mut prefix_len = 0;
            let mut parts = path.split('.').peekable();
            while let Some(segment) = parts.next() {
                prefix_len += usize::from(prefix_len > 0) + segment.len();
                if required_below.is_some_and(|boundary| prefix_len > boundary) {
                    let required = parent
                        .as_object_mut()
                        .expect("object schema")
                        .entry("required".into())
                        .or_insert_with(|| Value::Array(vec![]))
                        .as_array_mut()
                        .expect("required array");
                    if !required.iter().any(|name| name == segment) {
                        required.push(segment.into());
                    }
                }
                if parts.peek().is_none() {
                    let s = &mut parent["properties"][segment];
                    if let Some(shape) = &e.field.shape {
                        *s = public_schema(shape, kind);
                    } else {
                        let kind_name = match e.field.kind {
                            FieldType::Any => unreachable!("a union has a value shape"),
                            FieldType::String => "string",
                            FieldType::Integer => "integer",
                            FieldType::Number => "number",
                            FieldType::Object => "object",
                            FieldType::Array => "array",
                            FieldType::Boolean => "boolean",
                        };
                        s["type"] = if kind == SchemaKind::Layer {
                            json!([kind_name, "null"]).into()
                        } else {
                            kind_name.into()
                        };
                        if e.field.kind == FieldType::Object {
                            s["additionalProperties"] =
                                Value::Bool(kind == SchemaKind::Layer || e.field.open);
                            if s.get("properties").is_none() {
                                s["properties"] = Value::Object(Document::new());
                            }
                        }
                    }
                    if e.field.kind != FieldType::Object
                        && let Some(v) = get(&public_defaults, &e.path)
                    {
                        s["default"] = v.clone();
                    }
                    if let Some(min) = &e.field.minimum {
                        s["minimum"] = Value::Number(min.clone());
                    }
                    if let Some(max) = &e.field.maximum {
                        s["maximum"] = Value::Number(max.clone());
                    }
                } else {
                    let node = &mut parent["properties"][segment];
                    // A layer shape wraps the object in anyOf to also accept null masks.
                    // Its fixed children belong beside its additionalProperties rule.
                    if kind == SchemaKind::Layer && node["anyOf"][0]["type"] == "object" {
                        parent = &mut node["anyOf"][0];
                        continue;
                    }
                    if node.is_null() {
                        *node = if kind == SchemaKind::Layer {
                            json!({"type":["object","null"],"properties":{}}).into()
                        } else {
                            json!({"type":"object","properties":{}}).into()
                        };
                    }
                    parent = node;
                }
            }
        }
        root
    }
}

fn public_schema(shape: &ValueShape, kind: SchemaKind) -> Value {
    let schema = schema_body(shape, kind);
    if kind == SchemaKind::Layer && schema.as_object().is_some_and(|map| !map.is_empty()) {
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

fn schema_body(shape: &ValueShape, kind: SchemaKind) -> Value {
    // Decode directly into settings values to retain exact numeric bounds, defaults and enums.
    let encoded = serde_json::to_vec(shape).expect("value shapes serialize");
    let mut map: Document = serde_json::from_slice(&encoded).expect("value shapes are objects");
    map.remove("writeOnly");
    if shape.kind() == Some(FieldType::Object) {
        let properties = shape
            .properties()
            .iter()
            .filter(|(_, child)| !child.is_write_only())
            .map(|(name, child)| (name.clone(), public_schema(child, kind)))
            .collect();
        map.insert("properties".into(), Value::Object(properties));
        map.insert(
            "additionalProperties".into(),
            shape
                .additional_properties()
                .map(|child| public_schema(child, kind))
                .unwrap_or(Value::Bool(kind == SchemaKind::Layer)),
        );
        let required: Vec<_> = shape
            .required()
            .iter()
            .filter(|name| {
                shape
                    .properties()
                    .get(*name)
                    .is_some_and(|child| !child.is_write_only())
            })
            .cloned()
            .map(Value::String)
            .collect();
        if kind == SchemaKind::Layer || required.is_empty() {
            map.remove("required");
        } else {
            map.insert("required".into(), Value::Array(required));
        }
    }
    if let Some(item) = shape.items() {
        // Each array element must satisfy its full item declaration, even in a single layer.
        map.insert("items".into(), public_schema(item, SchemaKind::Effective));
    }
    if !shape.any_of().is_empty() {
        let branches = shape
            .any_of()
            .iter()
            .map(|branch| schema_body(branch, kind))
            .collect();
        map.insert("anyOf".into(), Value::Array(branches));
    }
    Value::Object(map)
}
