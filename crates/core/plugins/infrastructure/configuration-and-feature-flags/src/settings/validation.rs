use super::SettingsValue as Value;
use super::{
    ConfigSource, Document, FieldDiagnostic, FieldSpec, FieldType, FieldValidator, Registration,
    SettingsError,
};

pub(super) fn validate_registration(
    registration: &Registration,
    source: Option<ConfigSource>,
    values: &Document,
) -> Result<Vec<FieldDiagnostic>, SettingsError> {
    match &registration.validator {
        FieldValidator::DeclaredFields => Ok(validate_registered_fields(
            &registration.fields,
            source,
            values,
        )),
        FieldValidator::Plugin { validate, .. } => Ok(validate(source, values)),
        FieldValidator::Unavailable => Err(SettingsError::Unavailable(format!(
            "{} has no validator",
            registration.owner
        ))),
    }
}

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
                && !in_range(number, field.minimum.as_ref(), field.maximum.as_ref())
            {
                issues.push(issue("Number is outside the allowed range"));
            }
        }
        if let Some(obj) = value.as_object() {
            self.check_children(path, source, obj, issues);
        }
    }
}
fn in_range(
    number: &super::SettingsNumber,
    minimum: Option<&super::SettingsNumber>,
    maximum: Option<&super::SettingsNumber>,
) -> bool {
    minimum.is_none_or(|min| number >= min) && maximum.is_none_or(|max| number <= max)
}
