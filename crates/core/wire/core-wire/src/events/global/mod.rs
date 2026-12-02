#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct GlobalEvent {
    pub directory: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub project: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub workspace: Option<String>,
    pub payload: crate::events::event::Event,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventGlobalConfigUpdatedType {
    #[serde(rename = "global.config.updated")]
    GlobalConfigUpdated,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventGlobalConfigUpdatedProperties {
    pub info: ::std::collections::BTreeMap<String, ::serde_json::Value>,
    pub patch: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventGlobalConfigUpdated {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventGlobalConfigUpdatedType,
    pub properties: EventGlobalConfigUpdatedProperties,
}

#[doc = "GET /global/event (`global.event`). 200 text/event-stream. Global event stream adapter"]
pub type GlobalEventEvent200TextEventStream = crate::events::global::GlobalEvent;
