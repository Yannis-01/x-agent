#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct WorkspacePermissionPolicy {
    pub mode: crate::requests::workspace::PermissionMode,
}

#[doc = "WorkspaceResponseSchema"]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct Workspace {
    pub id: String,
    pub cwd: String,
    pub directory: String,
    pub additional_roots: Vec<String>,
    #[schemars(extend("propertyNames" = {"type":"string"}))]
    pub env: ::std::collections::BTreeMap<String, String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub permission_policy: Option<WorkspacePermissionPolicy>,
    pub created_at: String,
    pub updated_at: String,
}
impl ::std::fmt::Debug for Workspace {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("Workspace")
            .field("id", &self.id)
            .field("cwd", &self.cwd)
            .field("directory", &self.directory)
            .field("additional_roots", &self.additional_roots)
            .field("permission_policy", &self.permission_policy)
            .field("created_at", &self.created_at)
            .field("updated_at", &self.updated_at)
            .finish_non_exhaustive()
    }
}

#[doc = "WorkspacePageSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct WorkspacePage {
    pub data: Vec<crate::responses::workspace::Workspace>,
    #[schemars(with = "crate::openapi_support::Nullable<String>")]
    #[serde(deserialize_with = "crate::openapi_support::nullable")]
    pub next_cursor: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::implicit_type)]
pub enum ProjectVcs {
    #[serde(rename = "git")]
    Git,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::empty_required)]
#[serde(deny_unknown_fields)]
pub struct ProjectIcon {
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub url: Option<String>,
    #[schemars(required)]
    #[serde(
        rename = "override",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub field_override: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub color: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::empty_required)]
#[serde(deny_unknown_fields)]
pub struct ProjectCommands {
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub start: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ProjectTime {
    #[schemars(transform = crate::openapi_support::without_number_format)]
    pub created: f64,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    pub updated: f64,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub initialized: Option<f64>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct Project {
    pub id: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub name: Option<String>,
    pub worktree: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub vcs: Option<ProjectVcs>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub icon: Option<ProjectIcon>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub commands: Option<ProjectCommands>,
    pub time: ProjectTime,
    pub sandboxed: Vec<String>,
}

#[doc = "POST /workspaces (`workspaces.create`). 200 application/json. Created workspace"]
pub type WorkspacesCreateResponse200 = crate::responses::workspace::Workspace;

#[doc = "GET /workspaces (`workspaces.list`). 200 application/json. Paged workspace list"]
pub type WorkspacesListResponse200 = crate::responses::workspace::WorkspacePage;

#[doc = "GET /workspaces/{workspaceId} (`workspaces.get`). 200 application/json. Workspace details"]
pub type WorkspacesGetResponse200 = crate::responses::workspace::Workspace;
