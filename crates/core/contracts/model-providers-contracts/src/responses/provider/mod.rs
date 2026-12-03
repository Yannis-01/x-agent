#[doc = "ProviderAuthStatusResponseSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct ProviderAuthStatusResponse {
    #[doc = "Provider ID"]
    #[serde(rename = "providerID")]
    pub provider_id: String,
    #[doc = "是否已认证（存在 apiKey）"]
    pub authenticated: bool,
}

#[doc = "操作结果数据"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ProviderCrudResponseData {
    #[schemars(required)]
    #[serde(
        rename = "providerID",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub provider_id: Option<String>,
    #[schemars(required)]
    #[serde(
        rename = "modelID",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub model_id: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub name: Option<String>,
}

#[doc = "ProviderCrudResponseSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct ProviderCrudResponse {
    #[doc = "操作是否成功"]
    pub success: bool,
    #[doc = "操作结果描述"]
    pub message: String,
    #[doc = "操作结果数据"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub data: Option<ProviderCrudResponseData>,
}

#[doc = "ProviderTestResponseSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct ProviderTestResponse {
    #[doc = "测试是否成功"]
    pub success: bool,
    #[doc = "模型响应内容"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub response: Option<String>,
    #[doc = "测试耗时（毫秒）"]
    #[schemars(required, transform = core_wire::openapi_support::without_number_format)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub time: Option<f64>,
    #[doc = "错误或附加信息"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub message: Option<String>,
}

#[doc = "POST /provider/add (`provider.add`). 200 application/json. Operation result"]
pub type ProviderAddResponse200 = crate::responses::provider::ProviderCrudResponse;

#[doc = "PATCH /provider/edit (`provider.edit`). 200 application/json. Operation result"]
pub type ProviderEditResponse200 = crate::responses::provider::ProviderCrudResponse;

#[doc = "DELETE /provider/delete (`provider.delete`). 200 application/json. Operation result"]
pub type ProviderDeleteResponse200 = crate::responses::provider::ProviderCrudResponse;

#[doc = "POST /provider/model/add (`provider.model.add`). 200 application/json. Operation result"]
pub type ProviderModelAddResponse200 = crate::responses::provider::ProviderCrudResponse;

#[doc = "PATCH /provider/model/edit (`provider.model.edit`). 200 application/json. Operation result"]
pub type ProviderModelEditResponse200 = crate::responses::provider::ProviderCrudResponse;

#[doc = "DELETE /provider/model/delete (`provider.model.delete`). 200 application/json. Operation result"]
pub type ProviderModelDeleteResponse200 = crate::responses::provider::ProviderCrudResponse;

#[doc = "POST /provider/test (`provider.test`). 200 application/json. Test result"]
pub type ProviderTestResponse200 = crate::responses::provider::ProviderTestResponse;

#[doc = "POST /provider/auth/set (`provider.auth.set`). 200 application/json. Operation result"]
pub type ProviderAuthSetResponse200 = crate::responses::provider::ProviderCrudResponse;

#[doc = "POST /provider/auth/remove (`provider.auth.remove`). 200 application/json. Operation result"]
pub type ProviderAuthRemoveResponse200 = crate::responses::provider::ProviderCrudResponse;

#[doc = "POST /provider/auth/get (`provider.auth.get`). 200 application/json. Auth status"]
pub type ProviderAuthGetResponse200 = crate::responses::provider::ProviderAuthStatusResponse;

#[doc = "POST /provider/disable (`provider.disable`). 200 application/json. Operation result"]
pub type ProviderDisableResponse200 = crate::responses::provider::ProviderCrudResponse;

#[doc = "POST /provider/enable (`provider.enable`). 200 application/json. Operation result"]
pub type ProviderEnableResponse200 = crate::responses::provider::ProviderCrudResponse;
