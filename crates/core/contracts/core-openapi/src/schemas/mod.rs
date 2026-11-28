mod catalog;

use crate::{JsonSchema, Schema, Version};
use schemars::generate::SchemaSettings;
use serde_json::{Map, Value, from_str, json};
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

pub(super) fn document(version: Version) -> serde_json::Result<Value> {
    from_str(match version {
        Version::V1 => catalog::DOCUMENT_V1,
        Version::V2 => catalog::DOCUMENT_V2,
    })
}

pub(super) struct Catalog {
    pub definitions: Map<String, Value>,
}

impl Catalog {
    pub fn new(version: Version) -> serde_json::Result<Self> {
        let mut definitions: Map<String, Value> = from_str(catalog::SHARED)?;
        let version_only = match version {
            Version::V1 => catalog::V1,
            Version::V2 => catalog::V2,
        };
        definitions.extend(from_str::<Map<String, Value>>(version_only)?);
        Ok(Self { definitions })
    }

    pub fn payload(
        &mut self,
        schema: Schema,
        name: &str,
        output: bool,
    ) -> serde_json::Result<Value> {
        if let Some(derive) = schema.derive {
            self.add_derived(derive(output))
        } else if self.definitions.contains_key(name) {
            let rust_type = schema.rust_type_name();
            if !catalog::COMPONENT_TYPES
                .iter()
                .any(|(component, dto)| *component == name && dto() == rust_type)
            {
                return Err(invalid(format!(
                    "DTO {rust_type} does not match component {name}"
                )));
            }
            let pointer = name.replace('~', "~0").replace('/', "~1");
            Ok(json!({ "$ref": format!("{COMPONENTS}{pointer}") }))
        } else {
            self.dto_schema(schema)
        }
    }

    pub fn parameters(&mut self, schema: Schema, location: &str) -> serde_json::Result<Vec<Value>> {
        let fields = if let Some(derive) = schema.derive {
            let resolved = self.add_derived(derive(false))?;
            let object = match resolved.get("$ref").and_then(Value::as_str) {
                Some(reference) => {
                    let name = reference
                        .strip_prefix(COMPONENTS)
                        .ok_or_else(|| invalid("unexpected parameter schema reference"))?
                        .replace("~1", "/")
                        .replace("~0", "~");
                    self.definitions.get(&name).ok_or_else(|| {
                        invalid(format!("unresolved parameter schema {reference}"))
                    })?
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
                    let required = required.is_some_and(|fields| {
                        fields.iter().any(|field| field.as_str() == Some(name))
                    });
                    json!({ "name": name, "required": required, "schema": schema })
                })
                .collect()
        } else {
            match self.dto_schema(schema)? {
                Value::Array(fields) => fields,
                _ => return Err(invalid("parameter DTO must define named fields")),
            }
        };

        fields
            .into_iter()
            .map(|mut field| {
                if location == "path" && field["required"] != true {
                    return Err(invalid("path parameters must be required"));
                }
                field["in"] = json!(location);
                Ok(field)
            })
            .collect()
    }

    fn dto_schema(&self, schema: Schema) -> serde_json::Result<Value> {
        let name = schema.rust_type_name();
        let (_, json) = catalog::DTO_SCHEMAS
            .iter()
            .find(|(type_name, _)| type_name() == name)
            .ok_or_else(|| invalid(format!("no schema for DTO {name}")))?;
        from_str(json)
    }

    fn add_derived(&mut self, derived: DerivedSchema) -> serde_json::Result<Value> {
        for (name, value) in derived.definitions {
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
