#[doc = "TypeReloadResultSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ReloadResultResultsValue {
    #[schemars(transform = crate::openapi_support::without_number_format, extend("minimum" = 0, "maximum" = 9007199254740991_i64))]
    pub success: i64,
    #[schemars(transform = crate::openapi_support::without_number_format, extend("minimum" = 0, "maximum" = 9007199254740991_i64))]
    pub failed: i64,
    pub errors: Vec<String>,
}

#[doc = "ReloadResultSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct ReloadResult {
    #[schemars(extend("propertyNames" = {"type":"string"}))]
    pub results: ::std::collections::BTreeMap<String, ReloadResultResultsValue>,
}

#[doc = "POST /server/reload (`server.reload`). 200 application/json. 按类型的重新加载结果状态"]
pub type ServerReloadResponse200 = crate::responses::server::ReloadResult;
