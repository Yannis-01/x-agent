#[doc = "QuestionRequestSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct QuestionRequest {
    pub id: String,
    #[serde(rename = "sessionID")]
    pub session_id: String,
    pub questions: Vec<crate::events::question::QuestionInfo>,
    #[schemars(with = "crate::events::question::QuestionTool")]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub tool: Option<crate::events::question::QuestionTool>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub agent_id: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub agent_name: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub agent_color: Option<String>,
}

#[doc = "QuestionRequestArraySchema"]
pub type QuestionRequestArray = Vec<crate::responses::question::QuestionRequest>;

#[doc = "QuestionRequestArraySchema"]
#[derive(schemars::JsonSchema)]
#[schemars(rename = "QuestionRequestArray", extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
pub struct QuestionRequestArraySchema(pub QuestionRequestArray);

#[doc = "GET /question (`question.list`). 200 application/json. Pending question requests"]
pub type QuestionListResponse200 = crate::responses::question::QuestionRequestArray;

#[doc = "POST /question/{requestID}/reply (`question.reply`). 200 application/json. Question reply result"]
pub type QuestionReplyResponse200 = crate::responses::instance::BooleanResponse;

#[doc = "POST /question/{requestID}/reject (`question.reject`). 200 application/json. Question reject result"]
pub type QuestionRejectResponse200 = crate::responses::instance::BooleanResponse;
