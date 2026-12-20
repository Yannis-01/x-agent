#[doc = "ProviderAddRequestSchema"]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct ProviderAddRequest {
    #[doc = "Provider 唯一标识，不能与内置 provider 重复"]
    #[schemars(extend("minLength" = 1))]
    #[serde(rename = "providerID")]
    pub provider_id: String,
    #[doc = "Provider 显示名称（可选，为空时回退到 providerID）"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub name: Option<String>,
    #[doc = "NPM 包名（如 @ai-sdk/openai-compatible）"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub npm: Option<String>,
    #[doc = "API base URL"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub api: Option<String>,
    #[doc = "API Key 环境变量名列表"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub env: Option<Vec<String>>,
    #[doc = "Provider 选项（baseURL、apiKey 等）"]
    #[schemars(required, extend("propertyNames" = {"type":"string"}), transform = core_wire::openapi_support::open_properties)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub options: Option<::std::collections::BTreeMap<String, ::serde_json::Value>>,
    #[doc = "Provider 下的模型配置字典"]
    #[schemars(required, extend("propertyNames" = {"type":"string"}), transform = core_wire::openapi_support::open_properties)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub models: Option<::std::collections::BTreeMap<String, ::serde_json::Value>>,
}
impl ::std::fmt::Debug for ProviderAddRequest {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ProviderAddRequest")
            .field("provider_id", &self.provider_id)
            .field("name", &self.name)
            .field("npm", &self.npm)
            .field("api", &self.api)
            .field("options", &self.options)
            .field("models", &self.models)
            .finish_non_exhaustive()
    }
}

#[doc = "ProviderEditRequestSchema"]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct ProviderEditRequest {
    #[doc = "要编辑的 Provider ID"]
    #[schemars(extend("minLength" = 1))]
    #[serde(rename = "providerID")]
    pub provider_id: String,
    #[doc = "Provider 显示名称"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub name: Option<String>,
    #[doc = "NPM 包名"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub npm: Option<String>,
    #[doc = "API base URL"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub api: Option<String>,
    #[doc = "API Key 环境变量名列表"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub env: Option<Vec<String>>,
    #[doc = "Provider 选项"]
    #[schemars(required, extend("propertyNames" = {"type":"string"}), transform = core_wire::openapi_support::open_properties)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub options: Option<::std::collections::BTreeMap<String, ::serde_json::Value>>,
}
impl ::std::fmt::Debug for ProviderEditRequest {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ProviderEditRequest")
            .field("provider_id", &self.provider_id)
            .field("name", &self.name)
            .field("npm", &self.npm)
            .field("api", &self.api)
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

#[doc = "ProviderDeleteRequestSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct ProviderDeleteRequest {
    #[doc = "要删除的 Provider ID"]
    #[schemars(extend("minLength" = 1))]
    #[serde(rename = "providerID")]
    pub provider_id: String,
}

#[doc = "ModelAddRequestSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct ModelAddRequest {
    #[doc = "所属 Provider ID"]
    #[schemars(extend("minLength" = 1))]
    #[serde(rename = "providerID")]
    pub provider_id: String,
    #[doc = "Model 唯一标识"]
    #[schemars(extend("minLength" = 1))]
    #[serde(rename = "modelID")]
    pub model_id: String,
    #[doc = "Model 显示名称"]
    #[schemars(extend("minLength" = 1))]
    pub name: String,
    #[doc = "上下文窗口大小（token）"]
    #[schemars(required, transform = core_wire::openapi_support::without_number_format, extend("exclusiveMinimum" = 0, "maximum" = 9007199254740991_i64))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub context: Option<i64>,
    #[doc = "最大输出 token"]
    #[schemars(required, transform = core_wire::openapi_support::without_number_format, extend("exclusiveMinimum" = 0, "maximum" = 9007199254740991_i64))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub output: Option<i64>,
    #[doc = "是否支持工具调用"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub tool_call: Option<bool>,
    #[doc = "是否支持附件"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub attachment: Option<bool>,
    #[doc = "是否支持推理"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub reasoning: Option<bool>,
    #[doc = "是否支持 temperature 参数"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub temperature: Option<bool>,
    #[doc = "输入成本"]
    #[schemars(required, transform = core_wire::openapi_support::without_number_format)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub cost_input: Option<f64>,
    #[doc = "输出成本"]
    #[schemars(required, transform = core_wire::openapi_support::without_number_format)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub cost_output: Option<f64>,
}

#[doc = "ModelEditRequestSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct ModelEditRequest {
    #[doc = "所属 Provider ID"]
    #[schemars(extend("minLength" = 1))]
    #[serde(rename = "providerID")]
    pub provider_id: String,
    #[doc = "要编辑的 Model ID"]
    #[schemars(extend("minLength" = 1))]
    #[serde(rename = "modelID")]
    pub model_id: String,
    #[doc = "修改后的 Model ID，省略时保持原 ID"]
    #[schemars(required, extend("minLength" = 1))]
    #[serde(
        rename = "newModelID",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub new_model_id: Option<String>,
    #[doc = "Model 显示名称"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub name: Option<String>,
    #[doc = "上下文窗口大小（token）"]
    #[schemars(required, transform = core_wire::openapi_support::without_number_format, extend("exclusiveMinimum" = 0, "maximum" = 9007199254740991_i64))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub context: Option<i64>,
    #[doc = "最大输出 token"]
    #[schemars(required, transform = core_wire::openapi_support::without_number_format, extend("exclusiveMinimum" = 0, "maximum" = 9007199254740991_i64))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub output: Option<i64>,
    #[doc = "是否支持工具调用"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub tool_call: Option<bool>,
    #[doc = "是否支持附件"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub attachment: Option<bool>,
    #[doc = "是否支持推理"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub reasoning: Option<bool>,
    #[doc = "是否支持 temperature 参数"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub temperature: Option<bool>,
    #[doc = "输入成本"]
    #[schemars(required, transform = core_wire::openapi_support::without_number_format)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub cost_input: Option<f64>,
    #[doc = "输出成本"]
    #[schemars(required, transform = core_wire::openapi_support::without_number_format)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub cost_output: Option<f64>,
}

