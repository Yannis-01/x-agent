#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventPluginAddedType {
    #[serde(rename = "plugin.added")]
    PluginAdded,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventPluginAddedProperties {
    pub id: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventPluginAdded {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventPluginAddedType,
    pub properties: EventPluginAddedProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventPluginListChangedType {
    #[serde(rename = "plugin.list.changed")]
    PluginListChanged,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventPluginListChanged {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventPluginListChangedType,
    pub properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
