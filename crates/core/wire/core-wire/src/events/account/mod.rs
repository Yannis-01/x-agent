#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventAccountAddedType {
    #[serde(rename = "account.added")]
    AccountAdded,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventAccountAddedProperties {
    #[serde(rename = "accountId")]
    pub account_id: String,
    pub provider: String,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "authVersion")]
    pub auth_version: f64,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventAccountAdded {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventAccountAddedType,
    pub properties: EventAccountAddedProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventAccountRemovedType {
    #[serde(rename = "account.removed")]
    AccountRemoved,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventAccountRemovedProperties {
    pub provider: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventAccountRemoved {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventAccountRemovedType,
    pub properties: EventAccountRemovedProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventAccountSwitchedType {
    #[serde(rename = "account.switched")]
    AccountSwitched,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventAccountSwitchedProperties {
    #[serde(rename = "accountId")]
    pub account_id: String,
    pub provider: String,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "authVersion")]
    pub auth_version: f64,
    #[schemars(required)]
    #[serde(
        rename = "previousAccountId",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub previous_account_id: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventAccountSwitched {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventAccountSwitchedType,
    pub properties: EventAccountSwitchedProperties,
}
