use super::StateSchemaError;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

const MAX_SCHEMA_DEPTH: usize = 32;

pub(super) enum Shape {
    Any,
    Never,
    Null,
    Boolean,
    Number,
    Integer,
    String(Bounds),
    Array {
        items: Box<Shape>,
        size: Bounds,
    },
    Object {
        properties: BTreeMap<String, Shape>,
        required: BTreeSet<String>,
        additional: Box<Shape>,
    },
}

pub(super) struct Bounds {
    min: usize,
    max: usize,
}

type SchemaResult<T> = Result<T, StateSchemaError>;

impl Shape {
    pub(super) fn compile(schema: &Value, depth: usize) -> SchemaResult<Self> {
        if depth >= MAX_SCHEMA_DEPTH {
            return Err(StateSchemaError::Unsupported);
        }
        match schema {
            Value::Bool(true) => Ok(Self::Any),
            Value::Bool(false) => Ok(Self::Never),
            Value::Object(fields) => Self::compile_object(fields, depth),
            _ => Err(StateSchemaError::Unsupported),
        }
    }

    fn compile_object(fields: &Map<String, Value>, depth: usize) -> SchemaResult<Self> {
        let kind = match fields.get("type") {
            Some(kind) => kind.as_str().ok_or(StateSchemaError::Unsupported)?,
            None => "",
        };
        let valid_keyword = |key: &str, value: &Value| match key {
            "$schema" => depth == 0 && value == "https://json-schema.org/draft/2020-12/schema",
            "$id" | "$comment" | "title" | "description" | "type" => value.is_string(),
            "properties" | "required" | "additionalProperties" => kind == "object",
            "items" | "minItems" | "maxItems" => kind == "array",
            "minLength" | "maxLength" => kind == "string",
            _ => false,
        };
        // 未实现的断言即使暂时没有匹配字段，也不能被静默忽略。
        if !fields.iter().all(|(key, value)| valid_keyword(key, value)) {
            return Err(StateSchemaError::Unsupported);
        }
        match kind {
            "" if !fields.contains_key("type") => Ok(Self::Any),
            "null" => Ok(Self::Null),
            "boolean" => Ok(Self::Boolean),
            "number" => Ok(Self::Number),
            "integer" => Ok(Self::Integer),
            "string" => Ok(Self::String(Bounds::read(
                fields,
                "minLength",
                "maxLength",
            )?)),
            "array" => Ok(Self::Array {
                items: Self::optional_child(fields, "items", depth)?,
                size: Bounds::read(fields, "minItems", "maxItems")?,
            }),
            "object" => Self::object(fields, depth),
            _ => Err(StateSchemaError::Unsupported),
        }
    }

    fn object(fields: &Map<String, Value>, depth: usize) -> SchemaResult<Self> {
        let mut properties = BTreeMap::new();
        if let Some(value) = fields.get("properties") {
            for (key, schema) in value.as_object().ok_or(StateSchemaError::Unsupported)? {
                properties.insert(key.clone(), Self::compile(schema, depth + 1)?);
            }
        }
        let mut required = BTreeSet::new();
        if let Some(value) = fields.get("required") {
            for key in value.as_array().ok_or(StateSchemaError::Unsupported)? {
                let key = key.as_str().ok_or(StateSchemaError::Unsupported)?;
                if !required.insert(key.to_owned()) {
                    return Err(StateSchemaError::Unsupported);
                }
            }
        }
        Ok(Self::Object {
            properties,
            required,
            additional: Self::optional_child(fields, "additionalProperties", depth)?,
        })
    }

    fn optional_child(
        fields: &Map<String, Value>,
        key: &str,
        depth: usize,
    ) -> SchemaResult<Box<Self>> {
        fields
            .get(key)
            .map_or(Ok(Self::Any), |schema| Self::compile(schema, depth + 1))
            .map(Box::new)
    }

    pub(super) fn matches(&self, value: &Value) -> bool {
        match self {
            Self::Any => true,
            Self::Never => false,
            Self::Null => value.is_null(),
            Self::Boolean => value.is_boolean(),
            Self::Number => value.is_number(),
            // 只接受 JSON 解析器能精确表示的整数，避免浮点舍入掩盖非整数字面量。
            Self::Integer => value.is_i64() || value.is_u64(),
            Self::String(size) => value
                .as_str()
                .is_some_and(|value| size.contains(value.chars().count())),
            Self::Array { items, size } => value.as_array().is_some_and(|values| {
                size.contains(values.len()) && values.iter().all(|value| items.matches(value))
            }),
            Self::Object {
                properties,
                required,
                additional,
            } => value.as_object().is_some_and(|object| {
                required.iter().all(|key| object.contains_key(key))
                    && object.iter().all(|(key, value)| {
                        properties.get(key).unwrap_or(additional).matches(value)
                    })
            }),
        }
    }
}

impl Bounds {
    fn read(fields: &Map<String, Value>, min: &str, max: &str) -> SchemaResult<Self> {
        let read = |key: &str, default| {
            fields.get(key).map_or(Ok(default), |value| {
                value
                    .as_u64()
                    .and_then(|number| usize::try_from(number).ok())
                    .ok_or(StateSchemaError::Unsupported)
            })
        };
        let min = read(min, 0)?;
        let max = read(max, usize::MAX)?;
        if min > max {
            return Err(StateSchemaError::Unsupported);
        }
        Ok(Self { min, max })
    }

    fn contains(&self, count: usize) -> bool {
        (self.min..=self.max).contains(&count)
    }
}
