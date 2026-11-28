//! Explicit configuration validation before native preparation or update.
//! Schema libraries can adapt their issues here without becoming core dependencies.
use crate::{
    FiberHandle, Plugin, PrepareError, PrepareUpdateError, PreparedChange, PreparedPlugin,
    panic_boundary,
};
use std::{error::Error, fmt, sync::Arc};

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PathSegment {
    Field(String),
    Index(usize),
}

impl From<&str> for PathSegment {
    fn from(value: &str) -> Self {
        Self::Field(value.to_owned())
    }
}
impl From<String> for PathSegment {
    fn from(value: String) -> Self {
        Self::Field(value)
    }
}
impl From<usize> for PathSegment {
    fn from(value: usize) -> Self {
        Self::Index(value)
    }
}
impl fmt::Display for PathSegment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Field(value) => f.write_str(value),
            Self::Index(value) => value.fmt(f),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ValidationIssue {
    pub message: String,
    pub path: Vec<PathSegment>,
}
impl ValidationIssue {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            path: Vec::new(),
        }
    }
    pub fn at(mut self, path: impl IntoIterator<Item = PathSegment>) -> Self {
        self.path = path.into_iter().collect();
        self
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ValidationError {
    issues: Arc<[ValidationIssue]>,
}
impl ValidationError {
    /// Preserve order and duplicates; an empty issue list is still a validation error.
    pub fn new(issues: impl IntoIterator<Item = ValidationIssue>) -> Self {
        Self {
            issues: issues.into_iter().collect(),
        }
    }
    pub fn issues(&self) -> &[ValidationIssue] {
        &self.issues
    }
    /// Human-readable dotted path. Use the segments, not this string, for UI lookup.
    pub fn format_path(path: &[PathSegment]) -> String {
        path.iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(".")
    }
}
impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid config:\n")?;
        for (index, issue) in self.issues.iter().enumerate() {
            if index != 0 {
                f.write_str("\n")?;
            }
            write!(f, "  - {}", issue.message)?;
            if !issue.path.is_empty() {
                write!(f, " (at {})", Self::format_path(&issue.path))?;
            }
        }
        Ok(())
    }
}
impl Error for ValidationError {}

#[derive(Debug, thiserror::Error)]
pub enum ValidationFailure {
    #[error("{0}")]
    Issues(#[from] ValidationError),
    #[error("配置校验函数发生 panic")]
    Panicked,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigPrepareError<E: Error + Send + Sync + 'static> {
    #[error("配置校验失败：{0}")]
    Validation(#[source] ValidationFailure),
    #[error("插件配置准备失败")]
    Preparation(#[source] E),
}

type Validator<I, O> = dyn Fn(I) -> Result<O, ValidationError> + Send + Sync + 'static;

/// A typed adapter, not a schema language or a second plugin host.
/// Input and output are local preparation values and need not be Send or Clone.
pub struct ConfigSchema<I, O> {
    validate: Arc<Validator<I, O>>,
}
impl<I, O> Clone for ConfigSchema<I, O> {
    fn clone(&self) -> Self {
        Self {
            validate: self.validate.clone(),
        }
    }
}
impl<I, O> ConfigSchema<I, O> {
    pub fn new<F>(validate: F) -> Self
    where
        F: Fn(I) -> Result<O, ValidationError> + Send + Sync + 'static,
    {
        Self {
            validate: Arc::new(validate),
        }
    }
    pub fn validate(&self, input: I) -> Result<O, ValidationFailure> {
        panic_boundary::run(|| (self.validate)(input))
            .map_err(|_| ValidationFailure::Panicked)?
            .map_err(ValidationFailure::Issues)
    }
    pub fn prepare<P: Plugin<Config = O>>(
        &self,
        plugin: P,
        input: I,
    ) -> Result<PreparedPlugin<P>, ConfigPrepareError<PrepareError<P>>> {
        let config = self
            .validate(input)
            .map_err(ConfigPrepareError::Validation)?;
        PreparedPlugin::prepare(plugin, config).map_err(ConfigPrepareError::Preparation)
    }
    pub fn prepare_update<P: Plugin<Config = O>>(
        &self,
        fiber: &FiberHandle,
        input: I,
    ) -> Result<PreparedChange<P>, ConfigPrepareError<PrepareUpdateError<P>>> {
        let config = self
            .validate(input)
            .map_err(ConfigPrepareError::Validation)?;
        fiber
            .prepare_update::<P>(config)
            .map_err(ConfigPrepareError::Preparation)
    }
}
