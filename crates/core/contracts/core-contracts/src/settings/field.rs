use super::{ConfigSource, Document, FieldDiagnostic, SettingsError, WritableSource};
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldType {
    String,
    Number,
    Integer,
    Boolean,
    Object,
    Array,
}

/// A field's public logical name may differ from its absolute storage path.
#[derive(Clone, Debug, PartialEq)]
pub struct FieldSpec {
    pub path: String,
    pub kind: FieldType,
    pub stored_at: Option<String>,
    pub properties: Vec<FieldSpec>,
    pub default: Option<Value>,
    pub required: bool,
    pub open: bool,
    pub private: bool,
    pub minimum: Option<f64>,
    pub maximum: Option<f64>,
    pub writable: Option<Vec<WritableSource>>,
}
impl FieldSpec {
    pub fn new(path: impl Into<String>, kind: FieldType) -> Self {
        Self {
            path: path.into(),
            kind,
            stored_at: None,
            properties: Vec::new(),
            default: None,
            required: false,
            open: false,
            private: false,
            minimum: None,
            maximum: None,
            writable: None,
        }
    }
    pub fn string(path: impl Into<String>) -> Self {
        Self::new(path, FieldType::String)
    }
    pub fn number(path: impl Into<String>) -> Self {
        Self::new(path, FieldType::Number)
    }
    pub fn integer(path: impl Into<String>) -> Self {
        Self::new(path, FieldType::Integer)
    }
    pub fn boolean(path: impl Into<String>) -> Self {
        Self::new(path, FieldType::Boolean)
    }
    pub fn object(path: impl Into<String>) -> Self {
        Self::new(path, FieldType::Object)
    }
    pub fn array(path: impl Into<String>) -> Self {
        Self::new(path, FieldType::Array)
    }
    pub fn properties(mut self, fields: impl IntoIterator<Item = Self>) -> Self {
        self.properties = fields.into_iter().collect();
        self
    }
    pub fn stored_at(mut self, path: impl Into<String>) -> Self {
        self.stored_at = Some(path.into());
        self
    }
    pub fn default_value(mut self, value: impl Into<Value>) -> Self {
        self.default = Some(value.into());
        self
    }
    pub fn range(mut self, min: f64, max: f64) -> Self {
        self.minimum = Some(min);
        self.maximum = Some(max);
        self
    }
    pub fn required(mut self) -> Self {
        self.required = true;
        self
    }
    pub fn open(mut self) -> Self {
        self.open = true;
        self
    }
    pub fn private(mut self) -> Self {
        self.private = true;
        self
    }
    pub fn writable_in(mut self, sources: impl IntoIterator<Item = WritableSource>) -> Self {
        self.writable = Some(sources.into_iter().collect());
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompatEdit {
    pub from: String,
    pub to: String,
    pub value: Value,
}
#[derive(Debug)]
pub struct PathValues<'a> {
    pub old_path: &'a str,
    pub new_path: &'a str,
    pub old_value: Option<&'a Value>,
    pub new_value: Option<&'a Value>,
}
pub type ConvertSettings =
    fn(ConfigSource, &[PathValues<'_>]) -> Result<Vec<CompatEdit>, SettingsError>;
#[derive(Clone, Debug)]
pub struct ReadCompat {
    pub path_pairs: Vec<(String, String)>,
    /// Stable plugin-supplied implementation identifier. Change when conversion semantics change.
    pub rule_id: String,
    pub convert: ConvertSettings,
}
/// A plugin checks its own logical fields. Source=None requests final configuration checks.
/// Diagnostic paths identify fields relative to the settings root; messages must be safe to publish.
pub type ValidateSettings = fn(Option<ConfigSource>, &Document) -> Vec<FieldDiagnostic>;
pub type ProjectSettings = fn(&mut Document);

#[derive(Clone, Debug)]
pub enum FieldValidator {
    DeclaredFields,
    Plugin {
        rule_id: String,
        validate: ValidateSettings,
    },
    Unavailable,
}

#[derive(Clone, Debug)]
pub struct Registration {
    pub owner: String,
    pub fields: Vec<FieldSpec>,
    pub compat: Option<ReadCompat>,
    pub validator: FieldValidator,
    pub public_projection: Option<(String, ProjectSettings)>,
}
impl Registration {
    pub fn new(owner: impl Into<String>, fields: impl IntoIterator<Item = FieldSpec>) -> Self {
        Self {
            owner: owner.into(),
            fields: fields.into_iter().collect(),
            compat: None,
            validator: FieldValidator::DeclaredFields,
            public_projection: None,
        }
    }
    /// Owners whose business rules cannot currently execute may retain read-only declarations.
    pub fn without_validator(mut self) -> Self {
        self.validator = FieldValidator::Unavailable;
        self
    }

    pub fn validate(
        &self,
        source: Option<ConfigSource>,
        values: &Document,
    ) -> Result<Vec<FieldDiagnostic>, SettingsError> {
        match &self.validator {
            FieldValidator::DeclaredFields => Ok(super::validate_registered_fields(
                &self.fields,
                source,
                values,
            )),
            FieldValidator::Plugin { validate, .. } => Ok(validate(source, values)),
            FieldValidator::Unavailable => Err(SettingsError::Unavailable(format!(
                "{} has no validator",
                self.owner
            ))),
        }
    }

    pub fn with_compat(mut self, compat: ReadCompat) -> Self {
        self.compat = Some(compat);
        self
    }
    pub fn with_public_projection(
        mut self,
        id: impl Into<String>,
        project: ProjectSettings,
    ) -> Self {
        self.public_projection = Some((id.into(), project));
        self
    }
    pub fn with_validator(
        mut self,
        rule_id: impl Into<String>,
        validate: ValidateSettings,
    ) -> Self {
        self.validator = FieldValidator::Plugin {
            rule_id: rule_id.into(),
            validate,
        };
        self
    }
}