#[doc = "ModelDeleteRequestSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct ModelDeleteRequest {
    #[doc = "所属 Provider ID"]
    #[schemars(extend("minLength" = 1))]
    #[serde(rename = "providerID")]
    pub provider_id: String,
    #[doc = "要删除的 Model ID"]
    #[schemars(extend("minLength" = 1))]
    #[serde(rename = "modelID")]
    pub model_id: String,
}

#[doc = "认证类型，当前仅支持 api（API Key）"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum ProviderAuthSetRequestAuthType {
    #[serde(rename = "api")]
    Api,
}

#[doc = "认证信息"]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ProviderAuthSetRequestAuth {
    #[doc = "认证类型，当前仅支持 api（API Key）"]
    #[serde(rename = "type")]
    pub field_type: ProviderAuthSetRequestAuthType,
    #[doc = "API Key 值"]
    #[schemars(extend("minLength" = 1))]
    pub key: String,
}
impl ::std::fmt::Debug for ProviderAuthSetRequestAuth {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ProviderAuthSetRequestAuth")
            .field("field_type", &self.field_type)
            .finish_non_exhaustive()
    }
}

#[doc = "ProviderAuthSetRequestSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct ProviderAuthSetRequest {
    #[doc = "要设置认证的 Provider ID"]
    #[schemars(extend("minLength" = 1))]
    #[serde(rename = "providerID")]
    pub provider_id: String,
    #[doc = "认证信息"]
    pub auth: ProviderAuthSetRequestAuth,
}

#[doc = "ProviderAuthRemoveRequestSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct ProviderAuthRemoveRequest {
    #[doc = "要移除认证的 Provider ID"]
    #[schemars(extend("minLength" = 1))]
    #[serde(rename = "providerID")]
    pub provider_id: String,
}

#[doc = "ProviderAuthGetRequestSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct ProviderAuthGetRequest {
    #[doc = "要查询认证状态的 Provider ID"]
    #[schemars(extend("minLength" = 1))]
    #[serde(rename = "providerID")]
    pub provider_id: String,
}

#[doc = "ProviderTestRequestSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct ProviderTestRequest {
    #[doc = "Provider ID"]
    #[schemars(extend("minLength" = 1))]
    pub provider: String,
    #[doc = "Model ID"]
    #[schemars(extend("minLength" = 1))]
    pub model: String,
    #[doc = "自定义测试 prompt"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub prompt: Option<String>,
}

#[doc = "ProviderDisableRequestSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct ProviderDisableRequest {
    #[doc = "要禁用的 Provider ID"]
    #[schemars(extend("minLength" = 1))]
    #[serde(rename = "providerID")]
    pub provider_id: String,
}

#[doc = "ProviderEnableRequestSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct ProviderEnableRequest {
    #[doc = "要启用的 Provider ID"]
    #[schemars(extend("minLength" = 1))]
    #[serde(rename = "providerID")]
    pub provider_id: String,
}

#[doc = "POST /provider/add (`provider.add`)."]
pub type ProviderAddBody = crate::requests::provider::ProviderAddRequest;

#[doc = "PATCH /provider/edit (`provider.edit`)."]
pub type ProviderEditBody = crate::requests::provider::ProviderEditRequest;

#[doc = "DELETE /provider/delete (`provider.delete`)."]
pub type ProviderDeleteBody = crate::requests::provider::ProviderDeleteRequest;

#[doc = "POST /provider/model/add (`provider.model.add`)."]
pub type ProviderModelAddBody = crate::requests::provider::ModelAddRequest;

#[doc = "PATCH /provider/model/edit (`provider.model.edit`)."]
pub type ProviderModelEditBody = crate::requests::provider::ModelEditRequest;

#[doc = "DELETE /provider/model/delete (`provider.model.delete`)."]
pub type ProviderModelDeleteBody = crate::requests::provider::ModelDeleteRequest;

#[doc = "POST /provider/test (`provider.test`)."]
pub type ProviderTestBody = crate::requests::provider::ProviderTestRequest;

#[doc = "POST /provider/auth/set (`provider.auth.set`)."]
pub type ProviderAuthSetBody = crate::requests::provider::ProviderAuthSetRequest;

#[doc = "POST /provider/auth/remove (`provider.auth.remove`)."]
pub type ProviderAuthRemoveBody = crate::requests::provider::ProviderAuthRemoveRequest;

#[doc = "POST /provider/auth/get (`provider.auth.get`)."]
pub type ProviderAuthGetBody = crate::requests::provider::ProviderAuthGetRequest;

#[doc = "POST /provider/disable (`provider.disable`)."]
pub type ProviderDisableBody = crate::requests::provider::ProviderDisableRequest;

#[doc = "POST /provider/enable (`provider.enable`)."]
pub type ProviderEnableBody = crate::requests::provider::ProviderEnableRequest;
