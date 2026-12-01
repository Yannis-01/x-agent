#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventTodoUpdatedType {
    #[serde(rename = "todo.updated")]
    TodoUpdated,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventTodoUpdatedPropertiesTodosItem {
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub id: Option<String>,
    pub content: String,
    pub status: String,
    pub priority: String,
    #[schemars(required)]
    #[serde(
        rename = "createdBy",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub created_by: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub owner: Option<String>,
    #[schemars(required)]
    #[serde(
        rename = "createdByLabel",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub created_by_label: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventTodoUpdatedProperties {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    pub todos: Vec<EventTodoUpdatedPropertiesTodosItem>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventTodoUpdated {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventTodoUpdatedType,
    pub properties: EventTodoUpdatedProperties,
}
