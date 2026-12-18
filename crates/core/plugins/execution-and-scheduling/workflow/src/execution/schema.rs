//! 最小 JSON Schema 子集校验：`type` / `required` / `properties` / `items` / `enum`。
//!
//! 只覆盖 Workflow `schema` 选项实际需要的约束：结构化返回必须是一个对象，
//! 必填字段齐全、字段类型正确。未知关键字忽略，不追求完整 JSON Schema 语义。

use serde_json::Value;

/// 一次校验失败：出错位置与固定说明。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SchemaError {
    /// 出错位置，形如 `$.items[0].name`。
    pub path: String,
    /// 固定说明。
    pub detail: String,
}

/// 校验 `value` 是否满足 `schema` 的受支持子集。
pub fn validate(schema: &Value, value: &Value) -> Result<(), SchemaError> {
    check(schema, value, "$")
}

/// 递归校验一个值。
fn check(schema: &Value, value: &Value, path: &str) -> Result<(), SchemaError> {
    let Some(object) = schema.as_object() else {
        return Err(error(path, "schema must be an object"));
    };
    if let Some(kind) = object.get("type") {
        check_type(kind, value, path)?;
    }
    if let Some(Value::Array(allowed)) = object.get("enum")
        && !allowed.contains(value)
    {
        return Err(error(path, "value is not in the allowed enum"));
    }
    match value {
        Value::Object(fields) => {
            if let Some(Value::Array(required)) = object.get("required") {
                for key in required {
                    let Some(key) = key.as_str() else {
                        continue;
                    };
                    if !fields.contains_key(key) {
                        return Err(error(path, "a required field is missing"));
                    }
                }
            }
            if let Some(Value::Object(properties)) = object.get("properties") {
                for (key, property_schema) in properties {
                    if let Some(property) = fields.get(key) {
                        check(property_schema, property, &format!("{path}.{key}"))?;
                    }
                }
            }
        }
        Value::Array(items) => {
            if let Some(item_schema) = object.get("items") {
                for (index, item) in items.iter().enumerate() {
                    check(item_schema, item, &format!("{path}[{index}]"))?;
                }
            }
        }
        _ => {}
    }
    Ok(())
}

/// 校验 `type` 关键字；支持单个类型名或类型名数组。
fn check_type(kind: &Value, value: &Value, path: &str) -> Result<(), SchemaError> {
    match kind {
        Value::String(name) => {
            if type_matches(name, value) {
                Ok(())
            } else {
                Err(error(path, "value has the wrong type"))
            }
        }
        Value::Array(names) => {
            if names
                .iter()
                .filter_map(Value::as_str)
                .any(|name| type_matches(name, value))
            {
                Ok(())
            } else {
                Err(error(path, "value has the wrong type"))
            }
        }
        _ => Err(error(
            path,
            "schema type must be a string or an array of strings",
        )),
    }
}

/// 单个类型名与值的匹配。
fn type_matches(name: &str, value: &Value) -> bool {
    match name {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "number" => value.is_number(),
        "integer" => value.as_i64().is_some() || value.as_u64().is_some(),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        // 未知类型名不阻塞，交由调用方按平台约定处理。
        _ => true,
    }
}

/// 构造一条错误。
fn error(path: &str, detail: &str) -> SchemaError {
    SchemaError {
        path: path.to_owned(),
        detail: detail.to_owned(),
    }
}
