//! Provider catalog and session model selection exposed over HTTP.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ModelReference {
    pub provider_id: String,
    pub model_id: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SelectSessionModelRequest {
    pub selection: SessionModelSelection,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SessionModelSelection {
    Fixed { model: ModelReference },
    Default,
}

#[derive(Deserialize, Serialize)]
pub struct SessionModelSelectionResponse {
    pub model_selection: ModelReference,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetDefaultModelRequest {
    #[serde(deserialize_with = "Option::deserialize")]
    pub model: Option<ModelReference>,
}

#[derive(Serialize)]
pub struct DefaultModelPreferenceResponse {
    pub model: Option<ModelReference>,
    pub deployment_default: Option<ModelReference>,
}

#[derive(Deserialize, Serialize)]
pub struct ProviderConfigProvidersResult {
    pub providers: Vec<ProviderConfigProvider>,
    pub default: BTreeMap<String, String>,
}

#[derive(Deserialize, Serialize)]
pub struct ProviderConfigProvider {
    pub id: String,
    pub name: String,
    pub env: Vec<String>,
    pub options: BTreeMap<String, serde_json::Value>,
    pub models: BTreeMap<String, ProviderConfigModel>,
}

#[derive(Default, Deserialize, Serialize)]
pub struct ProviderConfigModel {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disabled_reason: Option<String>,
}
