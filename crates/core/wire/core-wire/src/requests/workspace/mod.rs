#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
pub enum PermissionMode {
    #[serde(rename = "default")]
    Default,
    #[serde(rename = "acceptEdits")]
    AcceptEdits,
    #[serde(rename = "bypassPermissions")]
    BypassPermissions,
    #[serde(rename = "dontAsk")]
    DontAsk,
    #[serde(rename = "plan")]
    Plan,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct WorkspaceCreateRequestPermissionPolicy {
    pub mode: crate::requests::workspace::PermissionMode,
    #[serde(
        flatten,
        serialize_with = "WorkspaceCreateRequestPermissionPolicy::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl WorkspaceCreateRequestPermissionPolicy {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(fields, &["mode"], serializer)
    }
}
impl ::std::fmt::Debug for WorkspaceCreateRequestPermissionPolicy {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("WorkspaceCreateRequestPermissionPolicy")
            .field("mode", &self.mode)
            .finish_non_exhaustive()
    }
}

#[doc = "WorkspaceCreateRequestSchema"]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(transform = crate::openapi_support::implicit_additional_properties, extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
pub struct WorkspaceCreateRequest {
    pub cwd: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub additional_roots: Option<Vec<String>>,
    #[schemars(required, extend("propertyNames" = {"type":"string"}))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub env: Option<::std::collections::BTreeMap<String, String>>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub permission_policy: Option<WorkspaceCreateRequestPermissionPolicy>,
    #[serde(
        flatten,
        serialize_with = "WorkspaceCreateRequest::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl WorkspaceCreateRequest {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["cwd", "additional_roots", "env", "permission_policy"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for WorkspaceCreateRequest {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("WorkspaceCreateRequest")
            .field("cwd", &self.cwd)
            .field("additional_roots", &self.additional_roots)
            .field("permission_policy", &self.permission_policy)
            .finish_non_exhaustive()
    }
}

#[doc = "POST /workspaces (`workspaces.create`)."]
pub type WorkspacesCreateBody = crate::requests::workspace::WorkspaceCreateRequest;

#[doc = "GET /workspaces (`workspaces.list`)."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct WorkspacesListQuery {
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub cursor: Option<String>,
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("exclusiveMinimum" = 0, "maximum" = 9007199254740991_i64))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub limit: Option<i64>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub cwd: Option<String>,
}

#[doc = "GET /workspaces/{workspaceId} (`workspaces.get`)."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct WorkspacesGetPath {
    #[serde(rename = "workspaceId")]
    pub workspace_id: String,
}
