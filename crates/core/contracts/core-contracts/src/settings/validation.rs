use super::{ConfigSource, Document, FieldDiagnostic, FieldSpec, FieldType};
use serde_json::Value;

/// An owner may call this helper from its own validator and add domain-specific checks.
pub fn validate_registered_fields(
    fields: &[FieldSpec],
    source: Option<ConfigSource>,
    values: &Document,
) -> Vec<FieldDiagnostic> {
    let mut issues = Vec::new();
    for field in fields {
        check(field, "", source, values, &mut issues);
    }
    issues
}

fn find<'a>(doc: &'a Document, path: &str) -> Option<&'a Value> {
    let mut parts = path.split('.');
    let mut v = doc.get(parts.next()?)?;
    for key in parts {
        v = v.as_object()?.get(key)?;
    }
    Some(v)
}

fn check(
    field: &FieldSpec,
    parent: &str,
    source: Option<ConfigSource>,
    doc: &Document,
    issues: &mut Vec<FieldDiagnostic>,
) {
    let path = if parent.is_empty() {
        field.path.clone()
    } else {
        format!("{parent}.{}", field.path)
    };
    let issue = |message: &str| FieldDiagnostic {
        source,
        path: path.clone(),
        message: message.into(),
    };
    let Some(value) = find(doc, &field.path) else {
        if source.is_none() && field.required {
            issues.push(issue("Required setting is missing"));
        }
        return;
    };
    if value.is_null() && source.is_some() {
        return;
    }
    let valid = match field.kind {
        FieldType::String => value.is_string(),
        FieldType::Boolean => value.is_boolean(),
        FieldType::Number => value.is_number(),
        FieldType::Integer => value
            .as_number()
            .is_some_and(|n| is_integer(&n.to_string())),
        FieldType::Object => value.is_object(),
        FieldType::Array => value.is_array(),
    };
    if !valid {
        issues.push(issue(match field.kind {
            FieldType::String => "Expected string",
            FieldType::Number => "Expected number",
            FieldType::Integer => "Expected integer",
            FieldType::Boolean => "Expected boolean",
            FieldType::Object => "Expected object",
            FieldType::Array => "Expected array",
        }));
        return;
    }
    if let Some(number) = value.as_number()
        && (field.minimum.is_some() || field.maximum.is_some())
    {
        let n = decimal_order(number.as_str());
        let in_range = field
            .minimum
            .is_none_or(|min| n >= decimal_order(&min.to_string()))
            && field
                .maximum
                .is_none_or(|max| n <= decimal_order(&max.to_string()));
        if !in_range {
            issues.push(issue("Number is outside the allowed range"));
        }
    }
    if let Some(obj) = value.as_object() {
        for sub in &field.properties {
            check(sub, &path, source, obj, issues);
        }
    }
}
/// Compare a JSON decimal to the finite schema bounds without rounding its significant digits.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum DecimalOrder {
    Negative(std::cmp::Reverse<(i128, String)>),
    Zero,
    Positive(i128, String),
}

fn decimal_order(number: &str) -> DecimalOrder {
    let unsigned = number.strip_prefix('-').unwrap_or(number);
    let (mantissa, exponent) = unsigned.split_once(['e', 'E']).unwrap_or((unsigned, "0"));
    let (int, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = format!("{int}{frac}");
    let significant = digits.trim_start_matches('0');
    if significant.is_empty() {
        return DecimalOrder::Zero;
    }
    let exponent = exponent.parse::<i128>().unwrap_or_else(|_| {
        if exponent.starts_with('-') {
            i128::MIN
        } else {
            i128::MAX
        }
    });
    let order =
        exponent.saturating_add(int.len() as i128 - (digits.len() - significant.len()) as i128);
    let digits = significant.trim_end_matches('0').to_owned();
    if number.starts_with('-') {
        DecimalOrder::Negative(std::cmp::Reverse((order, digits)))
    } else {
        DecimalOrder::Positive(order, digits)
    }
}

fn is_integer(number: &str) -> bool {
    let (mantissa, exponent) = number.split_once(['e', 'E']).unwrap_or((number, "0"));
    let frac = mantissa.split_once('.').map_or(0, |(_, f)| f.len());
    let exp = exponent.parse::<i64>().unwrap_or_else(|_| {
        if exponent.starts_with('-') {
            i64::MIN
        } else {
            i64::MAX
        }
    });
    let digits = mantissa.trim_start_matches('-').replace('.', "");
    let needed = (frac as i64).saturating_sub(exp);
    needed <= 0
        || digits.bytes().all(|b| b == b'0')
        || digits.bytes().rev().take_while(|&b| b == b'0').count() as i64 >= needed
}
