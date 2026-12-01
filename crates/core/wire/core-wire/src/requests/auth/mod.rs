#[doc = "Validate request schema"]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(transform = crate::openapi_support::implicit_additional_properties, extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
pub struct ValidateRequest {
    #[doc = "Application ID in reverse domain format (e.g., com.example.app)"]
    #[schemars(extend("minLength" = 1, "maxLength" = 256))]
    #[serde(rename = "appId")]
    pub app_id: String,
    #[doc = "API key in Base64 encoded format"]
    #[schemars(extend("minLength" = 1, "maxLength" = 1024))]
    #[serde(rename = "apiKey")]
    pub api_key: String,
    #[serde(
        flatten,
        serialize_with = "ValidateRequest::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ValidateRequest {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["appId", "apiKey"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ValidateRequest {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ValidateRequest")
            .field("app_id", &self.app_id)
            .finish_non_exhaustive()
    }
}

#[doc = "LoginProviderSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
pub enum LoginProvider {
    #[serde(rename = "devuc")]
    Devuc,
    #[serde(rename = "idaas")]
    Idaas,
}

#[doc = "LoginCredentialsSchema"]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct LoginCredentials {
    #[schemars(required, extend("minLength" = 1))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub username: Option<String>,
    #[schemars(required, extend("minLength" = 1))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub password: Option<String>,
    #[schemars(required, extend("minLength" = 20))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub token: Option<String>,
    #[schemars(required)]
    #[serde(
        rename = "deviceId",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub device_id: Option<String>,
}
impl ::std::fmt::Debug for LoginCredentials {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("LoginCredentials")
            .field("username", &self.username)
            .field("device_id", &self.device_id)
            .finish_non_exhaustive()
    }
}

#[doc = "LoginRequestSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct LoginRequest {
    pub provider: crate::requests::auth::LoginProvider,
    #[schemars(with = "crate::requests::auth::LoginCredentials")]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub credentials: Option<crate::requests::auth::LoginCredentials>,
    #[doc = "是否自动打开浏览器完成 OAuth 登录"]
    #[schemars(required, extend("default" = true))]
    #[serde(
        rename = "openBrowser",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub open_browser: Option<bool>,
}

#[doc = "MfaLoginRequestSchema"]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct MfaLoginRequest {
    #[schemars(extend("minLength" = 1))]
    #[serde(rename = "challengeId")]
    pub challenge_id: String,
    #[schemars(extend("minLength" = 4, "maxLength" = 8, "pattern" = "^\\d+$"))]
    pub code: String,
}
impl ::std::fmt::Debug for MfaLoginRequest {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("MfaLoginRequest")
            .field("challenge_id", &self.challenge_id)
            .finish_non_exhaustive()
    }
}

#[doc = "SetXAuthToken request schema"]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(transform = crate::openapi_support::implicit_additional_properties, extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
pub struct SetXAuthTokenRequest {
    #[doc = "x-auth-token value (length >= 20, charset [a-zA-Z0-9._:-])"]
    #[schemars(extend("minLength" = 20, "pattern" = "^[a-zA-Z0-9._:-]+$"))]
    #[serde(rename = "xAuthToken")]
    pub x_auth_token: String,
    #[doc = "Whether to write credentials at project level (aligns with CLI --project)"]
    #[schemars(required, extend("default" = false))]
    #[serde(
        rename = "isProject",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub is_project: Option<bool>,
    #[doc = "Project root path, effective when isProject=true (aligns with CLI --project-path)"]
    #[schemars(required)]
    #[serde(
        rename = "projectPath",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub project_path: Option<String>,
    #[serde(
        flatten,
        serialize_with = "SetXAuthTokenRequest::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl SetXAuthTokenRequest {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["xAuthToken", "isProject", "projectPath"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for SetXAuthTokenRequest {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("SetXAuthTokenRequest")
            .field("is_project", &self.is_project)
            .field("project_path", &self.project_path)
            .finish_non_exhaustive()
    }
}

#[doc = "POST /auth/validate (`auth.validate`)."]
pub type AuthValidateBody = crate::requests::auth::ValidateRequest;

#[doc = "POST /auth/login (`auth.login`)."]
pub type AuthLoginBody = crate::requests::auth::LoginRequest;

#[doc = "POST /auth/login/mfa (`auth.login.mfa`)."]
pub type AuthLoginMfaBody = crate::requests::auth::MfaLoginRequest;

#[doc = "POST /auth/set-x-auth-token (`auth.set_x_auth_token`)."]
pub type AuthSetXAuthTokenBody = crate::requests::auth::SetXAuthTokenRequest;
