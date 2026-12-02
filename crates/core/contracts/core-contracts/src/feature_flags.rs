//! Data shared by providers, Cordis services, and feature consumers.

use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::HashMap;

pub type FeatureAttributes = HashMap<String, Value>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OverrideLevel {
    Session,
    Process,
    Remote,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FeatureValueType {
    Boolean,
    Number,
    String,
    Json,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FeatureSource {
    Override(OverrideLevel),
    Force,
    Rollout,
    Experiment,
    RemoteDefault,
    Default,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FeatureEvaluation {
    pub value: Value,
    pub value_type: FeatureValueType,
    pub source: FeatureSource,
    pub variant: Option<String>,
    pub experiment_id: Option<String>,
}

impl FeatureEvaluation {
    pub fn new(value: Value, source: FeatureSource) -> Self {
        let value_type = match &value {
            Value::Bool(_) => FeatureValueType::Boolean,
            Value::Number(_) => FeatureValueType::Number,
            Value::String(_) => FeatureValueType::String,
            _ => FeatureValueType::Json,
        };
        Self {
            value,
            value_type,
            source,
            variant: None,
            experiment_id: None,
        }
    }

    pub fn is_on(&self) -> bool {
        match &self.value {
            Value::Bool(value) => *value,
            Value::String(value) => value == "true",
            _ => false,
        }
    }

    pub fn into_value_or<T: DeserializeOwned>(self, default: T) -> T {
        if self.source == FeatureSource::Default {
            return default;
        }
        serde_json::from_value(self.value).unwrap_or(default)
    }
}

impl Default for FeatureEvaluation {
    fn default() -> Self {
        Self::new(Value::Null, FeatureSource::Default)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[error("unknown feature flag attribute: {0}")]
pub struct UnknownFeatureAttribute(pub String);
