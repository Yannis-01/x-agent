//! 按服务器声明的填写格式校验用户提交的表单内容。
//!
//! 服务器在表单模式的问询里用 JSON Schema 声明各个字段的要求。用户同意并提供内容时，
//! 内容先按这个格式校验：不符合的答复不送回服务器，问询继续等待用户修改。这里支持
//! MCP 的问询格式允许的写法：字符串（含 `enum`、`minLength`、`maxLength` 和
//! `format`：email、uri、date、date-time）、数值与整数（含 `minimum`、`maximum`）、
//! 布尔值，以及由字符串组成的数组（多选，含 `minItems`、`maxItems`）。没有声明
//! `properties` 时不做校验。

use serde_json::Value;

/// 校验用户提交的表单内容。`schema` 是服务器声明的格式，`content` 是用户填写的内容。
/// 返回第一处不符合要求的地方的说明。
pub(crate) fn check(schema: &Value, content: &Value) -> Result<(), String> {
    let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
        return Ok(());
    };
    let required: Vec<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    // 没有填写内容时按空表单处理：有必填项就会在这里被拒绝。
    let fields = content.as_object();
    for (name, spec) in properties {
        let value = fields
            .and_then(|fields| fields.get(name))
            .filter(|value| !value.is_null());
        match value {
            None if required.contains(&name.as_str()) => {
                return Err(format!("the field \"{name}\" is required"));
            }
            None => {}
            Some(value) => {
                check_value(spec, value)
                    .map_err(|problem| format!("the field \"{name}\": {problem}"))?;
            }
        }
    }
    Ok(())
}

/// 校验一个字段：先看取值范围（`enum`），再看类型。
fn check_value(spec: &Value, value: &Value) -> Result<(), String> {
    if let Some(options) = spec.get("enum").and_then(Value::as_array)
        && !options.contains(value)
    {
        return Err(format!("must be one of {}", list(options)));
    }
    let Some(kind) = spec.get("type").and_then(Value::as_str) else {
        return Ok(());
    };
    match kind {
        "string" => check_string(spec, value),
        "number" => check_number(spec, value, false),
        "integer" => check_number(spec, value, true),
        "boolean" => match value {
            Value::Bool(_) => Ok(()),
            _ => Err("must be true or false".to_owned()),
        },
        "array" => check_array(spec, value),
        // 嵌套的对象按它自己声明的字段逐个校验，里层的字段说明它是属于这个字段的。
        "object" => {
            check(spec, value).map_err(|problem| match problem.strip_prefix("the field ") {
                Some(inner) => format!("its field {inner}"),
                None => problem,
            })
        }
        // 其余类型不做检查，原样交给服务器。
        _ => Ok(()),
    }
}

fn check_string(spec: &Value, value: &Value) -> Result<(), String> {
    let Value::String(text) = value else {
        return Err("must be text".to_owned());
    };
    let length = text.chars().count() as f64;
    if let Some(minimum) = spec.get("minLength").and_then(Value::as_f64)
        && length < minimum
    {
        return Err(format!("must be at least {} characters long", cut(minimum)));
    }
    if let Some(maximum) = spec.get("maxLength").and_then(Value::as_f64)
        && length > maximum
    {
        return Err(format!("must be at most {} characters long", cut(maximum)));
    }
    match spec.get("format").and_then(Value::as_str) {
        Some("email") if !is_email(text) => Err("must be an email address".to_owned()),
        Some("uri") if !is_uri(text) => Err("must be a web address".to_owned()),
        Some("date") if !is_date(text) => Err("must be a date written as 2026-12-12".to_owned()),
        Some("date-time") if !is_date_time(text) => {
            Err("must be a date and time written as 2026-12-12T17:30:00Z".to_owned())
        }
        _ => Ok(()),
    }
}

fn check_number(spec: &Value, value: &Value, integer: bool) -> Result<(), String> {
    let Some(number) = value.as_f64() else {
        return Err(if integer {
            "must be a whole number".to_owned()
        } else {
            "must be a number".to_owned()
        });
    };
    if integer && number.fract() != 0.0_f64 {
        return Err("must be a whole number".to_owned());
    }
    for (bound, name, below) in [("minimum", "at least", true), ("maximum", "at most", false)] {
        if let Some(limit) = spec.get(bound).and_then(Value::as_f64)
            && (if below {
                number < limit
            } else {
                number > limit
            })
        {
            return Err(format!("must be {name} {}", cut(limit)));
        }
    }
    for (bound, name, below) in [
        ("exclusiveMinimum", "greater than", true),
        ("exclusiveMaximum", "less than", false),
    ] {
        if let Some(limit) = spec.get(bound).and_then(Value::as_f64)
            && (if below {
                number <= limit
            } else {
                number >= limit
            })
        {
            return Err(format!("must be {name} {}", cut(limit)));
        }
    }
    Ok(())
}

