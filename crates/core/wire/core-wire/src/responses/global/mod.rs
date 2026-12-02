mod native;
pub use native::*;

#[doc = "GlobalHealthResponseSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct GlobalHealthResponse {
    pub healthy: bool,
    pub version: String,
}

#[doc = "GET /global/health (`global.health`). 200 application/json. Global health projection"]
pub type GlobalHealthResponse200 = crate::responses::global::GlobalHealthResponse;

#[doc = "GET /global/config (`global.config.get`). 200 application/json. Global config adapter response"]
pub type GlobalConfigGetResponse200 = crate::responses::config::ConfigInfo;

#[doc = "PATCH /global/config (`global.config.update`). 200 application/json. Patched global config adapter response"]
pub type GlobalConfigUpdateResponse200 = crate::responses::config::ConfigInfo;
