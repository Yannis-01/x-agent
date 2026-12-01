#[doc = "Validate response schema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct ValidateResponse {
    #[doc = "Whether validation was successful"]
    pub success: bool,
    #[doc = "Success or failure message"]
    pub message: String,
    #[doc = "Error code (only present on failure)"]
    #[schemars(required)]
    #[serde(
        rename = "errorCode",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub error_code: Option<String>,
}

#[doc = "AuthProviderTypeSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
pub enum AuthProviderType {
    #[serde(rename = "idaas")]
    Idaas,
    #[serde(rename = "devuc")]
    Devuc,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum LoginResultStatus {
    #[serde(rename = "pending")]
    Pending,
    #[serde(rename = "completed")]
    Completed,
}

#[doc = "LoginResultSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct LoginResult {
    pub status: LoginResultStatus,
    #[schemars(required)]
    #[serde(
        rename = "oauthUrl",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub oauth_url: Option<String>,
    #[schemars(required)]
    #[serde(
        rename = "challengeId",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub challenge_id: Option<String>,
    #[schemars(with = "crate::requests::auth::LoginProvider")]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub provider: Option<crate::requests::auth::LoginProvider>,
    #[schemars(required)]
    #[serde(
        rename = "accountId",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub account_id: Option<String>,
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("minimum" = 0, "maximum" = 9007199254740991_i64))]
    #[serde(
        rename = "authVersion",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub auth_version: Option<i64>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum DiagnosticIssueLevel {
    #[serde(rename = "error")]
    Error,
    #[serde(rename = "warn")]
    Warn,
    #[serde(rename = "info")]
    Info,
}

#[doc = "DiagnosticIssueSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct DiagnosticIssue {
    pub level: DiagnosticIssueLevel,
    pub code: String,
    pub message: String,
    pub action: String,
}

#[doc = "AuthStatusResultSchema"]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct AuthStatusResult {
    pub authenticated: bool,
    #[schemars(
        with = "crate::openapi_support::NullableUnion<crate::responses::auth::AuthProviderType>"
    )]
    #[serde(deserialize_with = "crate::openapi_support::nullable")]
    pub provider: Option<crate::responses::auth::AuthProviderType>,
    #[schemars(with = "crate::openapi_support::Nullable<String>")]
    #[serde(
        rename = "accountId",
        deserialize_with = "crate::openapi_support::nullable"
    )]
    pub account_id: Option<String>,
    #[schemars(transform = crate::openapi_support::without_number_format, extend("minimum" = 0, "maximum" = 9007199254740991_i64))]
    #[serde(rename = "authVersion")]
    pub auth_version: i64,
    #[schemars(with = "crate::openapi_support::NullableUnion<i64>", transform = crate::openapi_support::nullable_safe_integer)]
    #[serde(
        rename = "expiresAt",
        deserialize_with = "crate::openapi_support::nullable"
    )]
    pub expires_at: Option<i64>,
    pub expired: bool,
    #[schemars(with = "crate::openapi_support::Nullable<String>")]
    #[serde(deserialize_with = "crate::openapi_support::nullable")]
    pub env: Option<String>,
    #[schemars(
        with = "crate::openapi_support::NullableUnion<Vec<crate::responses::auth::DiagnosticIssue>>"
    )]
    #[serde(deserialize_with = "crate::openapi_support::nullable")]
    pub diagnostic: Option<Vec<crate::responses::auth::DiagnosticIssue>>,
}
impl ::std::fmt::Debug for AuthStatusResult {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("AuthStatusResult")
            .field("authenticated", &self.authenticated)
            .field("provider", &self.provider)
            .field("account_id", &self.account_id)
            .field("auth_version", &self.auth_version)
            .field("expires_at", &self.expires_at)
            .field("expired", &self.expired)
            .field("diagnostic", &self.diagnostic)
            .finish_non_exhaustive()
    }
}

#[doc = "SetXAuthToken result schema"]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct SetXAuthTokenResult {
    #[doc = "Whether the token was set successfully"]
    pub success: bool,
    #[doc = "w3account obtained from token verification"]
    #[serde(rename = "accountId")]
    pub account_id: String,
    #[doc = "DevUC environment identifier (prod/gamma)"]
    pub env: String,
    #[doc = "Token expiry timestamp in milliseconds"]
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "expiresAt")]
    pub expires_at: f64,
}
impl ::std::fmt::Debug for SetXAuthTokenResult {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("SetXAuthTokenResult")
            .field("success", &self.success)
            .field("account_id", &self.account_id)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

#[doc = "POST /auth/validate (`auth.validate`). 200 application/json. Validation result"]
pub type AuthValidateResponse200 = crate::responses::auth::ValidateResponse;

#[doc = "POST /auth/login (`auth.login`). 200 application/json. Login result with provider, accountId, and authVersion."]
pub type AuthLoginResponse200 = crate::responses::auth::LoginResult;

#[doc = "POST /auth/login/mfa (`auth.login.mfa`). 200 application/json. Login result identical to a successful POST /auth/login."]
pub type AuthLoginMfaResponse200 = crate::responses::auth::LoginResult;

#[doc = "GET /auth/status (`auth.status`). 200 application/json. Authentication status with provider, accountId, authVersion, expiresAt."]
pub type AuthStatusResponse200 = crate::responses::auth::AuthStatusResult;

#[doc = "POST /auth/set-x-auth-token (`auth.set_x_auth_token`). 200 application/json. Token set successfully with accountId, env, expiresAt."]
pub type AuthSetXAuthTokenResponse200 = crate::responses::auth::SetXAuthTokenResult;