fn check_array(spec: &Value, value: &Value) -> Result<(), String> {
    let Value::Array(items) = value else {
        return Err("must be a list".to_owned());
    };
    let length = items.len() as f64;
    if let Some(minimum) = spec.get("minItems").and_then(Value::as_f64)
        && length < minimum
    {
        return Err(format!(
            "must contain at least {} {}",
            cut(minimum),
            item_word(minimum)
        ));
    }
    if let Some(maximum) = spec.get("maxItems").and_then(Value::as_f64)
        && length > maximum
    {
        return Err(format!(
            "must contain at most {} {}",
            cut(maximum),
            item_word(maximum)
        ));
    }
    if let Some(item) = spec.get("items")
        && item.is_object()
    {
        for entry in items {
            check_value(item, entry)
                .map_err(|problem| format!("contains an item that {problem}"))?;
        }
    }
    Ok(())
}

/// 数量正好是 1 时用单数。
fn item_word(count: f64) -> &'static str {
    if count == 1.0 { "item" } else { "items" }
}

/// 把取值范围写成便于阅读的列表。
fn list(options: &[Value]) -> String {
    options
        .iter()
        .map(|option| match option {
            Value::String(text) => format!("\"{text}\""),
            other => other.to_string(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// 去掉数值的小数部分，整数就写成整数。
fn cut(number: f64) -> f64 {
    if number.fract() == 0.0 {
        number.trunc()
    } else {
        number
    }
}

fn is_email(text: &str) -> bool {
    match text.split_once('@') {
        Some((local, domain)) => {
            !local.is_empty()
                && !domain.is_empty()
                && domain.contains('.')
                && !text.contains(char::is_whitespace)
        }
        None => false,
    }
}

fn is_uri(text: &str) -> bool {
    match text.split_once(':') {
        Some((scheme, rest)) => {
            !scheme.is_empty()
                && scheme.starts_with(|first: char| first.is_ascii_alphabetic())
                && scheme
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
                && !rest.is_empty()
                && !text.contains(char::is_whitespace)
        }
        None => false,
    }
}

/// `YYYY-MM-DD`，月份 1 到 12，日期 1 到 31。
fn is_date(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() != 10
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !bytes
            .iter()
            .enumerate()
            .all(|(index, byte)| matches!(index, 4 | 7) || byte.is_ascii_digit())
    {
        return false;
    }
    let month = text[5..7].parse::<u8>().unwrap_or(0);
    let day = text[8..10].parse::<u8>().unwrap_or(0);
    (1..=12).contains(&month) && (1..=31).contains(&day)
}

/// RFC 3339 的日期时间：`YYYY-MM-DD`、`T`、`HH:MM:SS`、可选的小数秒和时区。
fn is_date_time(text: &str) -> bool {
    let Some((date, time)) = text.split_once('T') else {
        return false;
    };
    if !is_date(date) {
        return false;
    }
    let bytes = time.as_bytes();
    if bytes.len() < 8 || bytes[2] != b':' || bytes[5] != b':' {
        return false;
    }
    let hour = time[0..2].parse::<u8>().unwrap_or(255);
    let minute = time[3..5].parse::<u8>().unwrap_or(255);
    let second = time[6..8].parse::<u8>().unwrap_or(255);
    if hour > 23 || minute > 59 || second > 60 {
        return false;
    }
    let mut zone = &time[8..];
    if let Some(rest) = zone.strip_prefix('.') {
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return false;
        }
        zone = &rest[digits..];
    }
    matches!(zone, "Z" | "z")
        || (zone.len() == 6
            && matches!(zone.as_bytes()[0], b'+' | b'-')
            && zone.as_bytes()[3] == b':'
            && zone
                .bytes()
                .enumerate()
                // 第 0 位是正负号，第 3 位是冒号，其余都是数字。
                .all(|(index, byte)| matches!(index, 0 | 3) || byte.is_ascii_digit()))
}

#[cfg(test)]
#[path = "../tests/unit/validation/tests.rs"]
mod tests;
