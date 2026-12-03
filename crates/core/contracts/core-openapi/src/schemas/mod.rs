use crate::{JsonSchema, Schema};
use schemars::generate::SchemaSettings;
use serde_json::{Map, Value, json};
use std::io;

const COMPONENTS: &str = "#/components/schemas/";

pub(super) struct DerivedSchema {
    schema: Value,
    definitions: Map<String, Value>,
}

pub(super) fn derive<T: JsonSchema>(output: bool) -> DerivedSchema {
    let settings = SchemaSettings::draft2020_12().with(|settings| {
        settings.definitions_path = "/components/schemas".into();
    });
    let mut generator = if output {
        settings.for_serialize()
    } else {
        settings.for_deserialize()
    }
    .into_generator();
    let schema = generator.subschema_for::<T>().to_value();
    DerivedSchema {
        schema,
        definitions: generator.take_definitions(true),
    }
}

pub(super) fn document() -> Value {
    json!({
        "openapi": "3.1.0",
        "info": {"title": "CodeAgent Server HttpApi", "version": "1.0.0-alpha"},
        "components": {"securitySchemes": {"bearerAuth": {"type": "http", "scheme": "bearer", "bearerFormat": "opaque"}}}
    })
}

#[derive(Default)]
pub(super) struct Components {
    pub definitions: Map<String, Value>,
}

impl Components {
    // These public wire types are also exported independently of any operation.
    pub fn new() -> serde_json::Result<Self> {
        use core_wire::responses::{
            file::{FileContent, FileNode, FileStatus},
            workspace::Project,
        };
        use extension_management_contracts::responses::mcp::{
            McpOAuthAuthorizeResponse, McpStatus,
        };
        let mut components = Self::default();
        for schema in [
            Schema::of::<FileNode>(),
            Schema::of::<FileContent>(),
            Schema::of::<FileStatus>(),
            Schema::of::<McpStatus>(),
            Schema::of::<McpOAuthAuthorizeResponse>(),
            Schema::of::<Project>(),
        ] {
            components.payload(schema, true)?;
        }
        Ok(components)
    }

    pub fn payload(&mut self, schema: Schema, output: bool) -> serde_json::Result<Value> {
        self.add_derived((schema.derive)(output))
    }

    pub fn parameters(&mut self, schema: Schema, location: &str) -> serde_json::Result<Vec<Value>> {
        let resolved = self.payload(schema, false)?;
        let object = match resolved.get("$ref").and_then(Value::as_str) {
            Some(reference) => {
                let name = reference
                    .strip_prefix(COMPONENTS)
                    .ok_or_else(|| invalid("unexpected parameter schema reference"))?
                    .replace("~1", "/")
                    .replace("~0", "~");
                self.definitions
                    .get(&name)
                    .ok_or_else(|| invalid(format!("unresolved parameter schema {reference}")))?
            }
            None => &resolved,
        };
        let properties = object["properties"]
            .as_object()
            .ok_or_else(|| invalid("parameter schema must define object properties"))?;
        let required = object["required"].as_array();
        properties
            .iter()
            .map(|(name, schema)| {
                let required = required
                    .is_some_and(|fields| fields.iter().any(|field| field.as_str() == Some(name)));
                if location == "path" && !required {
                    return Err(invalid("path parameters must be required"));
                }
                Ok(json!({"name": name, "in": location, "required": required, "schema": schema}))
            })
            .collect()
    }

    fn add_derived(&mut self, derived: DerivedSchema) -> serde_json::Result<Value> {
        for (name, mut value) in derived.definitions {
            if value.get("$schema").is_some() && value.get("$id").is_none() {
                let pointer = name.replace('~', "~0").replace('/', "~1");
                value["$id"] = json!(format!("{COMPONENTS}{pointer}"));
            }
            if let Some(previous) = self.definitions.get(&name) {
                if *previous != value {
                    return Err(invalid(format!("conflicting OpenAPI component {name}")));
                }
            } else {
                self.definitions.insert(name, value);
            }
        }
        Ok(derived.schema)
    }
}

pub(super) fn invalid(message: impl Into<String>) -> serde_json::Error {
    serde_json::Error::io(io::Error::new(io::ErrorKind::InvalidData, message.into()))
}
