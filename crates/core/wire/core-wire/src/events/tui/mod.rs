#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventTuiPromptInjectRequestType {
    #[serde(rename = "tui.prompt.inject_request")]
    TuiPromptInjectRequest,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::empty_required)]
pub struct EventTuiPromptInjectRequestPropertiesOptions {
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub priority: Option<String>,
    #[schemars(required)]
    #[serde(
        rename = "isMeta",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub is_meta: Option<bool>,
    #[schemars(required)]
    #[serde(
        rename = "agentId",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub agent_id: Option<String>,
    #[schemars(required)]
    #[serde(
        rename = "noReply",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub no_reply: Option<bool>,
    #[serde(
        flatten,
        serialize_with = "EventTuiPromptInjectRequestPropertiesOptions::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl EventTuiPromptInjectRequestPropertiesOptions {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["priority", "isMeta", "agentId", "noReply"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for EventTuiPromptInjectRequestPropertiesOptions {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("EventTuiPromptInjectRequestPropertiesOptions")
            .field("priority", &self.priority)
            .field("is_meta", &self.is_meta)
            .field("agent_id", &self.agent_id)
            .field("no_reply", &self.no_reply)
            .finish_non_exhaustive()
    }
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline)]
pub struct EventTuiPromptInjectRequestPropertiesEventSource {
    #[serde(rename = "type")]
    pub field_type: String,
    pub name: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub source: Option<String>,
    #[serde(
        flatten,
        serialize_with = "EventTuiPromptInjectRequestPropertiesEventSource::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl EventTuiPromptInjectRequestPropertiesEventSource {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["type", "name", "source"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for EventTuiPromptInjectRequestPropertiesEventSource {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("EventTuiPromptInjectRequestPropertiesEventSource")
            .field("field_type", &self.field_type)
            .field("name", &self.name)
            .field("source", &self.source)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventTuiPromptInjectRequestProperties {
    pub text: String,
    pub options: EventTuiPromptInjectRequestPropertiesOptions,
    pub event_source: EventTuiPromptInjectRequestPropertiesEventSource,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventTuiPromptInjectRequest {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventTuiPromptInjectRequestType,
    pub properties: EventTuiPromptInjectRequestProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventTuiPromptAppendRequestType {
    #[serde(rename = "tui.prompt.append_request")]
    TuiPromptAppendRequest,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline)]
pub struct EventTuiPromptAppendRequestPropertiesEventSource {
    #[serde(rename = "type")]
    pub field_type: String,
    pub name: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub source: Option<String>,
    #[serde(
        flatten,
        serialize_with = "EventTuiPromptAppendRequestPropertiesEventSource::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl EventTuiPromptAppendRequestPropertiesEventSource {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["type", "name", "source"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for EventTuiPromptAppendRequestPropertiesEventSource {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("EventTuiPromptAppendRequestPropertiesEventSource")
            .field("field_type", &self.field_type)
            .field("name", &self.name)
            .field("source", &self.source)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventTuiPromptAppendRequestProperties {
    pub text: String,
    pub event_source: EventTuiPromptAppendRequestPropertiesEventSource,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventTuiPromptAppendRequest {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventTuiPromptAppendRequestType,
    pub properties: EventTuiPromptAppendRequestProperties,
}
