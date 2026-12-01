use super::{ConfigSource, Document, FieldDiagnostic, FieldSpec, FieldType};
use serde_json::Value;

/// An owner may call this helper from its own validator and add domain-specific checks.
pub fn validate_registered_fields(
    fields: &[FieldSpec],
    source: Option<ConfigSource>,
    values: &Document,
) -> Vec<FieldDiagnostic> {
    let mut root = FieldNode::default();
    for field in fields {
        root.insert(field);
    }
    let mut issues = Vec::new();
    root.check_children("", source, values, &mut issues);
    issues
}

// Both a dotted field and a nested declaration describe the same logical object.
// Include implicit parents so the object shape and its fixed children agree.
#[derive(Default)]
struct FieldNode<'a> {
    field: Option<&'a FieldSpec>,
    children: std::collections::BTreeMap<&'a str, FieldNode<'a>>,
    order: Vec<&'a str>,
}

impl<'a> FieldNode<'a> {
    fn insert(&mut self, spec: &'a FieldSpec) {
        let mut node = self;
        for key in spec.path.split('.') {
            node = node.children.entry(key).or_insert_with(|| {
                node.order.push(key);
                Self::default()
            });
        }
        node.field = Some(spec);
        for child in &spec.properties {
            node.insert(child);
        }
    }

    fn check_children(
        &self,
        parent: &str,
        source: Option<ConfigSource>,
        doc: &Document,
        issues: &mut Vec<FieldDiagnostic>,
    ) {
        for &key in &self.order {
            let node = &self.children[key];
            let path = if parent.is_empty() {
                key.to_owned()
            } else {
                format!("{parent}.{key}")
            };
            node.check(&path, source, doc.get(key), issues);
        }
    }

    fn check(
        &self,
        path: &str,
        source: Option<ConfigSource>,
        value: Option<&Value>,
        issues: &mut Vec<FieldDiagnostic>,
    ) {
        let issue = |message: &str| FieldDiagnostic {
            source,
            path: path.to_owned(),
            message: message.into(),
        };
        let Some(value) = value else {
            if source.is_none()
                && self
                    .field
                    .is_some_and(|field| field.required && !field.private)
            {
                issues.push(issue("Required setting is missing"));
            }
            if source.is_none() && self.field.is_none() {
                self.check_children(path, source, &Document::new(), issues);
            }
            return;
        };
        if value.is_null() && source.is_some() {
            return;
        }
        let kind = self.field.map_or(FieldType::Object, |field| field.kind);
        if !kind.accepts(value) {
            issues.push(issue(match kind {
                FieldType::Any => unreachable!(),
                FieldType::String => "Expected string",
                FieldType::Number => "Expected number",
                FieldType::Integer => "Expected integer",
                FieldType::Object => "Expected object",
                FieldType::Boolean => "Expected boolean",
                FieldType::Array => "Expected array",
            }));
            return;
        }
        if let Some(field) = self.field {
            if let Some(shape) = &field.shape
                && !shape.accepts_field(value, source.is_some(), |key| {
                    self.children.contains_key(key)
                })
            {
                issues.push(issue("Value does not match the declared setting shape"));
            }
            if let Some(number) = value.as_number()
                && (field.minimum.is_some() || field.maximum.is_some())
                && !in_range(number, field.minimum, field.maximum)
            {
                issues.push(issue("Number is outside the allowed range"));
            }
        }
        if let Some(obj) = value.as_object() {
            self.check_children(path, source, obj, issues);
        }
    }
}
pub(super) fn in_range(
    number: &serde_json::Number,
    minimum: Option<f64>,
    maximum: Option<f64>,
) -> bool {
    if minimum.is_none() && maximum.is_none() {
        return true;
    }
    let n = decimal_order(number.as_str());
    minimum.is_none_or(|min| n >= decimal_order(&min.to_string()))
        && maximum.is_none_or(|max| n <= decimal_order(&max.to_string()))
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

pub(super) fn is_integer(number: &str) -> bool {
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
