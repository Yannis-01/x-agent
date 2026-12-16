//! V2 session.update adds an explicit, session-scoped model choice to the shared update.
use core_wire::requests::session::SessionUpdateBody;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(inline)]
pub struct SessionModelTarget {
    #[serde(rename = "providerID")]
    pub provider_id: String,
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "SessionUpdateRequestV2", extend("dependentSchemas" = {"model": {"maxProperties": 1}}))]
pub struct SessionUpdateV2 {
    #[serde(flatten)]
    pub fields: SessionUpdateBody,
    /// 单独提交。省略时保留会话模型，显式 null 恢复当前默认模型。
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    #[schemars(with = "core_wire::openapi_support::Nullable<SessionModelTarget>")]
    pub model: Option<Option<SessionModelTarget>>,
}
