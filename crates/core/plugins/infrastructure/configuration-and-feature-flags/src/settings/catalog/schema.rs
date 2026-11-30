use super::*;
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SchemaKind {
    Layer,
    Effective,
}

impl FieldCatalog {
    pub fn schema(&self, kind: SchemaKind) -> Value {
        let mut root = json!({"$schema":"https://json-schema.org/draft/2020-12/schema","type":"object","properties":{},"additionalProperties": kind == SchemaKind::Layer});
        let defaults = self.defaults();
        let public_defaults = self.project(ConfigSource::Plugin, &defaults).values;
        for e in self.entries.values().filter(|e| !e.private) {
            let path = if kind == SchemaKind::Layer {
                &e.storage
            } else {
                &e.path
            };
            let mut parent = &mut root;
            let mut parts = path.split('.').peekable();
            while let Some(segment) = parts.next() {
                if parts.peek().is_none() {
                    let s = &mut parent["properties"][segment];
                    if let Some(shape) = &e.field.shape {
                        *s = shape.public_schema(kind == SchemaKind::Layer);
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
                            json!([kind_name, "null"])
                        } else {
                            json!(kind_name)
                        };
                        if e.field.kind == FieldType::Object {
                            s["additionalProperties"] =
                                json!(kind == SchemaKind::Layer || e.field.open);
                            if s.get("properties").is_none() {
                                s["properties"] = json!({});
                            }
                        }
                    }
                    if e.field.kind != FieldType::Object
                        && let Some(v) = get(&public_defaults, &e.path)
                    {
                        s["default"] = v.clone();
                    }
                    if let Some(min) = e.field.minimum {
                        s["minimum"] = json!(min);
                    }
                    if let Some(max) = e.field.maximum {
                        s["maximum"] = json!(max);
                    }
                    if e.field.required && kind == SchemaKind::Effective {
                        if parent.get("required").is_none() {
                            parent["required"] = json!([]);
                        }
                        if let Some(required) = parent["required"].as_array_mut() {
                            required.push(json!(segment));
                        }
                    }
                } else {
                    let node = &mut parent["properties"][segment];
                    if node.get("type").is_none() {
                        *node = json!({"type":"object","properties":{}});
                    }
                    parent = node;
                }
            }
        }
        root
    }
}
