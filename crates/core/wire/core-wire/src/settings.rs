//! ConfigInfo and ConfigPatch are bare JSON objects in both generations of the SDK.
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub type ConfigInfo = Map<String, Value>;
pub type ConfigPatch = Map<String, Value>;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConfigErrorEnvelope {
    pub error: ConfigFailure,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConfigFailure {
    pub code: String,
    pub error_code: String,
    pub message: String,
    pub details: Value,
}
