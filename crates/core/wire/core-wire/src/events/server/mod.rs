#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventServerConnectedType {
    #[serde(rename = "server.connected")]
    ServerConnected,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventServerConnected {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventServerConnectedType,
    pub properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventServerHeartbeatType {
    #[serde(rename = "server.heartbeat")]
    ServerHeartbeat,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventServerHeartbeatProperties {
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "intervalMs")]
    pub interval_ms: f64,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventServerHeartbeat {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventServerHeartbeatType,
    pub properties: EventServerHeartbeatProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventServerInstanceDisposedType {
    #[serde(rename = "server.instance.disposed")]
    ServerInstanceDisposed,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventServerInstanceDisposedProperties {
    pub directory: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub reason: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub workspace: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventServerInstanceDisposed {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventServerInstanceDisposedType,
    pub properties: EventServerInstanceDisposedProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventServerReloadedType {
    #[serde(rename = "server.reloaded")]
    ServerReloaded,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventServerReloadedPropertiesResultsValue {
    #[schemars(transform = crate::openapi_support::without_number_format)]
    pub success: f64,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    pub failed: f64,
    pub errors: Vec<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::implicit_type)]
pub enum EventServerReloadedPropertiesScope {
    #[serde(rename = "user")]
    User,
    #[serde(rename = "project")]
    Project,
    #[serde(rename = "all")]
    All,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::implicit_type)]
pub enum EventServerReloadedPropertiesTypesItem {
    #[serde(rename = "skills")]
    Skills,
    #[serde(rename = "commands")]
    Commands,
    #[serde(rename = "agents")]
    Agents,
    #[serde(rename = "extensions")]
    Extensions,
    #[serde(rename = "mcp")]
    Mcp,
    #[serde(rename = "plugins")]
    Plugins,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventServerReloadedProperties {
    pub results: ::std::collections::BTreeMap<String, EventServerReloadedPropertiesResultsValue>,
    pub scope: EventServerReloadedPropertiesScope,
    pub types: Vec<EventServerReloadedPropertiesTypesItem>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventServerReloaded {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventServerReloadedType,
    pub properties: EventServerReloadedProperties,
}
